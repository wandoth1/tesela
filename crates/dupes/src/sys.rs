//! The only access to files: open for reading, query through the handle, and look one directory entry up. READ-ONLY:
//! nothing here asks for write, attribute or delete access. All the `unsafe` of the crate is in this module.
#![allow(unsafe_code)]

use crate::FileIdentity;
use crate::inspect::Facts;
use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    FileAttributeTagInfo, FileBasicInfo, FileIdInfo, FileStandardInfo, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, GetFileInformationByHandleEx,
    GetVolumeInformationByHandleW, WIN32_FIND_DATAW,
};

/// `FILE_SUPPORTS_BLOCK_REFCOUNTING` (ReFS, Dev Drive): files of the volume can share clusters.
const SUPPORTS_BLOCK_REFCOUNTING: u32 = 0x0800_0000;

/// `FILE_STANDARD_INFO` with its two `BOOLEAN`s as bytes: the system may write a value that is not a valid `bool`.
#[repr(C)]
struct StandardInfo {
    allocation_size: i64,
    end_of_file: i64,
    number_of_links: u32,
    delete_pending: u8,
    directory: u8,
}

const _: () = {
    assert!(size_of::<StandardInfo>() == size_of::<FILE_STANDARD_INFO>());
    assert!(
        offset_of!(StandardInfo, allocation_size) == offset_of!(FILE_STANDARD_INFO, AllocationSize)
    );
    assert!(offset_of!(StandardInfo, end_of_file) == offset_of!(FILE_STANDARD_INFO, EndOfFile));
    assert!(
        offset_of!(StandardInfo, number_of_links) == offset_of!(FILE_STANDARD_INFO, NumberOfLinks)
    );
    assert!(
        offset_of!(StandardInfo, delete_pending) == offset_of!(FILE_STANDARD_INFO, DeletePending)
    );
    assert!(offset_of!(StandardInfo, directory) == offset_of!(FILE_STANDARD_INFO, Directory));
};

/// Opens a file to read it. `path` is a verbatim UTF-16 path without a trailing NUL.
///
/// A link is opened itself (never its target), cloud contents are not recalled, and every kind of sharing is allowed
/// (another program's exclusive open, or a rename of a folder above, can still fail while the handle is open). A folder
/// cannot be opened this way.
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
/// The type must be made of integers and integer arrays only, so that any bit pattern is a valid value.
unsafe trait Info: Sized {
    const CLASS: i32;
}

// SAFETY: integers only.
unsafe impl Info for FILE_BASIC_INFO {
    const CLASS: i32 = FileBasicInfo;
}
// SAFETY: integers only; its layout is checked above against the system's structure.
unsafe impl Info for StandardInfo {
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
    let standard: StandardInfo = query(file)?;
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
        size: standard.end_of_file.max(0) as u64,
        alloc: standard.allocation_size.max(0) as u64,
        links: standard.number_of_links,
        is_dir: standard.directory != 0,
        delete_pending: standard.delete_pending != 0,
        created: basic.CreationTime,
        modified: basic.LastWriteTime,
        identity,
    })
}

/// Can the volume of this file share clusters between files? `true` if it cannot be asked.
pub(crate) fn may_share_clusters(file: &File) -> bool {
    let mut volume_flags = 0u32;
    // SAFETY: the handle belongs to `file`, which outlives the call; `volume_flags` is writable; every other output is
    // optional and given as null with a size of 0.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut volume_flags,
            std::ptr::null_mut(),
            0,
        )
    };
    ok == 0 || volume_flags & SUPPORTS_BLOCK_REFCOUNTING != 0
}

/// What a directory listing says about one entry.
pub(crate) struct Entry {
    /// As stored on the disk.
    pub name: Vec<u16>,
    pub attrs: u32,
}

/// Looks `path` up in its folder, without opening it. `path` is verbatim, without a trailing NUL; the caller rejects a
/// last component with wildcards.
pub(crate) fn find_entry(path: &[u16]) -> io::Result<Entry> {
    let mut terminated = path.to_vec();
    terminated.push(0);
    // SAFETY: the structure is made of integers and integer arrays, so all zeros is a valid value.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `terminated` is NUL-terminated and outlives the call; `data` is writable and of the type that
    // `FindExInfoBasic` fills; the other arguments are the documented values for an unfiltered search.
    let search = unsafe {
        FindFirstFileExW(
            terminated.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            0,
        )
    };
    if search == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `search` is the valid search handle just returned; it is closed only here.
    unsafe { FindClose(search) };
    let len = data.cFileName.iter().position(|&c| c == 0);
    Ok(Entry {
        name: data.cFileName[..len.unwrap_or(data.cFileName.len())].to_vec(),
        attrs: data.dwFileAttributes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SkipReason;
    use crate::inspect::{attribute_verdict, readable, verbatim};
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

    fn open_plain(path: &std::path::Path) -> File {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        open_for_reading(&verbatim(&wide), false).unwrap()
    }

    #[test]
    fn a_deleted_file_shows_on_the_handle() {
        let dir = TempDir::new();
        let path = dir.write("a.bin", b"contents");
        let ours = open_plain(&path);
        assert!(!facts(&ours).unwrap().delete_pending);
        std::fs::remove_file(&path).unwrap();
        let after = facts(&ours).unwrap();
        assert!(after.delete_pending);
        assert_eq!(readable(&after), Err(SkipReason::ChangedSinceScan));
    }

    #[test]
    fn the_tag_of_a_junction_is_read_from_its_handle() {
        let dir = TempDir::new();
        dir.write("target/a", b"x");
        let path = dir.path("junction");
        // A junction needs no privilege. Its target is inside this test's own folder.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&path)
            .arg(dir.path("target"))
            .output()
            .expect("runs cmd");
        assert!(made.status.success(), "mklink failed");
        // FILE_FLAG_BACKUP_SEMANTICS, to open a folder, and FILE_FLAG_OPEN_REPARSE_POINT.
        let handle = OpenOptions::new()
            .read(true)
            .custom_flags(0x0200_0000 | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .unwrap();
        let f = facts(&handle).unwrap();
        assert_eq!((f.reparse_tag, f.is_dir), (0xA000_0003, true));
        assert_eq!(
            attribute_verdict(f.attrs, f.reparse_tag),
            Err(SkipReason::Link)
        );
        // The engine's own open does not take folders.
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        assert!(open_for_reading(&verbatim(&wide), false).is_err());
    }

    #[test]
    fn a_symbolic_link_is_opened_itself() {
        let dir = TempDir::new();
        let target = dir.write("target", b"contents");
        let path = dir.path("symlink");
        if std::os::windows::fs::symlink_file(&target, &path).is_err() {
            // Written past the test harness capture, so that it is seen.
            let _ = writeln!(
                io::stderr(),
                "SKIPPED a_symbolic_link_is_opened_itself: creating symbolic links needs a privilege"
            );
            return;
        }
        let f = facts(&open_plain(&path)).unwrap();
        assert_eq!((f.reparse_tag, f.size), (0xA000_000C, 0));
        assert_eq!(readable(&f), Err(SkipReason::Link));
    }

    #[test]
    fn an_entry_is_looked_up_without_opening_it() {
        let dir = TempDir::new();
        let path = dir.write("Name.bin", b"x");
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let wide: Vec<u16> = path
            .with_file_name("name.BIN")
            .as_os_str()
            .encode_wide()
            .collect();
        let entry = find_entry(&verbatim(&wide)).unwrap();
        assert_eq!(entry.name, "Name.bin".encode_utf16().collect::<Vec<_>>());
        assert_eq!(entry.attrs & FILE_ATTRIBUTE_REPARSE_POINT, 0);
        let missing: Vec<u16> = dir.path("missing").as_os_str().encode_wide().collect();
        assert_eq!(
            find_entry(&verbatim(&missing))
                .err()
                .and_then(|e| e.raw_os_error()),
            Some(2)
        );
    }
}
