//! The only access to files: open for reading and query through the handle. READ-ONLY: nothing here asks for write,
//! attribute or delete access. All the `unsafe` of the crate is in this module.
#![allow(unsafe_code)]

use crate::FileIdentity;
use crate::inspect::Facts;
use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    FileAttributeTagInfo, FileBasicInfo, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx,
};

/// Opens a file to read it. `path` is a verbatim UTF-16 path without a trailing NUL.
///
/// A link is opened itself (never its target), cloud contents are not recalled, and every kind of sharing is allowed, so
/// a program using the file is not blocked. A folder cannot be opened this way.
pub(crate) fn open_for_reading(path: &[u16], sequential: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL;
    if sequential {
        flags |= FILE_FLAG_SEQUENTIAL_SCAN;
    }
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(flags)
        .open(OsString::from_wide(path))
}

/// A structure that `GetFileInformationByHandleEx` fills in.
///
/// # Safety
/// All zeros must be a valid value, and every field must be an integer, an integer array or a `BOOLEAN` that the system
/// only writes as 0 or 1.
unsafe trait Info: Sized {
    const CLASS: i32;
}

// SAFETY: integers only.
unsafe impl Info for FILE_BASIC_INFO {
    const CLASS: i32 = FileBasicInfo;
}
// SAFETY: integers and two `BOOLEAN`s.
unsafe impl Info for FILE_STANDARD_INFO {
    const CLASS: i32 = FileStandardInfo;
}
// SAFETY: integers only.
unsafe impl Info for FILE_ATTRIBUTE_TAG_INFO {
    const CLASS: i32 = FileAttributeTagInfo;
}
// SAFETY: an integer and a byte array.
unsafe impl Info for FILE_ID_INFO {
    const CLASS: i32 = FileIdInfo;
}

fn query<T: Info>(file: &File) -> io::Result<T> {
    // SAFETY: by the contract of `Info`, all zeros is a valid value of `T`.
    let mut value: T = unsafe { std::mem::zeroed() };
    // SAFETY: the handle belongs to `file`, which outlives the call; the pointer refers to `value` and its exact size is
    // passed together with the class that fills that structure.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            T::CLASS,
            &mut value as *mut T as *mut c_void,
            size_of::<T>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// Attributes, sizes, times and identity of an open file.
pub(crate) fn facts(file: &File) -> io::Result<Facts> {
    let basic: FILE_BASIC_INFO = query(file)?;
    let standard: FILE_STANDARD_INFO = query(file)?;
    let reparse_tag = if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        // Without the tag the file counts as a link: it is not read.
        query::<FILE_ATTRIBUTE_TAG_INFO>(file).map_or(0, |t| t.ReparseTag)
    } else {
        0
    };
    let identity = query::<FILE_ID_INFO>(file).ok().map(|id| FileIdentity {
        volume_serial: id.VolumeSerialNumber,
        file_id: u128::from_le_bytes(id.FileId.Identifier),
    });
    Ok(Facts {
        attrs: basic.FileAttributes,
        reparse_tag,
        size: standard.EndOfFile.max(0) as u64,
        alloc: standard.AllocationSize.max(0) as u64,
        links: standard.NumberOfLinks,
        is_dir: standard.Directory,
        delete_pending: standard.DeletePending,
        created: basic.CreationTime,
        modified: basic.LastWriteTime,
        identity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect::{readable, verbatim};
    use crate::tempdir::TempDir;
    use std::io::{Read, Write};
    use std::os::windows::ffi::OsStrExt;

    #[test]
    fn an_open_file_can_still_be_written_and_deleted_by_others() {
        let dir = TempDir::new();
        let path = dir.write("a.bin", b"contents");
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        let mut ours = open_for_reading(&verbatim(&wide), false).unwrap();
        let f = facts(&ours).unwrap();
        assert!(readable(&f).is_ok());
        assert_eq!((f.size, f.links), (8, 1));

        let mut other = OpenOptions::new().append(true).open(&path).unwrap();
        other.write_all(b"!").unwrap();
        drop(other);
        std::fs::remove_file(&path).unwrap();
        let mut text = Vec::new();
        ours.read_to_end(&mut text).unwrap();
        assert_eq!(text, b"contents!");
    }

    #[test]
    fn the_handle_cannot_write() {
        let dir = TempDir::new();
        let path = dir.write("a.bin", b"contents");
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        let mut ours = open_for_reading(&verbatim(&wide), true).unwrap();
        assert!(ours.write_all(b"x").is_err());
        assert!(ours.set_len(0).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"contents");
    }
}
