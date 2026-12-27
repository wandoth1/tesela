//! Sending duplicate copies to the Recycle Bin (PLAN.md §3.12, "Deletion contract").
//!
//! It is its own operation, separate from the basket: [`Cleaner::approve_duplicates`] builds a [`DupPlan`] and
//! [`Cleaner::execute_duplicates`] runs it. The request is a list of groups of identical files ([`DupGroup`]): their size
//! and BLAKE3 hash, the copies to keep and the copies to send. Nothing here finds duplicates, and nothing in a request is
//! trusted: every file is opened and compared again.
//!
//! **Recycle Bin only.** Nothing here ever asks for a permanent deletion, whatever the options say: this module hands its
//! items only to the Recycle Bin half of the executor, and a [`DupPlan`] cannot be given to [`Cleaner::execute`]. What does
//! not fit stays in place. The shell can still delete on its own: that is detected afterwards
//! (`DeletedUnexpectedly`) and sending stops, as it does for the basket.
//!
//! # At least one copy is kept
//! Before any copy of a group is touched, one of its kept copies is opened with `FILE_SHARE_READ` only (nobody can write,
//! rename or delete it, nor rename a folder above it), identified, and hashed whole; the hash must be the group's. That
//! handle is held until the last copy of the group has been judged. If the first kept copy fails, the next one is tried;
//! if none passes, the group is not touched. Groups are locked [`GROUP_BATCH`] at a time.
//!
//! A kept copy only protects copies on its own volume (the identity's volume serial). A group with a kept copy that the
//! basket would delete is not touched: the basket is compared at approval and again just before the group is locked, so
//! [`Cleaner::execute_duplicates`] must be given the basket as it is then.
//!
//! # Order of checks for each copy
//! 1. Without opening its contents: the directory entry does not say cloud-only; it is a file, not a link, has one name.
//! 2. The basket's exclusive open ("in use"), identity, link count, final path (local) and protection on that final path.
//! 3. The guard handle, which does NOT share write access. It fails if anyone can still write the file, including
//!    through a mapped view whose handle was closed. From here until the copy is judged nobody can write it.
//! 4. Through a reading handle that must be that same object: no named stream other than `Zone.Identifier`, and the whole contents
//!    hashed; the hash must be the kept copy's. Size, last write and change time are taken before and after.
//! 5. Just before the shell, and again in `PreDeleteItem`: identity, and size, last write and change time unmoved. Once the
//!    contents have been read, which can take long, the Recycle Bin fit (size, path, policy) is read again too.
//!
//! The hash comes after the guard, so a writer cannot slip in between them: one that wrote earlier is in the hash, and one
//! that comes later is refused.
//!
//! # What remains open
//! * As for the basket, the shell moves BY PATH. Between `PreDeleteItem` and the move the file can be renamed away and
//!   another put at its name; that one would reach the shell. It is detected afterwards (`RecycledOther`, recoverable, or
//!   `DeletedUnexpectedly` if it does not fit).
//! * A named stream added, or a time or attribute changed, in that same window goes to the Recycle Bin with the file.
//! * Writes that bypass the file system's sharing rules (raw volume access, a faulty driver) are not seen.
//! * Once the operation ends nothing protects the kept copy, and it may still be deleted by any other means.

use crate::basket::{Basket, Source};
use crate::engine::{Outcome, RootStatus, StatsSnapshot, UnitSpec};
use crate::exec::{
    ExecError, ExecOptions, ItemReport, ItemStatus, MAX_REJECTED_NOTES, Phase, Progress,
    RecycleFail, RecycleShell, Removed, Report, StopReason, VolumeDelta, free_space, measured,
};
use crate::paths::PathKey;
use crate::plan::{Cleaner, Fit, PlanItem, UnfitReason, path_units};
use crate::protect::Verdict;
use crate::recycle;
use crate::rules::{Destination, Risk};
use crate::sys::{self, FileIdentity};
use crate::volume;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Groups whose kept copies are locked at the same time.
pub const GROUP_BATCH: usize = 8;

/// Read buffer. Cancellation is checked between two reads.
const BUFFER_BYTES: usize = 256 * 1024;

/// One file of a request: its path and the identity the search saw there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupCopy {
    pub path: PathBuf,
    pub identity: FileIdentity,
}

/// One group of identical files, as the user decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupGroup {
    /// Logical size of every file.
    pub size: u64,
    /// BLAKE3 of the whole contents.
    pub hash: [u8; 32],
    /// Copies that stay, in order of preference: the first that can be locked and verified protects the group.
    pub keep: Vec<DupCopy>,
    /// Copies to send to the Recycle Bin.
    pub send: Vec<DupCopy>,
}

/// Why a copy is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DupReason {
    /// The group keeps no copy.
    NoKeptCopy,
    /// The same file appears twice in the request (in one group or across groups), for example kept and sent, or through
    /// a hard link.
    RepeatedIdentity,
    /// A kept copy is in the basket, under something in it, or under the folder of a category in it.
    KeptInBasket,
    /// No kept copy of its group is on its volume.
    OtherVolume,
    /// No kept copy could be locked and verified (the report says what happened to the first one).
    KeptUnavailable,
    /// A kept copy is inside a Recycle Bin.
    InRecycleBin,
    Missing,
    AccessDenied,
    InUse,
    /// Not the file, size or times that were seen before.
    Changed,
    /// The contents are not the ones of the group.
    DifferentContents,
    /// It has other hard links: removing this name would free nothing.
    HardLinked,
    /// It has a named stream other than `Zone.Identifier`.
    NamedStream,
    /// Its streams could not be listed.
    StreamsUnknown,
    CloudOnly,
    Directory,
    /// A link: a reparse point that is not a cloud file on the disk.
    Reparse,
    /// The file system gives no file identity.
    NoIdentity,
    NotLocal,
    Protected,
    /// It does not fit in the Recycle Bin.
    DoesNotFit(UnfitReason),
    /// There is no room in the Recycle Bin now.
    NoRoom,
    Cancelled,
    /// Sending stopped for safety before its turn.
    Stopped,
    /// The shell did not move it; it remains in place.
    ShellRefused,
    /// Windows error code.
    Failed(u32),
}

/// How a copy ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DupStatus {
    /// Verified in the Recycle Bin.
    Recycled,
    /// Dry run: passed every check.
    WouldRecycle,
    NotSent(DupReason),
    /// As [`ItemStatus::DeletedUnexpectedly`].
    DeletedUnexpectedly,
    /// As [`ItemStatus::RecycledOther`].
    RecycledOther,
    /// As [`ItemStatus::Unverified`].
    Unverified,
}

/// A copy that approval left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupRejected {
    /// Position of the group in the request.
    pub group: usize,
    pub path: PathBuf,
    pub reason: DupReason,
    /// With [`DupReason::KeptUnavailable`]: what happened to the first kept copy.
    pub kept_problem: Option<DupReason>,
}

#[derive(Clone, Debug)]
struct PlannedGroup {
    request: usize,
    size: u64,
    hash: [u8; 32],
    /// Final paths.
    keep: Vec<DupCopy>,
    /// Never handed to anything but the Recycle Bin half of the executor.
    send: Vec<PlanItem>,
}

/// An approved request. Only [`Cleaner::approve_duplicates`] builds it.
#[derive(Clone, Debug, Default)]
pub struct DupPlan {
    groups: Vec<PlannedGroup>,
    rejected: Vec<DupRejected>,
}

impl DupPlan {
    fn items(&self) -> impl Iterator<Item = &PlanItem> {
        self.groups.iter().flat_map(|g| &g.send)
    }

    fn fitting(&self) -> impl Iterator<Item = &PlanItem> {
        self.items().filter(|i| !i.is_unfit())
    }

    /// No copy would be sent.
    pub fn is_empty(&self) -> bool {
        self.fitting().next().is_none()
    }

    /// Groups of the request with at least one copy to send.
    pub fn groups(&self) -> usize {
        self.groups
            .iter()
            .filter(|g| g.send.iter().any(|i| !i.is_unfit()))
            .map(|g| g.request)
            .collect::<HashSet<_>>()
            .len()
    }

    /// Copies that would be sent.
    pub fn copies(&self) -> usize {
        self.fitting().count()
    }

    /// Bytes on disk of those copies. Nothing is freed until the Recycle Bin is emptied.
    pub fn bytes(&self) -> u64 {
        self.fitting().map(PlanItem::bytes).sum()
    }

    /// Bytes of contents that execution will read again: each copy, and one kept copy per group (and volume). More is read
    /// if a kept copy fails and the next one is tried.
    pub fn bytes_to_read(&self) -> u64 {
        self.groups
            .iter()
            .map(|g| {
                let n = g.send.iter().filter(|i| !i.is_unfit()).count() as u64;
                if n == 0 {
                    0
                } else {
                    g.size.saturating_mul(n + 1)
                }
            })
            .sum()
    }

    /// Copies that do not fit in the Recycle Bin: they stay in place.
    pub fn unfit(&self) -> Vec<(&Path, UnfitReason)> {
        self.items()
            .filter_map(|i| match i.fit {
                Fit::Unfit(r) => Some((i.path.as_path(), r)),
                Fit::Fits => None,
            })
            .collect()
    }

    /// Bytes on disk of the copies that do not fit.
    pub fn unfit_bytes(&self) -> u64 {
        self.items()
            .filter(|i| i.is_unfit())
            .map(PlanItem::bytes)
            .sum()
    }

    /// Copies to be sent that are synced with the cloud: sending one also removes it there.
    pub fn cloud_synced(&self) -> usize {
        self.fitting().filter(|i| i.cloud_synced).count()
    }

    /// Copies left out by approval, with their reason.
    pub fn rejected(&self) -> &[DupRejected] {
        &self.rejected
    }
}

/// A copy an approval would send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupPreviewItem {
    /// Position of the group in the request.
    pub group: usize,
    pub path: PathBuf,
    /// Bytes on disk.
    pub bytes: u64,
    /// Synced with the cloud: sending it also removes it there.
    pub cloud_synced: bool,
}

/// A copy that does not fit in the Recycle Bin and stays where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupUnfit {
    pub path: PathBuf,
    /// Bytes on disk.
    pub bytes: u64,
    pub reason: UnfitReason,
}

/// What a confirmation shows of an approval. It is a plain description: nothing can be executed from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DupPreview {
    /// Groups of the request with at least one copy to send.
    pub groups: usize,
    /// Copies that would be sent.
    pub items: Vec<DupPreviewItem>,
    pub unfit: Vec<DupUnfit>,
    /// As [`DupPlan::bytes_to_read`].
    pub bytes_to_read: u64,
    pub rejected: Vec<DupRejected>,
}

impl DupPreview {
    /// Bytes on disk of the copies that would be sent.
    pub fn bytes(&self) -> u64 {
        self.items.iter().map(|i| i.bytes).sum()
    }
}

impl DupPlan {
    /// The description of this plan for the confirmation.
    pub fn preview(&self) -> DupPreview {
        let items = self
            .groups
            .iter()
            .flat_map(|g| {
                g.send
                    .iter()
                    .filter(|i| !i.is_unfit())
                    .map(|i| DupPreviewItem {
                        group: g.request,
                        path: i.path.clone(),
                        bytes: i.bytes(),
                        cloud_synced: i.cloud_synced,
                    })
            })
            .collect();
        let unfit = self
            .items()
            .filter_map(|i| match i.fit {
                Fit::Unfit(reason) => Some(DupUnfit {
                    path: i.path.clone(),
                    bytes: i.bytes(),
                    reason,
                }),
                Fit::Fits => None,
            })
            .collect();
        DupPreview {
            groups: self.groups(),
            items,
            unfit,
            bytes_to_read: self.bytes_to_read(),
            rejected: self.rejected.clone(),
        }
    }
}

/// What happened to one copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupCopyReport {
    /// Position of the group in the request.
    pub group: usize,
    pub path: PathBuf,
    pub status: DupStatus,
    /// The kept copy that was locked and verified for its group.
    pub kept: Option<PathBuf>,
    /// With [`DupReason::KeptUnavailable`]: what happened to the first kept copy.
    pub kept_problem: Option<DupReason>,
    /// What disappeared from disk, to update the tree (empty unless `Recycled`).
    pub removed: Vec<Removed>,
}

/// Result of [`Cleaner::execute_duplicates`].
#[derive(Clone, Debug, Default)]
pub struct DupReport {
    pub dry_run: bool,
    /// The user cancelled.
    pub cancelled: bool,
    /// Every copy of the request, ordered by group.
    pub copies: Vec<DupCopyReport>,
    /// Copies sent (in a dry run, that would be sent), and their bytes on disk.
    pub recycled: u64,
    pub recycled_bytes: u64,
    pub not_sent: u64,
    pub deleted_unexpectedly: u64,
    pub recycled_other: u64,
    pub unverified: u64,
    /// Bytes on disk, as approved, of the copies in `deleted_unexpectedly`.
    pub deleted_bytes: u64,
    /// As in [`Report`].
    pub freed_now: Option<i64>,
    pub volumes: Vec<VolumeDelta>,
    pub bin_total_after: Option<u64>,
    pub shell_error: Option<i32>,
    pub recycle_stopped: bool,
    pub stop_reason: Option<StopReason>,
    pub log_path: Option<PathBuf>,
    pub log_failed: bool,
    pub log_truncated: bool,
}

/// What the contents of one copy must be.
struct Want {
    size: u64,
    hash: [u8; 32],
    kept: FileIdentity,
}

/// The executor's extra rule for duplicate copies: their contents must be those of the kept copy, and must not move
/// afterwards (see the module docs and [`Cleaner::prepare_checked`](crate::exec)).
pub(crate) struct ContentCheck<'a> {
    wants: HashMap<usize, Want>,
    progress: &'a Progress,
    /// Why a copy was refused, by item id.
    reasons: Mutex<HashMap<usize, DupReason>>,
    /// Items whose bytes have been accounted for in the progress.
    read: Mutex<HashSet<usize>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the executor records a refusal; the report uses the [`DupReason`].
fn refusal(reason: DupReason) -> (ItemStatus, Outcome) {
    match reason {
        DupReason::InUse => (ItemStatus::NotRecycled(RecycleFail::InUse), Outcome::InUse),
        DupReason::Cancelled => (
            ItemStatus::Root(RootStatus::Cancelled),
            Outcome::NotRecycled,
        ),
        DupReason::DoesNotFit(_) => (
            ItemStatus::NotRecycled(RecycleFail::NoRoom),
            Outcome::NotRecycled,
        ),
        DupReason::HardLinked | DupReason::NamedStream | DupReason::StreamsUnknown => (
            ItemStatus::Root(RootStatus::Protected),
            Outcome::NotRecycled,
        ),
        _ => (ItemStatus::Root(RootStatus::Changed), Outcome::Changed),
    }
}

fn win32_reason(c: sys::Win32) -> DupReason {
    match c {
        2 | 3 => DupReason::Missing,
        sys::ACCESS_DENIED => DupReason::AccessDenied,
        sys::SHARING_VIOLATION => DupReason::InUse,
        other => DupReason::Failed(other),
    }
}

fn identity_reason(c: sys::Win32) -> DupReason {
    match c {
        // `ERROR_INVALID_FUNCTION`, `ERROR_NOT_SUPPORTED`, `ERROR_INVALID_PARAMETER`: no `FileIdInfo`.
        1 | 50 | 87 => DupReason::NoIdentity,
        other => win32_reason(other),
    }
}

fn is_cloud_only(attrs: u32) -> bool {
    attrs & sys::CLOUD_ONLY_ATTRIBUTES != 0
}

/// Is this a regular file with its contents on the disk, that will stay, and with a usable identity?
fn local_file(m: &sys::Meta) -> Result<(), DupReason> {
    if m.is_dir {
        Err(DupReason::Directory)
    } else if m.is_reparse() && !sys::is_cloud_tag(m.reparse_tag) {
        Err(DupReason::Reparse)
    } else if is_cloud_only(m.attrs) {
        Err(DupReason::CloudOnly)
    } else if m.delete_pending {
        Err(DupReason::Changed)
    } else if m.identity.file_id == 0 || m.identity.file_id == u128::MAX {
        // All zeros or all ones are what a file system without identities answers.
        Err(DupReason::NoIdentity)
    } else {
        Ok(())
    }
}

/// What the directory entry alone rules out, before anything is opened.
fn listed_file(path: &Path) -> Result<(), DupReason> {
    let attrs = sys::listing_attributes(path).map_err(win32_reason)?;
    if attrs & 0x0000_0010 != 0 {
        Err(DupReason::Directory)
    } else if is_cloud_only(attrs) {
        Err(DupReason::CloudOnly)
    } else {
        Ok(())
    }
}

/// Only the contents and the download mark.
fn plain_streams(h: &sys::Handle) -> Result<(), DupReason> {
    let names = sys::stream_names(h).map_err(|_| DupReason::StreamsUnknown)?;
    let allowed = |n: &Vec<u16>| {
        let n = String::from_utf16_lossy(n);
        n.eq_ignore_ascii_case("::$DATA") || n.eq_ignore_ascii_case(":Zone.Identifier:$DATA")
    };
    if names.iter().all(allowed) {
        Ok(())
    } else {
        Err(DupReason::NamedStream)
    }
}

/// BLAKE3 of the whole file open in `h`, which must have exactly `size` bytes. `read` counts what was added to the
/// progress.
fn hash_whole(
    h: &sys::Handle,
    path: &Path,
    size: u64,
    progress: &Progress,
    read: &mut u64,
) -> Result<[u8; 32], DupReason> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; BUFFER_BYTES];
    loop {
        if progress.is_cancelled() {
            return Err(DupReason::Cancelled);
        }
        let n = sys::read_chunk(h, &mut buf).map_err(win32_reason)?;
        if n == 0 {
            break;
        }
        if n as u64 > size - *read {
            return Err(DupReason::DifferentContents);
        }
        hasher.update(&buf[..n]);
        *read += n as u64;
        progress.bytes_hashed.fetch_add(n as u64, Ordering::Relaxed);
        #[cfg(test)]
        crate::engine::test_hooks::while_hashing(path);
    }
    #[cfg(not(test))]
    let _ = path;
    if *read != size {
        return Err(DupReason::DifferentContents);
    }
    Ok(*hasher.finalize().as_bytes())
}

/// Takes bytes that will not be read out of the total to read.
fn forget(progress: &Progress, bytes: u64) {
    progress.bytes_to_hash.fetch_sub(bytes, Ordering::Relaxed);
}

impl ContentCheck<'_> {
    fn refuse(&self, id: usize, reason: DupReason) -> (ItemStatus, Outcome) {
        lock(&self.reasons).insert(id, reason);
        refusal(reason)
    }

    /// Before the copy is opened in any way that could read it: says why it is refused when that can already be told.
    /// What this cannot tell (missing, in use, another file at the path) is left to the executor's own checks.
    pub(crate) fn before_open(&self, it: &PlanItem) -> Result<(), (ItemStatus, Outcome)> {
        let Some(want) = self.wants.get(&it.id) else {
            return Err(self.refuse(it.id, DupReason::Changed));
        };
        match listed_file(&it.path) {
            // A missing file is reported by the exclusive open.
            Ok(()) | Err(DupReason::Missing) => {}
            Err(r) => return Err(self.refuse(it.id, r)),
        }
        let Ok(m) = sys::open_for_query_no_recall(&it.path).and_then(|h| sys::meta(&h)) else {
            return Ok(());
        };
        if let Err(r) = local_file(&m) {
            return Err(self.refuse(it.id, r));
        }
        if m.identity == want.kept {
            return Err(self.refuse(it.id, DupReason::RepeatedIdentity));
        }
        if m.links > 1 {
            return Err(self.refuse(it.id, DupReason::HardLinked));
        }
        Ok(())
    }

    /// Fit was decided before any contents were read: read it again (registry and policy) for a verified copy.
    pub(crate) fn still_fits(
        &self,
        shell: &dyn RecycleShell,
        it: &PlanItem,
    ) -> Result<(), (ItemStatus, Outcome)> {
        match shell.fit_deep(
            &it.path,
            it.estimate.recycle_charge(),
            it.estimate.max_path as usize,
        ) {
            Fit::Fits => Ok(()),
            Fit::Unfit(r) => Err(self.refuse(it.id, DupReason::DoesNotFit(r))),
        }
    }

    /// With the guard handle `held` open (nobody can write the file): checks it, hashes it and returns the watch over its
    /// stamp.
    pub(crate) fn verify(
        &self,
        it: &PlanItem,
        held: &Arc<sys::Handle>,
    ) -> Result<sys::DirWatch, (ItemStatus, Outcome)> {
        let Some(want) = self.wants.get(&it.id) else {
            return Err(self.refuse(it.id, DupReason::Changed));
        };
        lock(&self.read).insert(it.id);
        let mut read = 0;
        self.verify_contents(&it.path, want, held, &mut read)
            .map_err(|r| {
                forget(self.progress, want.size - read);
                self.refuse(it.id, r)
            })
    }

    fn verify_contents(
        &self,
        path: &Path,
        want: &Want,
        held: &Arc<sys::Handle>,
        read: &mut u64,
    ) -> Result<sys::DirWatch, DupReason> {
        let check = |m: sys::Meta| {
            local_file(&m)?;
            if m.identity == want.kept {
                Err(DupReason::RepeatedIdentity)
            } else if m.links != 1 {
                Err(DupReason::HardLinked)
            } else {
                Ok(())
            }
        };
        check(sys::meta(held).map_err(identity_reason)?)?;
        let before = sys::stamp(held).map_err(win32_reason)?;
        if before.logical != want.size {
            return Err(DupReason::DifferentContents);
        }
        let reader = sys::open_for_hashing(path).map_err(win32_reason)?;
        let opened = sys::meta(&reader).map_err(identity_reason)?;
        if opened.identity != sys::meta(held).map_err(identity_reason)?.identity {
            return Err(DupReason::Changed);
        }
        plain_streams(&reader)?;
        if hash_whole(&reader, path, want.size, self.progress, read)? != want.hash {
            return Err(DupReason::DifferentContents);
        }
        check(sys::meta(held).map_err(identity_reason)?)?;
        if sys::stamp(held).map_err(win32_reason)? != before {
            return Err(DupReason::Changed);
        }
        Ok(sys::DirWatch::over_file(held.clone(), before))
    }
}

/// What stays the same for every batch of a run.
struct Run<'a> {
    opts: &'a ExecOptions,
    progress: &'a Arc<Progress>,
    sink: Option<Arc<crate::engine::EventSink>>,
    in_basket: &'a dyn Fn(&Path) -> bool,
}

/// The lock of a group's kept copy. Dropping it lets the file go.
struct Kept {
    _handle: sys::Handle,
    path: PathBuf,
    identity: FileIdentity,
}

/// A file as approval saw it.
struct Seen {
    meta: sys::Meta,
    handle: sys::Handle,
    path: PathBuf,
}

/// What approval saw of a file that is what the request says it is.
fn see(copy: &DupCopy, size: u64) -> Result<Seen, DupReason> {
    if !PathKey::new(&copy.path).is_drive_path() {
        return Err(DupReason::NotLocal);
    }
    listed_file(&copy.path)?;
    let handle = sys::open_for_query_no_recall(&copy.path).map_err(win32_reason)?;
    let meta = sys::meta(&handle).map_err(identity_reason)?;
    local_file(&meta)?;
    if meta.identity != copy.identity || meta.logical != size {
        return Err(DupReason::Changed);
    }
    let path = sys::final_path(&handle).map_err(win32_reason)?;
    if !volume::is_local_path(&path) {
        return Err(DupReason::NotLocal);
    }
    Ok(Seen { meta, handle, path })
}

impl Cleaner {
    /// Would executing `basket` delete the file at `path`? The basket's paths are compared as written and as the files
    /// they name (long names, links in folders above); one that cannot be resolved is compared as written only.
    fn in_basket<'a>(&self, basket: &'a Basket) -> impl Fn(&Path) -> bool + use<'a> {
        let resolve = |p: &Path| {
            let h = sys::open_for_query_no_recall(p).ok()?;
            sys::final_path(&h).ok().map(|f| PathKey::new(&f))
        };
        // What is deleted with everything under it, and folders of which only the contents are.
        let mut roots = Vec::new();
        let mut contents = Vec::new();
        for source in basket.sources() {
            match source {
                // Also the roots that are rejected now, and whatever their minimum age: when in doubt, the group stays.
                Source::Category(id) => {
                    for check in self.roots.category_root_checks(*id) {
                        roots.push(PathKey::new(&check.raw));
                        roots.extend(resolve(&check.raw));
                        if let Ok(root) = check.result {
                            roots.push(PathKey::new(&root.path));
                        }
                    }
                }
                Source::Path(p) => roots.extend(resolve(p)),
                Source::ContentsOf(p) => contents.extend(resolve(p)),
                // What is already in a Recycle Bin is never a kept copy.
                Source::EmptyBin => {}
            }
        }
        move |path: &Path| {
            let key = PathKey::new(path);
            basket.covers(&key)
                || roots.iter().any(|r| key.is_same_or_under(r))
                || contents
                    .iter()
                    .any(|r| key != *r && key.is_same_or_under(r))
        }
    }

    /// Checks a request and turns it into a [`DupPlan`]. Nothing is read from the files and nothing is modified. A
    /// cancelled approval returns an empty plan.
    ///
    /// `basket` is what the user has in the basket now: a group with a kept copy that it would delete is rejected.
    pub fn approve_duplicates(
        &self,
        groups: &[DupGroup],
        basket: &Basket,
        cancel: &Arc<AtomicBool>,
    ) -> DupPlan {
        let mut times: HashMap<FileIdentity, u32> = HashMap::new();
        for g in groups {
            for c in g.keep.iter().chain(&g.send) {
                *times.entry(c.identity).or_default() += 1;
            }
        }
        let in_basket = self.in_basket(basket);
        let mut plan = DupPlan::default();
        let mut next_id = 0;
        for (request, g) in groups.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return DupPlan::default();
            }
            let reject_all = |plan: &mut DupPlan, reason, kept_problem| {
                plan.rejected.extend(g.send.iter().map(|c| DupRejected {
                    group: request,
                    path: c.path.clone(),
                    reason,
                    kept_problem,
                }));
            };
            if g.keep.is_empty() {
                reject_all(&mut plan, DupReason::NoKeptCopy, None);
                continue;
            }
            if g.keep
                .iter()
                .chain(&g.send)
                .any(|c| times.get(&c.identity).is_some_and(|&n| n > 1))
            {
                reject_all(&mut plan, DupReason::RepeatedIdentity, None);
                continue;
            }
            if g.keep.iter().any(|c| in_basket(&c.path)) {
                reject_all(&mut plan, DupReason::KeptInBasket, None);
                continue;
            }
            let mut keep = Vec::new();
            let mut problem = None;
            // Volumes on which a kept copy failed, with what happened to it.
            let mut failed = Vec::new();
            for c in &g.keep {
                let seen = see(c, g.size).and_then(|s| {
                    if self.shell.is_bin_path(&s.path) {
                        Err(DupReason::InRecycleBin)
                    } else {
                        Ok(s)
                    }
                });
                match seen {
                    Ok(s) => keep.push(DupCopy {
                        path: s.path,
                        identity: c.identity,
                    }),
                    Err(r) => {
                        problem.get_or_insert(r);
                        failed.push((c.identity.volume_serial, r));
                    }
                }
            }
            // The basket can also name the path the file really has.
            if keep.iter().any(|c| in_basket(&c.path)) {
                reject_all(&mut plan, DupReason::KeptInBasket, None);
                continue;
            }
            if keep.is_empty() {
                reject_all(&mut plan, DupReason::KeptUnavailable, problem);
                continue;
            }
            // One planned group per volume: a kept copy only protects the copies on its own.
            let mut volumes: Vec<(u64, Vec<PlanItem>)> = Vec::new();
            for c in &g.send {
                let volume = c.identity.volume_serial;
                let refused = if keep.iter().any(|k| k.identity.volume_serial == volume) {
                    match self.approve_copy(c, g.size, next_id) {
                        Ok(item) => {
                            next_id += 1;
                            match volumes.iter_mut().find(|(v, _)| *v == volume) {
                                Some((_, send)) => send.push(item),
                                None => volumes.push((volume, vec![item])),
                            }
                            None
                        }
                        Err(reason) => Some((reason, None)),
                    }
                } else {
                    Some(match failed.iter().find(|(v, _)| *v == volume) {
                        Some(&(_, r)) => (DupReason::KeptUnavailable, Some(r)),
                        None => (DupReason::OtherVolume, None),
                    })
                };
                if let Some((reason, kept_problem)) = refused {
                    plan.rejected.push(DupRejected {
                        group: request,
                        path: c.path.clone(),
                        reason,
                        kept_problem,
                    });
                }
            }
            for (volume, send) in volumes {
                plan.groups.push(PlannedGroup {
                    request,
                    size: g.size,
                    hash: g.hash,
                    keep: keep
                        .iter()
                        .filter(|k| k.identity.volume_serial == volume)
                        .cloned()
                        .collect(),
                    send,
                });
            }
        }
        plan
    }

    fn approve_copy(&self, copy: &DupCopy, size: u64, id: usize) -> Result<PlanItem, DupReason> {
        let Seen { meta, handle, path } = see(copy, size)?;
        if meta.links > 1 {
            return Err(DupReason::HardLinked);
        }
        if self.shell.is_bin_path(&path)
            || self.protection.target_verdict(&PathKey::new(&path)) != Verdict::Allowed
        {
            return Err(DupReason::Protected);
        }
        plain_streams(&handle)?;
        let cloud = meta.is_reparse();
        let estimate = StatsSnapshot {
            bytes: meta.alloc,
            logical: meta.logical,
            files: 1,
            max_path: path_units(&path) as u64,
            ..StatsSnapshot::default()
        };
        let fit = self.fit_deep(&path, estimate.recycle_charge(), path_units(&path));
        Ok(PlanItem {
            id,
            category: None,
            path: path.clone(),
            risk: Risk::Review,
            destination: Destination::Recycle,
            fit,
            spec: UnitSpec::Entry {
                path: path.clone(),
                approved: meta.identity,
                approved_tag: if cloud { meta.reparse_tag } else { 0 },
                approved_links: 1,
                is_dir: false,
            },
            min_age: Duration::ZERO,
            estimate,
            cloud_synced: cloud,
            hard_linked: false,
            volume: volume::volume_root(&path),
            diagnostic_path: self.roots.is_diagnostic_path(&path),
        })
    }

    /// Locks and verifies the first kept copy of `g` that passes. `Err` carries what happened to the first one tried.
    fn lock_kept(&self, g: &PlannedGroup, progress: &Progress) -> Result<Kept, DupReason> {
        let mut first = None;
        for (i, copy) in g.keep.iter().enumerate() {
            if i > 0 {
                progress.bytes_to_hash.fetch_add(g.size, Ordering::Relaxed);
            }
            let mut read = 0;
            match self.verify_kept(g, copy, progress, &mut read) {
                Ok(handle) => {
                    return Ok(Kept {
                        _handle: handle,
                        path: copy.path.clone(),
                        identity: copy.identity,
                    });
                }
                Err(r) => {
                    forget(progress, g.size - read);
                    if r == DupReason::Cancelled {
                        return Err(r);
                    }
                    first.get_or_insert(r);
                }
            }
        }
        Err(first.unwrap_or(DupReason::Missing))
    }

    fn verify_kept(
        &self,
        g: &PlannedGroup,
        copy: &DupCopy,
        progress: &Progress,
        read: &mut u64,
    ) -> Result<sys::Handle, DupReason> {
        if progress.is_cancelled() {
            return Err(DupReason::Cancelled);
        }
        #[cfg(test)]
        crate::engine::test_hooks::before_open(&copy.path);
        listed_file(&copy.path)?;
        let h = sys::open_kept(&copy.path).map_err(win32_reason)?;
        let check = || {
            let m = sys::meta(&h).map_err(identity_reason)?;
            local_file(&m)?;
            if m.identity != copy.identity || m.logical != g.size {
                Err(DupReason::Changed)
            } else {
                Ok(())
            }
        };
        check()?;
        // The path the lock sits on must still be the approved one: the basket was compared with it.
        let path = sys::final_path(&h).map_err(win32_reason)?;
        if !volume::is_local_path(&path) {
            return Err(DupReason::NotLocal);
        }
        if PathKey::new(&path) != PathKey::new(&copy.path) {
            return Err(DupReason::Changed);
        }
        if self.shell.is_bin_path(&path) {
            return Err(DupReason::InRecycleBin);
        }
        if hash_whole(&h, &copy.path, g.size, progress, read)? != g.hash {
            return Err(DupReason::DifferentContents);
        }
        check()?;
        Ok(h)
    }

    /// Sends the copies of an approved request to the Recycle Bin. Blocks; progress and cancellation go through
    /// `progress`. `opts.allow_unfit_permanent` and `opts.allow_local_mail_permanent` have no effect: nothing here
    /// asks for a permanent deletion.
    ///
    /// `basket` must be the live one, as it is now: a group with a kept copy it covers is not touched, whatever it held at
    /// approval.
    ///
    /// The same gates as [`Cleaner::execute`] apply (never elevated, never without a usable log), and Recycle Bin fit is
    /// recalculated first. [`ExecError::NeedsReconfirm`], with the ids of the copies whose fit changed, means that the
    /// request has to be approved again. While contents are read the phase is [`Phase::Recycling`], and
    /// `progress.bytes_to_hash` grows if a second kept copy has to be tried.
    pub fn execute_duplicates(
        &self,
        plan: &DupPlan,
        basket: &Basket,
        opts: &ExecOptions,
        progress: &Arc<Progress>,
    ) -> Result<DupReport, ExecError> {
        progress.set_phase(Phase::Preparing);
        self.gate(opts)?;
        if let Some(l) = &opts.log {
            l.cancel_on_error(progress.cancel_flag());
            for r in plan.rejected.iter().take(MAX_REJECTED_NOTES) {
                l.write_rejected(&r.path, &format!("Duplicate: {:?}", r.reason));
            }
            if plan.rejected.len() > MAX_REJECTED_NOTES {
                l.write_rejected(
                    Path::new("..."),
                    &format!(
                        "{} más sin anotar",
                        plan.rejected.len() - MAX_REJECTED_NOTES
                    ),
                );
            }
        }
        let changed: Vec<usize> = plan
            .items()
            .filter(|i| {
                self.fit_deep(
                    &i.path,
                    i.estimate.recycle_charge(),
                    i.estimate.max_path as usize,
                ) != i.fit
            })
            .map(|i| i.id)
            .collect();
        if !changed.is_empty() {
            if let Some(l) = &opts.log {
                let _ = l.discard();
            }
            return Err(ExecError::NeedsReconfirm(changed));
        }

        let mut report = DupReport {
            dry_run: opts.dry_run,
            log_path: opts.log.as_ref().map(|l| l.path().to_path_buf()),
            ..DupReport::default()
        };
        report
            .copies
            .extend(plan.rejected.iter().map(|r| DupCopyReport {
                group: r.group,
                path: r.path.clone(),
                status: DupStatus::NotSent(r.reason),
                kept: None,
                kept_problem: r.kept_problem,
                removed: Vec::new(),
            }));
        progress.set_items_total(plan.items().count());
        progress
            .bytes_to_hash
            .store(plan.bytes_to_read(), Ordering::Relaxed);

        let mut roots: Vec<PathBuf> = Vec::new();
        for r in plan.fitting().filter_map(|i| i.volume.clone()) {
            if !roots.contains(&r) {
                roots.push(r);
            }
        }
        let before = free_space(&roots);
        let in_basket = self.in_basket(basket);
        let run = Run {
            opts,
            progress,
            sink: opts.log.as_ref().map(|l| l.sink()),
            in_basket: &in_basket,
        };
        // What the recycling code accumulates across batches (safety stop, shell error).
        let mut shell = Report {
            dry_run: opts.dry_run,
            ..Report::default()
        };

        for batch in plan.groups.chunks(GROUP_BATCH) {
            progress.set_phase(Phase::Recycling);
            self.duplicate_batch(batch, &run, &mut shell, &mut report);
        }

        progress.set_phase(Phase::Verifying);
        report.copies.sort_by_key(|c| c.group);
        for c in &report.copies {
            match c.status {
                DupStatus::Recycled | DupStatus::WouldRecycle => report.recycled += 1,
                DupStatus::NotSent(_) => report.not_sent += 1,
                DupStatus::DeletedUnexpectedly => report.deleted_unexpectedly += 1,
                DupStatus::RecycledOther => report.recycled_other += 1,
                DupStatus::Unverified => report.unverified += 1,
            }
        }
        report.shell_error = shell.shell_error;
        report.recycle_stopped = shell.recycle_stopped;
        report.stop_reason = shell.stop_reason;
        if !opts.dry_run {
            if report.recycled > 0 || report.recycled_other > 0 {
                report.bin_total_after = recycle::bin_totals().ok().map(|t| t.1);
            }
            (report.volumes, report.freed_now) = measured(&roots, &before);
        }
        if let Some(l) = &opts.log {
            l.write_note(
                "summary",
                &format!(
                    "definitivo {} B; papelera {} B; liberado ahora {:?}; duplicados enviados {}; sin enviar {}; borrados por la shell {}; otro objeto en la papelera {}; sin verificar {}",
                    report.deleted_bytes,
                    report.recycled_bytes,
                    report.freed_now,
                    report.recycled,
                    report.not_sent,
                    report.deleted_unexpectedly,
                    report.recycled_other,
                    report.unverified
                ),
            );
            let _ = l.sync();
        }
        report.log_failed = opts.log.as_ref().is_some_and(|l| !l.ok());
        report.log_truncated = opts.log.as_ref().is_some_and(|l| l.truncated());
        report.cancelled = progress.user_cancelled();
        progress.set_phase(Phase::Done);
        Ok(report)
    }

    /// One batch: lock the kept copy of each group, send the copies of the locked groups, then release.
    fn duplicate_batch(
        &self,
        batch: &[PlannedGroup],
        run: &Run<'_>,
        shell: &mut Report,
        report: &mut DupReport,
    ) {
        let (opts, progress) = (run.opts, run.progress);
        let mut locks: Vec<Kept> = Vec::with_capacity(batch.len());
        let mut items: Vec<&PlanItem> = Vec::new();
        // For each item: its group in the request and, once locked, the kept copy.
        let mut of: HashMap<usize, (usize, PathBuf)> = HashMap::new();
        let mut wants: HashMap<usize, Want> = HashMap::new();
        for g in batch {
            let left_out = |i: &PlanItem, reason, kept_problem| DupCopyReport {
                group: g.request,
                path: i.path.clone(),
                status: DupStatus::NotSent(reason),
                kept: None,
                kept_problem,
                removed: Vec::new(),
            };
            let mut skipped = Vec::new();
            for i in &g.send {
                if let Fit::Unfit(r) = i.fit {
                    skipped.push(left_out(i, DupReason::DoesNotFit(r), None));
                }
            }
            let sendable: Vec<&PlanItem> = g.send.iter().filter(|i| !i.is_unfit()).collect();
            if !sendable.is_empty() {
                let not_locked = if shell.recycle_stopped {
                    forget(progress, g.size);
                    Some((DupReason::Stopped, None))
                } else if progress.is_cancelled() {
                    forget(progress, g.size);
                    Some((DupReason::Cancelled, None))
                } else if g.keep.iter().any(|c| (run.in_basket)(&c.path)) {
                    forget(progress, g.size);
                    Some((DupReason::KeptInBasket, None))
                } else {
                    match self.lock_kept(g, progress) {
                        Ok(kept) => {
                            if let Some(l) = &opts.log {
                                let hex: String =
                                    g.hash.iter().map(|b| format!("{b:02x}")).collect();
                                l.write_note(
                                    "duplicate-kept",
                                    &format!(
                                        "{} blake3={hex} bytes={}",
                                        kept.path.display(),
                                        g.size
                                    ),
                                );
                            }
                            for i in &sendable {
                                of.insert(i.id, (g.request, kept.path.clone()));
                                wants.insert(
                                    i.id,
                                    Want {
                                        size: g.size,
                                        hash: g.hash,
                                        kept: kept.identity,
                                    },
                                );
                            }
                            items.extend(&sendable);
                            locks.push(kept);
                            None
                        }
                        Err(DupReason::Cancelled) => Some((DupReason::Cancelled, None)),
                        Err(problem) => Some((DupReason::KeptUnavailable, Some(problem))),
                    }
                };
                if let Some((reason, problem)) = not_locked {
                    forget(progress, g.size.saturating_mul(sendable.len() as u64));
                    skipped.extend(sendable.iter().map(|i| left_out(i, reason, problem)));
                }
            }
            for c in skipped {
                progress.add_item_done();
                self.note_skipped(opts, &c);
                report.copies.push(c);
            }
        }
        if items.is_empty() {
            return;
        }
        let check = ContentCheck {
            wants,
            progress,
            reasons: Mutex::default(),
            read: Mutex::default(),
        };
        let done = shell.items.len();
        self.recycle_items(
            &items,
            opts,
            progress,
            run.sink.clone(),
            shell,
            Some(&check),
        );
        for it in &items {
            if !lock(&check.read).contains(&it.id) {
                forget(progress, check.wants.get(&it.id).map_or(0, |w| w.size));
            }
        }
        let reasons = lock(&check.reasons);
        for ir in &shell.items[done..] {
            let Some((group, kept)) = of.get(&ir.id) else {
                continue;
            };
            let status = dup_status(ir, reasons.get(&ir.id).copied());
            if matches!(status, DupStatus::Recycled | DupStatus::WouldRecycle) {
                report.recycled_bytes += ir.stats.bytes;
            } else if status == DupStatus::DeletedUnexpectedly {
                report.deleted_bytes += items
                    .iter()
                    .find(|i| i.id == ir.id)
                    .map_or(0, |i| i.estimate.bytes);
            }
            let c = DupCopyReport {
                group: *group,
                path: ir.path.clone(),
                status,
                kept: Some(kept.clone()),
                kept_problem: None,
                removed: ir.removed.clone(),
            };
            self.note_skipped(opts, &c);
            report.copies.push(c);
        }
        // Only now, with every copy judged, are the kept copies let go.
        drop(locks);
    }

    fn note_skipped(&self, opts: &ExecOptions, c: &DupCopyReport) {
        if let (Some(l), DupStatus::NotSent(reason)) = (&opts.log, c.status) {
            let detail = c
                .kept_problem
                .map_or_else(String::new, |p| format!(" ({p:?})"));
            l.write_note(
                "duplicate-skipped",
                &format!("{} -> {reason:?}{detail}", c.path.display()),
            );
        }
    }
}

/// The report's status of a copy: what the executor judged, with the reason the contents rule recorded.
fn dup_status(ir: &ItemReport, recorded: Option<DupReason>) -> DupStatus {
    let reason = match ir.status {
        ItemStatus::Recycled => return DupStatus::Recycled,
        ItemStatus::WouldRecycle => return DupStatus::WouldRecycle,
        ItemStatus::DeletedUnexpectedly => return DupStatus::DeletedUnexpectedly,
        ItemStatus::RecycledOther => return DupStatus::RecycledOther,
        ItemStatus::Unverified => return DupStatus::Unverified,
        ItemStatus::NotRecycled(f) => match f {
            RecycleFail::InUse => DupReason::InUse,
            RecycleFail::Denied => DupReason::AccessDenied,
            RecycleFail::NoRoom => DupReason::NoRoom,
            RecycleFail::Stopped => DupReason::Stopped,
            RecycleFail::NotProcessed | RecycleFail::Aborted | RecycleFail::Shell(_) => {
                DupReason::ShellRefused
            }
        },
        ItemStatus::Root(r) => match r {
            RootStatus::Missing => DupReason::Missing,
            RootStatus::Protected => DupReason::Protected,
            RootStatus::NotLocal => DupReason::NotLocal,
            RootStatus::Cancelled => DupReason::Cancelled,
            RootStatus::InUse => DupReason::InUse,
            RootStatus::Denied => DupReason::AccessDenied,
            RootStatus::Failed(c) => DupReason::Failed(c),
            _ => DupReason::Changed,
        },
        // The recycling code produces neither: nothing here is ever deleted permanently.
        ItemStatus::Done | ItemStatus::SkippedUnfit => DupReason::Changed,
    };
    DupStatus::NotSent(recorded.unwrap_or(reason))
}

#[cfg(test)]
#[path = "duplicates_tests.rs"]
mod tests;
