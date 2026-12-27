//! Stages 2 and 3: open each candidate, check it through its handle and hash it.

use crate::inspect::{self, Facts};
use crate::select::select;
use crate::{
    FileEntry, FileIdentity, FindError, Group, Options, Phase, Progress, Report, SkipReason,
    Skipped, pool, sys,
};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tesela_model::{NodeId, View, flags};

/// Bytes hashed at each end of a file in stage 2.
const END_BYTES: u64 = 8 * 1024;
/// Files of up to this size are hashed whole in stage 2.
const WHOLE_BYTES: u64 = 2 * END_BYTES;
/// Read buffer of each thread. Cancellation is checked between two reads.
const BUFFER_BYTES: usize = 256 * 1024;

const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PATH_NOT_FOUND: i32 = 3;

/// A file to compare, with what the tree knows about it.
#[derive(Debug)]
struct Candidate {
    node: NodeId,
    size: u64,
    mtime: u32,
    /// The tree marks it as a cloud item.
    cloud: bool,
    path: PathBuf,
}

/// A candidate that was read, with what its handle said after the last read.
#[derive(Debug)]
struct Sample {
    facts: Facts,
    identity: FileIdentity,
    hash: [u8; 32],
}

/// Whether each volume can share clusters between files. Asked once per volume, on the first file read there.
#[derive(Default)]
struct Volumes(Mutex<Vec<(u64, bool)>>);

impl Volumes {
    fn lock(&self) -> MutexGuard<'_, Vec<(u64, bool)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, serial: u64, file: &File) {
        let mut known = self.lock();
        if !known.iter().any(|&(s, _)| s == serial) {
            known.push((serial, sys::may_share_clusters(file)));
        }
    }

    fn may_share_clusters(&self, serial: u64) -> bool {
        let known = self.lock();
        let found = known.iter().find(|&&(s, _)| s == serial);
        found.is_none_or(|&(_, shares)| shares)
    }
}

#[cfg(test)]
type Hook = Option<Box<dyn Fn(&Path) + Send + Sync>>;

/// Lets the tests act in the middle of a read. It is empty outside them.
#[derive(Default)]
pub(crate) struct Hooks {
    /// Stage 2: the ends have been read, the file is not checked again yet.
    #[cfg(test)]
    ends_read: Hook,
    /// Stage 3: a block has been read.
    #[cfg(test)]
    block_read: Hook,
}

impl Hooks {
    fn ends_read(&self, path: &Path) {
        #[cfg(test)]
        if let Some(f) = &self.ends_read {
            f(path);
        }
        #[cfg(not(test))]
        let _ = path;
    }

    fn block_read(&self, path: &Path) {
        #[cfg(test)]
        if let Some(f) = &self.block_read {
            f(path);
        }
        #[cfg(not(test))]
        let _ = path;
    }
}

/// Why a path could not be opened or looked up. `gone` is the reason if it is no longer there.
fn path_reason(e: &io::Error, gone: SkipReason) -> SkipReason {
    match e.raw_os_error() {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => gone,
        _ => SkipReason::CouldNotOpen,
    }
}

/// For what the tree marks as cloud: looks at the directory entry, without opening the file. Only a listing reports
/// `RECALL_ON_OPEN`, and opening such an item can fetch it. `path` is verbatim.
fn check_entry(path: &[u16], gone: SkipReason) -> Result<(), SkipReason> {
    let name = inspect::file_name(path);
    // A name with wildcards would be looked up as a pattern, and could answer for another file.
    if inspect::is_pattern(name) {
        return Err(SkipReason::CouldNotOpen);
    }
    let entry = sys::find_entry(path).map_err(|e| path_reason(&e, gone))?;
    if entry.name != name {
        return Err(gone);
    }
    inspect::listing_verdict(entry.attrs)
}

/// Opens a candidate and checks that it may be read. `gone` is the reason if it is no longer there.
fn open(
    path: &Path,
    cloud: bool,
    sequential: bool,
    gone: SkipReason,
) -> Result<(File, Facts, FileIdentity), SkipReason> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let wide = inspect::verbatim(&wide);
    if cloud {
        check_entry(&wide, gone)?;
    }
    let file = sys::open_for_reading(&wide, sequential).map_err(|e| path_reason(&e, gone))?;
    let facts = sys::facts(&file).map_err(|_| SkipReason::CouldNotOpen)?;
    let identity = inspect::readable(&facts)?;
    Ok((file, facts, identity))
}

/// Queries the file again after a read and fails if it did not stay as it was. Returns what the handle says now.
fn check_after(file: &File, before: &Facts) -> Result<Facts, SkipReason> {
    let after = sys::facts(file).map_err(|_| SkipReason::CouldNotRead)?;
    if inspect::stayed(before, &after) {
        Ok(after)
    } else {
        Err(SkipReason::ChangedWhileReading)
    }
}

fn read_reason(e: &io::Error) -> SkipReason {
    match e.kind() {
        // Shorter than its own size said.
        io::ErrorKind::UnexpectedEof => SkipReason::ChangedWhileReading,
        _ => SkipReason::CouldNotRead,
    }
}

/// How much of a file of `size` bytes stage 2 reads.
fn ends_bytes(size: u64) -> u64 {
    size.min(WHOLE_BYTES)
}

/// Stage 2: the ends of the file, or all of it if it is small. `buf` holds at least `WHOLE_BYTES`.
fn hash_ends(
    c: &Candidate,
    buf: &mut [u8],
    volumes: &Volumes,
    hooks: &Hooks,
) -> Result<Sample, SkipReason> {
    let (mut file, facts, identity) = open(&c.path, c.cloud, false, SkipReason::ChangedSinceScan)?;
    if !inspect::matches_scan(&facts, c.size, c.mtime) {
        return Err(SkipReason::ChangedSinceScan);
    }
    volumes.note(identity.volume_serial, &file);
    let len = ends_bytes(c.size) as usize;
    let buf = &mut buf[..len];
    let read = if c.size <= WHOLE_BYTES {
        file.read_exact(buf)
    } else {
        let (head, tail) = buf.split_at_mut(END_BYTES as usize);
        file.read_exact(head)
            .and_then(|()| file.seek(SeekFrom::Start(c.size - END_BYTES)))
            .and_then(|_| file.read_exact(tail))
    };
    read.map_err(|e| read_reason(&e))?;
    hooks.ends_read(&c.path);
    let facts = check_after(&file, &facts)?;
    Ok(Sample {
        facts,
        identity,
        hash: *blake3::hash(buf).as_bytes(),
    })
}

/// Stage 3: the whole file, which must still be the one stage 2 read. `on_block` receives the length of each block and
/// can stop the read, which returns `Ok(None)`. Otherwise returns what the handle says after the read, and the hash.
fn hash_contents(
    c: &Candidate,
    first: &Facts,
    buf: &mut [u8],
    on_block: &mut dyn FnMut(usize) -> ControlFlow<()>,
) -> Result<Option<(Facts, [u8; 32])>, SkipReason> {
    let (mut file, facts, _) = open(&c.path, c.cloud, true, SkipReason::ChangedWhileReading)?;
    // `unchanged` includes the identity: a different file under the same name is rejected.
    if !inspect::unchanged(first, &facts) {
        return Err(SkipReason::ChangedWhileReading);
    }
    let mut hasher = blake3::Hasher::new();
    let mut total = 0u64;
    loop {
        let n = match file.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(read_reason(&e)),
        };
        total += n as u64;
        if total > facts.size {
            return Err(SkipReason::ChangedWhileReading);
        }
        hasher.update(&buf[..n]);
        if on_block(n).is_break() {
            return Ok(None);
        }
    }
    if total != facts.size {
        return Err(SkipReason::ChangedWhileReading);
    }
    let after = check_after(&file, &facts)?;
    Ok(Some((after, *hasher.finalize().as_bytes())))
}

/// Candidates that share size, volume and hash, in the order they came in (by path). Lone ones are dropped.
fn matching(mut read: Vec<(Candidate, Sample)>) -> Vec<Vec<(Candidate, Sample)>> {
    let key = |(c, s): &(Candidate, Sample)| (c.size, s.identity.volume_serial, s.hash);
    // Stable: the path order survives inside each set.
    read.sort_by_key(key);
    let mut sets: Vec<Vec<(Candidate, Sample)>> = Vec::new();
    for item in read {
        match sets.last_mut() {
            Some(set) if key(&set[0]) == key(&item) => set.push(item),
            _ => sets.push(vec![item]),
        }
    }
    sets.retain(|set| set.len() > 1);
    sets
}

fn group(set: Vec<(Candidate, Sample)>, volumes: &Volumes) -> Group {
    Group {
        size: set[0].0.size,
        hash: set[0].1.hash,
        may_share_clusters: volumes.may_share_clusters(set[0].1.identity.volume_serial),
        files: set
            .into_iter()
            .map(|(c, s)| FileEntry {
                node: c.node,
                path: c.path,
                identity: s.identity,
                links: s.facts.links,
                modified: inspect::system_time(s.facts.modified),
                created: inspect::system_time(s.facts.created),
                alloc: s.facts.alloc,
            })
            .collect(),
    }
}

pub(crate) fn run(
    view: View<'_>,
    options: &Options,
    progress: &Progress,
    cancel: &AtomicBool,
    hooks: &Hooks,
) -> Result<Report, FindError> {
    let selection = select(view, options, cancel);
    let mut skipped = Skipped::default();
    skipped.add(SkipReason::Link, selection.links);
    let mut report = Report {
        project_folders: selection.project_folders,
        rejected_roots: selection.rejected_roots,
        partial_roots: selection.partial_roots,
        unlisted_folders: selection.unlisted_folders,
        ..Report::default()
    };
    let groups = if cancel.load(Ordering::Relaxed) {
        None
    } else {
        compare(
            view,
            &selection.files,
            options,
            progress,
            cancel,
            hooks,
            &mut skipped,
        )?
    };
    report.skipped = skipped;
    match groups {
        Some(groups) => report.groups = groups,
        None => report.cancelled = true,
    }
    Ok(report)
}

/// Stages 2 and 3. `None` if cancelled.
fn compare(
    view: View<'_>,
    files: &[(u64, NodeId)],
    options: &Options,
    progress: &Progress,
    cancel: &AtomicBool,
    hooks: &Hooks,
    skipped: &mut Skipped,
) -> Result<Option<Vec<Group>>, FindError> {
    let tree = view.tree();
    let mut candidates = Vec::with_capacity(files.len());
    for &(size, node) in files {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        candidates.push(Candidate {
            node,
            size,
            mtime: tree.mtime(node),
            cloud: tree.node(node).flags & flags::CLOUD != 0,
            path: tree.path(node),
        });
    }
    // Path order decides which name stands for a file with several, and how the files of a group are listed.
    candidates.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));

    // Stage 2.
    progress.enter(
        Phase::Ends,
        candidates.len() as u64,
        candidates.iter().map(|c| ends_bytes(c.size)).sum(),
    );
    let volumes = Volumes::default();
    let ends = pool::run(
        &candidates,
        options.threads,
        BUFFER_BYTES,
        cancel,
        |c, buf| {
            let outcome = hash_ends(c, buf, &volumes, hooks);
            match outcome {
                Ok(_) => progress
                    .bytes_read
                    .fetch_add(ends_bytes(c.size), Ordering::Relaxed),
                Err(_) => progress
                    .bytes_total
                    .fetch_sub(ends_bytes(c.size), Ordering::Relaxed),
            };
            progress.files_done.fetch_add(1, Ordering::Relaxed);
            outcome
        },
    )?;
    let Some(ends) = ends else {
        return Ok(None);
    };
    let mut seen = HashSet::new();
    let mut read = Vec::new();
    for (candidate, outcome) in candidates.into_iter().zip(ends) {
        match outcome {
            // Hard links are one file, not copies.
            Ok(sample) if seen.insert(sample.identity) => read.push((candidate, sample)),
            Ok(_) => {}
            Err(reason) => skipped.add(reason, 1),
        }
    }

    // Small files have been read whole: their sets are already groups.
    let mut groups = Vec::new();
    let mut pending = Vec::new();
    for set in matching(read) {
        if set[0].0.size <= WHOLE_BYTES {
            groups.push(group(set, &volumes));
        } else {
            pending.extend(set);
        }
    }

    // Stage 3.
    progress.enter(
        Phase::Contents,
        pending.len() as u64,
        pending.iter().map(|(c, _)| c.size).sum(),
    );
    let contents = pool::run(
        &pending,
        options.threads,
        BUFFER_BYTES,
        cancel,
        |(c, sample), buf| {
            let mut counted = 0u64;
            let outcome = hash_contents(c, &sample.facts, buf, &mut |n| {
                let step = (n as u64).min(c.size - counted);
                counted += step;
                progress.bytes_read.fetch_add(step, Ordering::Relaxed);
                hooks.block_read(&c.path);
                if cancel.load(Ordering::Relaxed) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            });
            progress
                .bytes_total
                .fetch_sub(c.size - counted, Ordering::Relaxed);
            progress.files_done.fetch_add(1, Ordering::Relaxed);
            outcome
        },
    )?;
    let Some(contents) = contents else {
        return Ok(None);
    };
    let mut read = Vec::new();
    for ((candidate, sample), outcome) in pending.into_iter().zip(contents) {
        match outcome {
            // The entry of the group is built from the last read.
            Ok(Some((facts, hash))) => read.push((
                candidate,
                Sample {
                    facts,
                    hash,
                    ..sample
                },
            )),
            // Stopped by cancellation.
            Ok(None) => return Ok(None),
            Err(reason) => skipped.add(reason, 1),
        }
    }
    groups.extend(matching(read).into_iter().map(|set| group(set, &volumes)));

    groups.sort_by(|a, b| {
        (Reverse(a.recoverable()), Reverse(a.size))
            .cmp(&(Reverse(b.recoverable()), Reverse(b.size)))
            // No file is in two groups, so the first path settles every tie.
            .then_with(|| a.files[0].path.as_os_str().cmp(b.files[0].path.as_os_str()))
    });
    Ok((!cancel.load(Ordering::Relaxed)).then_some(groups))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};
    use tesela_model::{Batch, EntryData, FinishOptions, Tree, TreeBuilder};
    use tesela_scanner::{ScanOptions, scan};

    const SIZE: usize = 100_000;
    /// Several read blocks.
    const BIG: usize = 2 * BUFFER_BYTES + 1000;
    const ATTR_OFFLINE: u32 = 0x1000;

    fn facts_of(path: &Path) -> Facts {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        sys::facts(&sys::open_for_reading(&inspect::verbatim(&wide), false).unwrap()).unwrap()
    }

    /// A candidate built from the file as it is now.
    fn candidate(path: &Path) -> Candidate {
        let facts = facts_of(path);
        Candidate {
            node: 1,
            size: facts.size,
            mtime: inspect::unix_seconds(facts.modified),
            cloud: false,
            path: path.to_path_buf(),
        }
    }

    fn ends(c: &Candidate) -> Result<Sample, SkipReason> {
        hash_ends(
            c,
            &mut vec![0; BUFFER_BYTES],
            &Volumes::default(),
            &Hooks::default(),
        )
    }

    fn sample(c: &Candidate) -> Sample {
        ends(c).unwrap()
    }

    /// Hashes the contents, running `meddle` after the first block.
    fn contents_while(
        c: &Candidate,
        first: &Facts,
        meddle: impl FnOnce(),
    ) -> Result<Option<[u8; 32]>, SkipReason> {
        let mut meddle = Some(meddle);
        hash_contents(c, first, &mut [0; 4096], &mut |_| {
            if let Some(f) = meddle.take() {
                f();
            }
            ControlFlow::Continue(())
        })
        .map(|done| done.map(|(_, hash)| hash))
    }

    #[test]
    fn contents_are_hashed_whole() {
        let dir = TempDir::new();
        let data = vec![7u8; SIZE];
        let c = candidate(&dir.write("a", &data));
        let hash = contents_while(&c, &sample(&c).facts, || {})
            .unwrap()
            .unwrap();
        assert_eq!(hash, *blake3::hash(&data).as_bytes());
    }

    #[test]
    fn a_file_that_changes_while_it_is_read_is_left_out() {
        let dir = TempDir::new();
        let rewrite = |path: &Path| {
            let mut f = OpenOptions::new().write(true).open(path).unwrap();
            f.write_all(b"other").unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))
                .unwrap();
        };
        let resize = |path: &Path, len: u64| {
            let f = OpenOptions::new().write(true).open(path).unwrap();
            f.set_len(len).unwrap();
        };
        let delete = |path: &Path| fs::remove_file(path).unwrap();
        let link = |path: &Path| fs::hard_link(path, path.with_extension("link")).unwrap();
        type Change<'a> = &'a dyn Fn(&Path);
        let changes: [Change; 5] = [
            &rewrite,
            &|p| resize(p, 10),
            &|p| resize(p, 2 * SIZE as u64),
            &delete,
            &link,
        ];
        for (i, change) in changes.iter().enumerate() {
            let path = dir.write(&format!("f{i}"), &[7u8; SIZE]);
            let c = candidate(&path);
            let first = sample(&c).facts;
            assert_eq!(
                contents_while(&c, &first, || change(&path)),
                Err(SkipReason::ChangedWhileReading),
                "change {i}"
            );
        }
    }

    #[test]
    fn another_file_under_the_same_name_is_rejected_in_stage_3() {
        let dir = TempDir::new();
        let path = dir.write("a", &[7u8; SIZE]);
        let c = candidate(&path);
        let first = sample(&c).facts;
        // Same name, size, contents and last write time, but a different file.
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let other = dir.write("b", &[7u8; SIZE]);
        OpenOptions::new()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(time)
            .unwrap();
        fs::remove_file(&path).unwrap();
        fs::rename(&other, &path).unwrap();
        assert_eq!(
            contents_while(&c, &first, || {}),
            Err(SkipReason::ChangedWhileReading)
        );
    }

    #[test]
    fn a_read_can_be_stopped_between_blocks() {
        let dir = TempDir::new();
        let c = candidate(&dir.write("a", &[7u8; SIZE]));
        let first = sample(&c).facts;
        let mut blocks = 0;
        let out = hash_contents(&c, &first, &mut [0; 4096], &mut |_| {
            blocks += 1;
            ControlFlow::Break(())
        });
        assert_eq!((out, blocks), (Ok(None), 1));
    }

    /// An offline file that nobody else can open: an attempt to open it would answer `CouldNotOpen`.
    fn locked_offline_file(dir: &TempDir, name: &str) -> (PathBuf, File) {
        let path = dir.path(name);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .attributes(ATTR_OFFLINE)
            .open(&path)
            .unwrap();
        file.write_all(&[7u8; SIZE]).unwrap();
        (path, file)
    }

    #[test]
    fn a_cloud_item_is_looked_up_before_it_is_opened() {
        let dir = TempDir::new();
        let (path, _lock) = locked_offline_file(&dir, "online");
        let mut c = Candidate {
            node: 1,
            size: SIZE as u64,
            mtime: 0,
            cloud: true,
            path,
        };
        assert_eq!(ends(&c).err(), Some(SkipReason::CloudOnly));
        c.cloud = false;
        assert_eq!(ends(&c).err(), Some(SkipReason::CouldNotOpen));

        // A file that is on the disk goes on to be opened.
        let mut c = candidate(&dir.write("here", &[7u8; SIZE]));
        c.cloud = true;
        let first = sample(&c).facts;
        assert!(contents_while(&c, &first, || {}).unwrap().is_some());

        fs::remove_file(&c.path).unwrap();
        assert_eq!(ends(&c).err(), Some(SkipReason::ChangedSinceScan));
        assert_eq!(
            contents_while(&c, &first, || {}),
            Err(SkipReason::ChangedWhileReading)
        );
    }

    #[test]
    fn a_lookup_never_answers_for_another_file() {
        let dir = TempDir::new();
        let path = dir.write("name", b"x");
        let check = |path: &Path| {
            let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            check_entry(&inspect::verbatim(&wide), SkipReason::ChangedSinceScan)
        };
        assert_eq!(check(&path), Ok(()));
        for pattern in ["n*", "nam?", "nam>", "<", "n\"me"] {
            assert_eq!(
                check(&path.with_file_name(pattern)),
                Err(SkipReason::CouldNotOpen),
                "{pattern}"
            );
        }
        // Found under another spelling: it is not the entry the tree has.
        assert_eq!(
            check(&path.with_file_name("NAME")),
            Err(SkipReason::ChangedSinceScan)
        );
    }

    #[test]
    fn the_cloud_flag_of_the_tree_leads_to_the_lookup() {
        let dir = TempDir::new();
        let (_, _lock) = locked_offline_file(&dir, "online");
        dir.write("here", &[7u8; SIZE]);
        let mut builder = TreeBuilder::new();
        let mut root = Batch::detached(0);
        root.push_utf16(
            0,
            &dir.root().as_os_str().encode_wide().collect::<Vec<_>>(),
            EntryData {
                flags: flags::DIR,
                ..EntryData::default()
            },
        );
        builder.add_batch(root).unwrap();
        let mtime = inspect::unix_seconds(facts_of(&dir.path("here")).modified);
        let mut list = Batch::listing(0, 1);
        for name in ["here", "online"] {
            list.push(
                0,
                name.as_bytes(),
                EntryData {
                    flags: flags::CLOUD,
                    logical: SIZE as u64,
                    mtime,
                    ..EntryData::default()
                },
            );
        }
        builder.add_batch(list).unwrap();
        let tree = builder.finish(&FinishOptions::new(0));

        let report = run_hooked(&tree, &Hooks::default(), &AtomicBool::new(false)).0;
        assert_eq!(report.skipped.get(SkipReason::CloudOnly), 1);
        assert_eq!(report.skipped.total(), 1);
    }

    /// Three identical files of several blocks, and their tree.
    fn three_copies() -> (TempDir, Tree) {
        let dir = TempDir::new();
        for name in ["a", "b", "c"] {
            dir.write(name, &vec![7u8; BIG]);
        }
        let mut options = ScanOptions::new(dir.root());
        options.priority_paths = Some(vec![]);
        let tree = scan(options).unwrap().tree;
        (dir, tree)
    }

    /// Runs the engine on one thread, so that the files are read in path order.
    fn run_hooked(tree: &Tree, hooks: &Hooks, cancel: &AtomicBool) -> (Report, Progress) {
        let mut options = Options::new(vec![0]);
        options.min_size = 1;
        options.threads = 1;
        let progress = Progress::default();
        let report = run(View::new(tree, None), &options, &progress, cancel, hooks).unwrap();
        (report, progress)
    }

    fn names(group: &Group) -> Vec<String> {
        group
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    /// Does `change` to `b`, once, and checks that only `b` is left out.
    fn only_b_is_left_out(stage_3: bool, change: fn(&Path)) {
        let (_dir, tree) = three_copies();
        let done = AtomicBool::new(false);
        let hook: Hook = Some(Box::new(move |path: &Path| {
            if path.ends_with("b") && !done.swap(true, Ordering::Relaxed) {
                change(path);
            }
        }));
        let mut hooks = Hooks::default();
        if stage_3 {
            hooks.block_read = hook;
        } else {
            hooks.ends_read = hook;
        }
        let report = run_hooked(&tree, &hooks, &AtomicBool::new(false)).0;
        assert_eq!(report.groups.len(), 1);
        assert_eq!(names(&report.groups[0]), ["a", "c"]);
        assert_eq!(report.skipped.get(SkipReason::ChangedWhileReading), 1);
        assert_eq!(report.skipped.total(), 1);
    }

    fn add_link(path: &Path) {
        fs::hard_link(path, path.with_file_name("new-link")).unwrap();
    }

    fn delete(path: &Path) {
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_new_link_or_a_deletion_is_noticed_after_the_ends_are_read() {
        only_b_is_left_out(false, add_link);
        only_b_is_left_out(false, delete);
    }

    #[test]
    fn a_failure_in_stage_3_is_counted_and_the_rest_of_the_set_is_still_a_group() {
        only_b_is_left_out(true, add_link);
        only_b_is_left_out(true, delete);
    }

    #[test]
    fn cancelling_in_the_middle_of_a_read_gives_no_groups() {
        let (_dir, tree) = three_copies();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let hooks = Hooks {
            block_read: Some(Box::new(move |_: &Path| {
                flag.store(true, Ordering::Relaxed)
            })),
            ..Hooks::default()
        };
        let (report, progress) = run_hooked(&tree, &hooks, &cancel);
        assert!(report.cancelled && report.groups.is_empty());
        assert_eq!(progress.phase(), Phase::Contents);
        assert_eq!(progress.files_done.load(Ordering::Relaxed), 1);
        let read = progress.bytes_read.load(Ordering::Relaxed);
        assert!(
            read > 0 && read < BIG as u64,
            "stopped inside a file: {read}"
        );
    }
}
