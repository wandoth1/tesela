//! Files with identical contents among the files of a scanned tree (PLAN.md §3.12). READ-ONLY: this crate opens files
//! to compare them and never writes, renames or deletes anything.
//!
//! [`find`] works in three stages, so that as little as possible is read:
//! 1. **Size.** Candidates come from the tree (through its overlay), grouped by logical size. The disk is not walked
//!    again, and a size with a single file is dropped without opening anything.
//! 2. **Ends.** The first and last 8 KiB of each remaining file are hashed; files of up to 16 KiB are hashed whole.
//! 3. **Contents.** Whatever still matches is hashed whole with BLAKE3. A group is only formed by equal size AND equal
//!    full hash.
//!
//! Every file is opened without following a link and without recalling cloud contents, and its size, attributes and
//! identity are read through the handle before the first byte; they are checked again after the last one. For what the
//! tree marks as cloud, the attributes in its directory entry are looked at before it is opened. Anything that does not
//! check out is left out and counted by [`SkipReason`].
//!
//! Only the main data stream is compared: two files of a group may differ in their named streams.
//!
//! A [`Report`] is a snapshot, not a guarantee. Links are not followed at the file itself, but a folder above it that was
//! replaced by a link after the scan is (two paths to one file are still counted once). A rewrite that keeps both size
//! and last write time goes unnoticed, and writes through a mapped file may not update the last write time. Whatever acts
//! on a group must open, identify and compare its files again.
//!
//! Every kind of sharing is allowed when opening, but while a file is being read another program's exclusive open, or a
//! rename of a folder above it, can fail.
//!
//! Nothing is written, but reading may update a file's last access time on volumes where Windows keeps it. Preventing
//! that would need write-attribute access, which is deliberately not requested.
//!
//! # Project folders
//! Their repeated files are there on purpose, so they are left out: a folder named `node_modules`, or one holding `.git`,
//! `.hg`, `.svn`, `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `pom.xml`, a `*.sln` or a `*.slnx`, with everything below
//! it. Only the chosen roots and what is below them are checked, never what is above a root: a home folder kept in git
//! does not rule out the folders in it. A chosen root that is itself a project is left out. A chosen root inside a
//! project is compared, also when another root contains that project: the explicit choice wins for its subtree.
//!
//! # Hard links
//! Several names of one file count once. The tree keeps the size on only one of them (the first by path): if that one is
//! outside the roots or left out, the file is not considered at all, even if another of its names is inside. A file
//! rewritten through one of its other names can keep a stale size in the name the tree counts, and may then be missed
//! (never opened, or left out as changed). Both misses are accepted.
//!
//! # What the caller must exclude
//! This crate reads no environment variable, profile or known folder. The caller passes the folders to look in as
//! [`Options::roots`] and MUST reject, through [`Options::excluded`], everything that is off limits: whatever
//! `tesela_cleaner::Protection` denies, and `AppData`.
//!
//! Identical does not mean unnecessary: no copy is preferred or preselected.

mod engine;
mod inspect;
mod pool;
mod select;
mod sys;

#[cfg(test)]
#[path = "../tests/common/tempdir.rs"]
mod tempdir;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::SystemTime;
use tesela_model::{NodeId, View};

/// Default [`Options::min_size`]: 1 MiB.
pub const DEFAULT_MIN_SIZE: u64 = 1 << 20;

/// Default limit for [`Options::threads`].
pub const MAX_DEFAULT_THREADS: usize = 4;

/// Most threads that [`find`] starts, whatever [`Options::threads`] asks for.
pub const MAX_THREADS: usize = 64;

/// `min(4, available logical cores)`.
pub fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_DEFAULT_THREADS)
}

/// Says whether a node (and everything below it) is off limits.
pub type Excluded = Arc<dyn Fn(NodeId) -> bool + Send + Sync>;

/// What to look at.
#[derive(Clone)]
pub struct Options {
    /// Folders to look in (ids of the tree). They may overlap: no file is considered twice. Ids that are not in the
    /// tree, or were removed by the overlay, are ignored. A root that is a project folder is left out; what is above a
    /// root is not checked for project markers.
    pub roots: Vec<NodeId>,
    /// Smallest logical size to consider, in bytes. Empty files are never considered.
    pub min_size: u64,
    /// Threads that read and hash, at most [`MAX_THREADS`].
    pub threads: usize,
    /// Denied nodes. It is asked about every node visited AND about every ancestor of each root; it runs on the caller's
    /// thread.
    pub excluded: Option<Excluded>,
}

impl Options {
    /// Default options for looking in `roots`.
    pub fn new(roots: Vec<NodeId>) -> Options {
        Options {
            roots,
            min_size: DEFAULT_MIN_SIZE,
            threads: default_threads(),
            excluded: None,
        }
    }
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("roots", &self.roots)
            .field("min_size", &self.min_size)
            .field("threads", &self.threads)
            .field("excluded", &self.excluded.is_some())
            .finish()
    }
}

/// Stage of a running [`find`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    /// Not started.
    #[default]
    Idle = 0,
    /// Choosing candidates from the tree (nothing is read).
    Selecting = 1,
    /// Hashing the ends of each candidate.
    Ends = 2,
    /// Hashing the whole contents of the files that still match.
    Contents = 3,
    /// Finished (also after a cancellation or an error).
    Done = 4,
}

/// Live counters, updated by [`find`] with relaxed atomics. The file and byte counters belong to the CURRENT phase:
/// they restart when the phase changes. A file that is skipped takes its unread bytes out of `bytes_total`, so
/// `bytes_read` reaches `bytes_total` at the end of each phase.
#[derive(Debug, Default)]
pub struct Progress {
    phase: AtomicU8,
    pub files_done: AtomicU64,
    pub files_total: AtomicU64,
    pub bytes_read: AtomicU64,
    pub bytes_total: AtomicU64,
}

impl Progress {
    /// Current phase.
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            1 => Phase::Selecting,
            2 => Phase::Ends,
            3 => Phase::Contents,
            4 => Phase::Done,
            _ => Phase::Idle,
        }
    }

    fn enter(&self, phase: Phase, files: u64, bytes: u64) {
        self.files_done.store(0, Ordering::Relaxed);
        self.files_total.store(files, Ordering::Relaxed);
        self.bytes_read.store(0, Ordering::Relaxed);
        self.bytes_total.store(bytes, Ordering::Relaxed);
        self.phase.store(phase as u8, Ordering::Relaxed);
    }

    /// Ends the run, keeping the counters of the last phase.
    fn finish(&self) {
        self.phase.store(Phase::Done as u8, Ordering::Relaxed);
    }
}

/// Identity of a file: volume serial number and 128-bit `FileId`. Paths only serve to find a file again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    pub volume_serial: u64,
    pub file_id: u128,
}

/// A file of a group, as its handle described it after the last read of its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// Node in the tree.
    pub node: NodeId,
    /// Full path, exactly as the file system stores the names.
    pub path: PathBuf,
    pub identity: FileIdentity,
    /// Number of hard links. With more than one, removing this name frees no space, and the file adds nothing to
    /// [`Group::recoverable`].
    pub links: u32,
    /// Last write time.
    pub modified: SystemTime,
    /// Creation time.
    pub created: SystemTime,
    /// Bytes allocated on disk.
    pub alloc: u64,
}

/// Files with identical contents (two or more, all different files: hard links count once).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// Logical size of each file.
    pub size: u64,
    /// BLAKE3 of the contents.
    pub hash: [u8; 32],
    /// Sorted by path.
    pub files: Vec<FileEntry>,
    /// The volume of the files can share clusters between files (block cloning: ReFS, Dev Drive), or it could not be
    /// asked. The copies may then already share their space, so [`Group::recoverable`] is only an upper
    /// bound.
    pub may_share_clusters: bool,
}

impl Group {
    /// Bytes allocated to the copies that would go if one were kept. A copy with other hard links ([`FileEntry::links`])
    /// counts as 0, because removing its name frees nothing; of the resulting sizes, all but the largest are added up.
    /// So it is the least that goes away whichever copy is kept, unless [`Group::may_share_clusters`]: then it is an
    /// upper bound, not a guarantee. Sending files to the Recycle Bin frees nothing until it is emptied.
    pub fn recoverable(&self) -> u64 {
        let freed = || {
            self.files
                .iter()
                .map(|f| if f.links > 1 { 0 } else { f.alloc })
        };
        let total = freed().fold(0u64, u64::saturating_add);
        total.saturating_sub(freed().max().unwrap_or(0))
    }
}

/// Why a candidate was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Its size or last write time is not the one in the tree, or it is no longer there.
    ChangedSinceScan,
    /// It changed while the search was reading it.
    ChangedWhileReading,
    /// It could not be opened (in use without read sharing, no permission...).
    CouldNotOpen,
    /// It was opened but its contents could not be read.
    CouldNotRead,
    /// It is a link (a reparse point that is not a cloud file).
    Link,
    /// It carries the system attribute.
    System,
    /// Its contents are only in the cloud. It is never downloaded.
    CloudOnly,
    /// The file system gives no file identity (FAT, exFAT...).
    NoIdentity,
}

impl SkipReason {
    /// Number of reasons.
    pub const COUNT: usize = 8;
    /// Every reason.
    pub const ALL: [SkipReason; Self::COUNT] = [
        SkipReason::ChangedSinceScan,
        SkipReason::ChangedWhileReading,
        SkipReason::CouldNotOpen,
        SkipReason::CouldNotRead,
        SkipReason::Link,
        SkipReason::System,
        SkipReason::CloudOnly,
        SkipReason::NoIdentity,
    ];
}

/// Candidates left out, counted by reason. Files whose size nobody else has are never opened, so they are not counted
/// (except links, which are known from the tree).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped([u64; SkipReason::COUNT]);

impl Skipped {
    pub fn get(&self, reason: SkipReason) -> u64 {
        self.0[reason as usize]
    }

    pub fn total(&self) -> u64 {
        self.0.iter().sum()
    }

    fn add(&mut self, reason: SkipReason, n: u64) {
        self.0[reason as usize] += n;
    }
}

/// Why a chosen root gave nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootRejection {
    /// [`Options::excluded`] rejects it or a folder above it.
    Denied,
    /// It is a link (a reparse point that is not a cloud item). Links are not followed.
    Link,
    /// It is a project folder.
    Project,
    /// The scan could not list it.
    Unreadable,
}

/// Result of [`find`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Ordered by recoverable space (largest first), then by size, then by the first path. EMPTY if `cancelled`.
    pub groups: Vec<Group>,
    pub skipped: Skipped,
    /// Project folders found below the roots and left out (except any root chosen inside them): the first one met on
    /// each branch, sorted by id.
    pub project_folders: Vec<NodeId>,
    /// Requested roots that gave nothing, each with the first reason found, sorted by id.
    pub rejected_roots: Vec<(NodeId, RootRejection)>,
    /// Requested roots that were compared although the scan did not finish listing them: their part of the report is
    /// partial. Sorted by id.
    pub partial_roots: Vec<NodeId>,
    /// Folders below the roots that the scan could not list, or did not finish listing: files may be missing from the
    /// comparison.
    pub unlisted_folders: u64,
    /// The search was cancelled: there are no groups, and the other fields only cover what was seen.
    pub cancelled: bool,
}

/// Why [`find`] could not finish.
#[derive(Debug)]
pub enum FindError {
    /// No reading thread could be started.
    Spawn(std::io::Error),
    /// A reading thread panicked (a program error).
    WorkerPanicked,
}

impl std::fmt::Display for FindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FindError::Spawn(e) => write!(f, "cannot start a reading thread: {e}"),
            FindError::WorkerPanicked => write!(f, "a reading thread panicked"),
        }
    }
}

impl std::error::Error for FindError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FindError::Spawn(e) => Some(e),
            FindError::WorkerPanicked => None,
        }
    }
}

/// Finds the files with identical contents below `options.roots`.
///
/// Blocks until it finishes: call it outside the interface thread. Setting `cancel` stops it between two blocks of
/// reading; a cancelled run returns no groups.
pub fn find(
    view: View<'_>,
    options: &Options,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<Report, FindError> {
    progress.enter(Phase::Selecting, 0, 0);
    let result = engine::run(view, options, progress, cancel, &engine::Hooks::default());
    progress.finish();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(alloc: u64) -> FileEntry {
        FileEntry {
            node: 1,
            path: PathBuf::from("x"),
            identity: FileIdentity {
                volume_serial: 1,
                file_id: 1,
            },
            links: 1,
            modified: SystemTime::UNIX_EPOCH,
            created: SystemTime::UNIX_EPOCH,
            alloc,
        }
    }

    #[test]
    fn recoverable_is_every_copy_but_the_largest() {
        let group = |allocs: &[u64]| Group {
            size: 1,
            hash: [0; 32],
            files: allocs.iter().map(|&a| entry(a)).collect(),
            may_share_clusters: false,
        };
        assert_eq!(group(&[4096, 4096]).recoverable(), 4096);
        assert_eq!(group(&[4096, 65_536, 8192]).recoverable(), 12_288);
        assert_eq!(group(&[0, 0, 0]).recoverable(), 0);
        assert_eq!(group(&[]).recoverable(), 0);
        assert_eq!(group(&[u64::MAX, u64::MAX]).recoverable(), 0);
    }

    #[test]
    fn a_copy_with_other_hard_links_recovers_nothing() {
        let group = |files: &[(u64, u32)]| Group {
            size: 1,
            hash: [0; 32],
            files: files
                .iter()
                .map(|&(alloc, links)| FileEntry {
                    links,
                    ..entry(alloc)
                })
                .collect(),
            may_share_clusters: false,
        };
        // Keeping the plain copy and removing the linked one frees nothing.
        assert_eq!(group(&[(4096, 2), (4096, 1)]).recoverable(), 0);
        assert_eq!(group(&[(4096, 2), (4096, 3)]).recoverable(), 0);
        assert_eq!(
            group(&[(4096, 2), (4096, 1), (4096, 1)]).recoverable(),
            4096
        );
        // The largest is chosen after the linked copies count as 0.
        assert_eq!(
            group(&[(65_536, 2), (4096, 1), (8192, 1)]).recoverable(),
            4096
        );
    }

    #[test]
    fn defaults() {
        let o = Options::new(vec![0]);
        assert_eq!(o.min_size, 1_048_576);
        assert!((1..=MAX_DEFAULT_THREADS).contains(&o.threads));
        assert!(o.excluded.is_none());
    }

    #[test]
    fn every_reason_has_its_own_counter() {
        let mut s = Skipped::default();
        for (i, r) in SkipReason::ALL.into_iter().enumerate() {
            assert_eq!(r as usize, i);
            s.add(r, i as u64 + 1);
        }
        for (i, r) in SkipReason::ALL.into_iter().enumerate() {
            assert_eq!(s.get(r), i as u64 + 1);
        }
        assert_eq!(s.total(), 36);
    }
}
