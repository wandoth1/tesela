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
use tesela_model::{NodeId, View};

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
    path: PathBuf,
}

/// A candidate that was read, with what its handle said.
#[derive(Debug)]
struct Sample {
    facts: Facts,
    identity: FileIdentity,
    hash: [u8; 32],
}

/// Opens a candidate and checks that it may be read. `gone` is the reason if it is no longer there.
fn open(
    path: &Path,
    sequential: bool,
    gone: SkipReason,
) -> Result<(File, Facts, FileIdentity), SkipReason> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let file = sys::open_for_reading(&inspect::verbatim(&wide), sequential).map_err(|e| match e
        .raw_os_error()
    {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => gone,
        _ => SkipReason::CouldNotOpen,
    })?;
    let facts = sys::facts(&file).map_err(|_| SkipReason::CouldNotOpen)?;
    let identity = inspect::readable(&facts)?;
    Ok((file, facts, identity))
}

/// Fails if the file did not keep its size and last write time while it was read.
fn check_unchanged(file: &File, before: &Facts) -> Result<(), SkipReason> {
    let after = sys::facts(file).map_err(|_| SkipReason::CouldNotRead)?;
    if inspect::unchanged(before, &after) {
        Ok(())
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
fn hash_ends(c: &Candidate, buf: &mut [u8]) -> Result<Sample, SkipReason> {
    let (mut file, facts, identity) = open(&c.path, false, SkipReason::ChangedSinceScan)?;
    if !inspect::matches_scan(&facts, c.size, c.mtime) {
        return Err(SkipReason::ChangedSinceScan);
    }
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
    check_unchanged(&file, &facts)?;
    Ok(Sample {
        facts,
        identity,
        hash: *blake3::hash(buf).as_bytes(),
    })
}

/// Stage 3: the whole file, which must still be the one stage 2 read. `on_block` receives the length of each block and
/// can stop the read, which returns `Ok(None)`.
fn hash_contents(
    path: &Path,
    first: &Facts,
    buf: &mut [u8],
    on_block: &mut dyn FnMut(usize) -> ControlFlow<()>,
) -> Result<Option<[u8; 32]>, SkipReason> {
    let (mut file, facts, _) = open(path, true, SkipReason::ChangedWhileReading)?;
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
    check_unchanged(&file, &facts)?;
    Ok(Some(*hasher.finalize().as_bytes()))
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

fn group(set: Vec<(Candidate, Sample)>) -> Group {
    Group {
        size: set[0].0.size,
        hash: set[0].1.hash,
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
) -> Result<Report, FindError> {
    let selection = select(view, options, cancel);
    let mut skipped = Skipped::default();
    skipped.add(SkipReason::Link, selection.links);
    let mut report = Report {
        project_folders: selection.project_folders,
        roots_that_are_projects: selection.roots_that_are_projects,
        roots_denied: selection.roots_denied,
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
    skipped: &mut Skipped,
) -> Result<Option<Vec<Group>>, FindError> {
    let tree = view.tree();
    let mut candidates: Vec<Candidate> = files
        .iter()
        .map(|&(size, node)| Candidate {
            node,
            size,
            mtime: tree.mtime(node),
            path: tree.path(node),
        })
        .collect();
    // Path order decides which name stands for a file with several, and how the files of a group are listed.
    candidates.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));

    // Stage 2.
    progress.enter(
        Phase::Ends,
        candidates.len() as u64,
        candidates.iter().map(|c| ends_bytes(c.size)).sum(),
    );
    let ends = pool::run(
        &candidates,
        options.threads,
        BUFFER_BYTES,
        cancel,
        |c, buf| {
            let outcome = hash_ends(c, buf);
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
            groups.push(group(set));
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
            let outcome = hash_contents(&c.path, &sample.facts, buf, &mut |n| {
                let step = (n as u64).min(c.size - counted);
                counted += step;
                progress.bytes_read.fetch_add(step, Ordering::Relaxed);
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
            Ok(Some(hash)) => read.push((candidate, Sample { hash, ..sample })),
            // Stopped by cancellation.
            Ok(None) => return Ok(None),
            Err(reason) => skipped.add(reason, 1),
        }
    }
    groups.extend(matching(read).into_iter().map(group));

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
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    const SIZE: usize = 100_000;

    /// A candidate built from the file as it is now.
    fn candidate(path: &Path) -> Candidate {
        let (_, facts, _) = open(path, false, SkipReason::CouldNotOpen).unwrap();
        Candidate {
            node: 1,
            size: facts.size,
            mtime: inspect::unix_seconds(facts.modified),
            path: path.to_path_buf(),
        }
    }

    fn sample(c: &Candidate) -> Sample {
        hash_ends(c, &mut vec![0; BUFFER_BYTES]).unwrap()
    }

    /// Hashes the contents, running `meddle` after the first block.
    fn contents_while(
        c: &Candidate,
        first: &Facts,
        meddle: impl FnOnce(),
    ) -> Result<Option<[u8; 32]>, SkipReason> {
        let mut meddle = Some(meddle);
        hash_contents(&c.path, first, &mut [0; 4096], &mut |_| {
            if let Some(f) = meddle.take() {
                f();
            }
            ControlFlow::Continue(())
        })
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
        type Change<'a> = &'a dyn Fn(&Path);
        let changes: [Change; 3] = [&rewrite, &|p| resize(p, 10), &|p| {
            resize(p, 2 * SIZE as u64)
        }];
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
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        let other = dir.write("b", &[7u8; SIZE]);
        OpenOptions::new()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(time)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&other, &path).unwrap();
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
        let out = hash_contents(&c.path, &first, &mut [0; 4096], &mut |_| {
            blocks += 1;
            ControlFlow::Break(())
        });
        assert_eq!((out, blocks), (Ok(None), 1));
    }
}
