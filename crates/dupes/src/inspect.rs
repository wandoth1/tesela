//! What may be read, decided from what a handle says about a file. Pure functions: no file system access, so the cases
//! that cannot be created in a test (cloud placeholders, links, file systems without identity) are tested here.

use crate::{FileIdentity, SkipReason};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ATTR_SYSTEM: u32 = 0x0000_0004;
const ATTR_DIRECTORY: u32 = 0x0000_0010;
const ATTR_REPARSE_POINT: u32 = 0x0000_0400;
const ATTR_OFFLINE: u32 = 0x0000_1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// Any of these says that the contents are not (all) on the disk.
const ATTR_CLOUD_ONLY: u32 = ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS;

/// FILETIME (100 ns units since 1601) of 1970-01-01.
const UNIX_EPOCH_FILETIME: i64 = 116_444_736_000_000_000;

/// What the handle of an open file says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Facts {
    pub attrs: u32,
    /// 0 if this is not a reparse point, or its tag could not be read.
    pub reparse_tag: u32,
    /// `EndOfFile`.
    pub size: u64,
    /// `AllocationSize`.
    pub alloc: u64,
    pub links: u32,
    pub is_dir: bool,
    pub delete_pending: bool,
    /// Creation time as FILETIME.
    pub created: i64,
    /// Last write time as FILETIME.
    pub modified: i64,
    /// `None` if the file system does not support `FileIdInfo`.
    pub identity: Option<FileIdentity>,
}

/// May the contents of a file with these attributes be read at all?
///
/// A cloud file whose contents are already on the disk keeps its cloud reparse tag (or shows no reparse point) and has
/// no recall or offline attribute: it is read. A cloud-only one has one of them and is never read. Any other reparse
/// point is a link.
pub(crate) fn attribute_verdict(attrs: u32, reparse_tag: u32) -> Result<(), SkipReason> {
    // `IO_REPARSE_TAG_CLOUD` and `IO_REPARSE_TAG_CLOUD_1..F` differ only in bits 12..15.
    if attrs & ATTR_REPARSE_POINT != 0 && reparse_tag & !0xF000 != 0x9000_001A {
        return Err(SkipReason::Link);
    }
    listing_verdict(attrs)?;
    if attrs & ATTR_SYSTEM != 0 {
        return Err(SkipReason::System);
    }
    Ok(())
}

/// What the directory entry alone already rules out. `RECALL_ON_OPEN` is only reported there, never by a handle.
pub(crate) fn listing_verdict(attrs: u32) -> Result<(), SkipReason> {
    if attrs & ATTR_CLOUD_ONLY != 0 {
        return Err(SkipReason::CloudOnly);
    }
    Ok(())
}

/// The last component of a path.
pub(crate) fn file_name(path: &[u16]) -> &[u16] {
    path.rsplit(|&c| c == u16::from(b'\\'))
        .next()
        .unwrap_or(path)
}

/// Would a lookup read this name as a pattern? `<`, `>` and `"` are wildcards too.
pub(crate) fn is_pattern(name: &[u16]) -> bool {
    name.iter()
        .any(|&c| [b'*', b'?', b'<', b'>', b'"'].map(u16::from).contains(&c))
}

/// Is this a regular, readable file with a usable identity? Returns that identity.
pub(crate) fn readable(facts: &Facts) -> Result<FileIdentity, SkipReason> {
    // The name no longer stands for a file that will stay.
    if facts.is_dir || facts.attrs & ATTR_DIRECTORY != 0 || facts.delete_pending {
        return Err(SkipReason::ChangedSinceScan);
    }
    attribute_verdict(facts.attrs, facts.reparse_tag)?;
    // All zeros or all ones are what a file system without identities answers.
    facts
        .identity
        .filter(|i| i.file_id != 0 && i.file_id != u128::MAX)
        .ok_or(SkipReason::NoIdentity)
}

/// Is the file still the size and the age the scan saw?
pub(crate) fn matches_scan(facts: &Facts, size: u64, mtime: u32) -> bool {
    facts.size == size && unix_seconds(facts.modified) == mtime
}

/// Did the file keep its size and last write time (and is it the same file)?
pub(crate) fn unchanged(before: &Facts, after: &Facts) -> bool {
    before.size == after.size
        && before.modified == after.modified
        && before.identity == after.identity
}

/// May what was read in between be trusted? The file is still readable, unchanged and has as many names as before.
pub(crate) fn stayed(before: &Facts, after: &Facts) -> bool {
    readable(after).is_ok() && unchanged(before, after) && before.links == after.links
}

/// FILETIME to the seconds the tree stores (the same conversion as the scanner).
pub(crate) fn unix_seconds(filetime: i64) -> u32 {
    let seconds = filetime / 10_000_000 - UNIX_EPOCH_FILETIME / 10_000_000;
    seconds.clamp(0, u32::MAX as i64) as u32
}

/// FILETIME to `SystemTime`, keeping the 100 ns resolution.
pub(crate) fn system_time(filetime: i64) -> SystemTime {
    let ticks = filetime.saturating_sub(UNIX_EPOCH_FILETIME);
    let span = Duration::new(
        ticks.unsigned_abs() / 10_000_000,
        (ticks.unsigned_abs() % 10_000_000) as u32 * 100,
    );
    let time = if ticks < 0 {
        UNIX_EPOCH.checked_sub(span)
    } else {
        UNIX_EPOCH.checked_add(span)
    };
    time.unwrap_or(UNIX_EPOCH)
}

/// Verbatim (`\\?\`) form of an absolute path. It is used for every open, not only for long paths: without it Windows
/// trims trailing dots and spaces, and could open a different file from the one in the tree.
pub(crate) fn verbatim(path: &[u16]) -> Vec<u16> {
    const SEP: u16 = b'\\' as u16;
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    if path.starts_with(&prefix) {
        return path.to_vec();
    }
    let (mut out, rest) = if path.starts_with(&[SEP, SEP]) {
        (r"\\?\UNC\".encode_utf16().collect::<Vec<u16>>(), &path[2..])
    } else {
        (prefix, path)
    };
    out.extend_from_slice(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCHIVE: u32 = 0x20;
    const CLOUD_TAG: u32 = 0x9000_601A;
    const PINNED: u32 = 0x0008_0000;
    const UNPINNED: u32 = 0x0010_0000;

    fn facts() -> Facts {
        Facts {
            attrs: ARCHIVE,
            reparse_tag: 0,
            size: 100,
            alloc: 4096,
            links: 1,
            is_dir: false,
            delete_pending: false,
            created: UNIX_EPOCH_FILETIME,
            modified: UNIX_EPOCH_FILETIME + 50_000_000,
            identity: Some(FileIdentity {
                volume_serial: 7,
                file_id: 9,
            }),
        }
    }

    #[test]
    fn synced_files_on_disk_are_read() {
        // Hydrated cloud file, with its placeholder exposed or hidden.
        for attrs in [
            ARCHIVE,
            ARCHIVE | PINNED,
            ARCHIVE | UNPINNED,
            ARCHIVE | ATTR_REPARSE_POINT,
            ARCHIVE | ATTR_REPARSE_POINT | PINNED,
        ] {
            for tag in [0x9000_001A, CLOUD_TAG, 0x9000_F01A] {
                assert_eq!(attribute_verdict(attrs, tag), Ok(()), "{attrs:#x} {tag:#x}");
            }
        }
    }

    #[test]
    fn cloud_only_files_are_never_read() {
        for recall in [
            ATTR_OFFLINE,
            ATTR_RECALL_ON_OPEN,
            ATTR_RECALL_ON_DATA_ACCESS,
        ] {
            for attrs in [ARCHIVE | recall, ARCHIVE | ATTR_REPARSE_POINT | recall] {
                assert_eq!(
                    attribute_verdict(attrs, CLOUD_TAG),
                    Err(SkipReason::CloudOnly),
                    "{attrs:#x}"
                );
            }
        }
    }

    #[test]
    fn other_reparse_points_are_links() {
        // Symlink, mount point, WOF, deduplication, app execution alias, and a tag that could not be read.
        for tag in [
            0xA000_000C,
            0xA000_0003,
            0x8000_0017,
            0x8000_0013,
            0x8000_001B,
            0,
        ] {
            assert_eq!(
                attribute_verdict(ARCHIVE | ATTR_REPARSE_POINT, tag),
                Err(SkipReason::Link),
                "{tag:#x}"
            );
            // Even with recall attributes it is still a link.
            assert_eq!(
                attribute_verdict(
                    ARCHIVE | ATTR_REPARSE_POINT | ATTR_RECALL_ON_DATA_ACCESS,
                    tag
                ),
                Err(SkipReason::Link)
            );
        }
    }

    #[test]
    fn system_files_are_left_out() {
        assert_eq!(
            attribute_verdict(ARCHIVE | ATTR_SYSTEM, 0),
            Err(SkipReason::System)
        );
    }

    #[test]
    fn a_file_without_identity_is_left_out() {
        assert!(readable(&facts()).is_ok());
        for identity in [
            None,
            Some(FileIdentity {
                volume_serial: 7,
                file_id: 0,
            }),
            Some(FileIdentity {
                volume_serial: 7,
                file_id: u128::MAX,
            }),
        ] {
            let f = Facts {
                identity,
                ..facts()
            };
            assert_eq!(readable(&f), Err(SkipReason::NoIdentity));
        }
    }

    #[test]
    fn a_folder_or_a_file_being_deleted_has_changed() {
        for f in [
            Facts {
                is_dir: true,
                ..facts()
            },
            Facts {
                attrs: ATTR_DIRECTORY,
                ..facts()
            },
            Facts {
                delete_pending: true,
                ..facts()
            },
        ] {
            assert_eq!(readable(&f), Err(SkipReason::ChangedSinceScan));
        }
    }

    #[test]
    fn scan_and_handle_comparisons() {
        let f = facts();
        assert!(matches_scan(&f, 100, 5));
        assert!(!matches_scan(&f, 101, 5));
        assert!(!matches_scan(&f, 100, 6));
        assert!(unchanged(&f, &f));
        assert!(!unchanged(&f, &Facts { size: 99, ..f }));
        // One tick (100 ns) is already a change.
        assert!(!unchanged(
            &f,
            &Facts {
                modified: f.modified + 1,
                ..f
            }
        ));
        assert!(!unchanged(
            &f,
            &Facts {
                identity: None,
                ..f
            }
        ));
    }

    #[test]
    fn what_must_hold_after_a_read() {
        let f = facts();
        assert!(stayed(&f, &f));
        for after in [
            Facts { links: 2, ..f },
            Facts {
                delete_pending: true,
                ..f
            },
            Facts {
                attrs: ARCHIVE | ATTR_SYSTEM,
                ..f
            },
            Facts { size: 99, ..f },
        ] {
            assert!(!stayed(&f, &after), "{after:?}");
        }
    }

    #[test]
    fn a_listing_says_what_must_not_be_opened() {
        for recall in [
            ATTR_OFFLINE,
            ATTR_RECALL_ON_OPEN,
            ATTR_RECALL_ON_DATA_ACCESS,
        ] {
            assert_eq!(
                listing_verdict(ARCHIVE | recall),
                Err(SkipReason::CloudOnly)
            );
        }
        assert_eq!(listing_verdict(ARCHIVE | ATTR_SYSTEM | PINNED), Ok(()));
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        // The `?` of the verbatim prefix is not part of the name.
        assert_eq!(file_name(&wide(r"\\?\C:\a\b")), wide("b"));
        assert!(!is_pattern(&wide("a.b c")));
        for name in ["a*", "a?", "a<", "a>", "a\""] {
            assert!(is_pattern(&wide(name)), "{name}");
        }
    }

    #[test]
    fn time_conversions() {
        assert_eq!(unix_seconds(0), 0);
        assert_eq!(unix_seconds(UNIX_EPOCH_FILETIME + 19_999_999), 1);
        assert_eq!(unix_seconds(i64::MAX), u32::MAX);
        assert_eq!(system_time(UNIX_EPOCH_FILETIME), UNIX_EPOCH);
        assert_eq!(
            system_time(UNIX_EPOCH_FILETIME + 10_000_001),
            UNIX_EPOCH + Duration::new(1, 100)
        );
        assert_eq!(
            system_time(UNIX_EPOCH_FILETIME - 10_000_000),
            UNIX_EPOCH - Duration::from_secs(1)
        );
    }

    #[test]
    fn verbatim_paths() {
        let v =
            |s: &str| String::from_utf16(&verbatim(&s.encode_utf16().collect::<Vec<_>>())).unwrap();
        assert_eq!(v(r"C:\a\b. "), r"\\?\C:\a\b. ");
        assert_eq!(v(r"\\?\C:\a"), r"\\?\C:\a");
        assert_eq!(v(r"\\<server>\<share>\a"), r"\\?\UNC\<server>\<share>\a");
    }
}
