//! A few scoped threads that share a list of jobs.

use crate::{FindError, MAX_THREADS};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Threads started for `jobs` jobs when `asked` were asked for.
fn workers(asked: usize, jobs: usize) -> usize {
    asked.clamp(1, MAX_THREADS).min(jobs)
}

/// Runs `work` on every job with up to `threads` threads. Each thread has its own buffer of `buffer` bytes. The results
/// come back in job order, so they do not depend on how the threads shared the work.
///
/// Returns `Ok(None)` if `cancel` was set: the results are then incomplete and are discarded. If `work` panics, the
/// other threads stop taking jobs and [`FindError::WorkerPanicked`] is returned.
pub(crate) fn run<J: Sync, R: Send>(
    jobs: &[J],
    threads: usize,
    buffer: usize,
    cancel: &AtomicBool,
    work: impl Fn(&J, &mut [u8]) -> R + Sync,
) -> Result<Option<Vec<R>>, FindError> {
    /// Tells the other threads to stop if this one is unwinding.
    struct StopOnPanic<'a>(&'a AtomicBool);
    impl Drop for StopOnPanic<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                self.0.store(true, Ordering::Relaxed);
            }
        }
    }

    let next = AtomicUsize::new(0);
    let broken = AtomicBool::new(false);
    let worker = || {
        let _stop = StopOnPanic(&broken);
        let mut buf = vec![0u8; buffer];
        let mut done = Vec::new();
        while !cancel.load(Ordering::Relaxed) && !broken.load(Ordering::Relaxed) {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(job) = jobs.get(i) else { break };
            done.push((i, work(job, &mut buf)));
        }
        done
    };

    let mut results = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..workers(threads, jobs.len()) {
            match std::thread::Builder::new()
                .name("tesela-dupes".into())
                .spawn_scoped(scope, worker)
            {
                Ok(h) => handles.push(h),
                // Fewer threads than asked for still do all the work.
                Err(e) if handles.is_empty() => return Err(FindError::Spawn(e)),
                Err(_) => break,
            }
        }
        // Join every thread before reporting: a scope would panic on one that was left unjoined.
        let joined: Vec<_> = handles.into_iter().map(|h| h.join()).collect();
        let mut all = Vec::with_capacity(jobs.len());
        for outcome in joined {
            all.extend(outcome.map_err(|_| FindError::WorkerPanicked)?);
        }
        Ok(all)
    })?;

    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    results.sort_unstable_by_key(|&(i, _)| i);
    Ok(Some(results.into_iter().map(|(_, r)| r).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_of_threads_is_bounded() {
        assert_eq!(workers(0, 10), 1);
        assert_eq!(workers(4, 10), 4);
        assert_eq!(workers(4, 2), 2);
        assert_eq!(workers(usize::MAX, 1_000_000), 64);
        assert_eq!(workers(4, 0), 0);
    }

    #[test]
    fn results_come_back_in_job_order() {
        let jobs: Vec<u32> = (0..200).collect();
        let cancel = AtomicBool::new(false);
        for threads in [0, 1, 4, 500] {
            let out = run(&jobs, threads, 16, &cancel, |&j, buf| {
                j * 2 + buf.len() as u32
            })
            .unwrap()
            .unwrap();
            assert_eq!(out, jobs.iter().map(|j| j * 2 + 16).collect::<Vec<_>>());
        }
        let none: [u32; 0] = [];
        let empty = run(&none, 4, 16, &cancel, |&j, _| j).unwrap();
        assert_eq!(empty, Some(Vec::new()));
    }

    #[test]
    fn a_panic_is_reported_and_does_not_hang() {
        let jobs: Vec<u32> = (0..64).collect();
        let cancel = AtomicBool::new(false);
        let out = run(&jobs, 4, 1, &cancel, |&j, _| {
            assert!(j != 5, "deliberate panic of the test");
            j
        });
        assert!(matches!(out, Err(FindError::WorkerPanicked)));
    }

    #[test]
    fn cancellation_returns_nothing() {
        let jobs: Vec<u32> = (0..1000).collect();
        let cancel = AtomicBool::new(false);
        let ran = AtomicUsize::new(0);
        let out = run(&jobs, 4, 1, &cancel, |&j, _| {
            ran.fetch_add(1, Ordering::Relaxed);
            cancel.store(true, Ordering::Relaxed);
            j
        })
        .unwrap();
        assert!(out.is_none());
        assert!(ran.load(Ordering::Relaxed) <= 4);
    }
}
