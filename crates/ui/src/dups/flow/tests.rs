//! The flow over the synthetic tree: the simulated source and backend, and a fake backend that answers as a real one
//! could (elevated, no log, "confirm again", odd outcomes). The only disk writes are the log and history of the fake
//! backend, in the test's own temporary folder.

use super::*;
use crate::demo::{self, Variant};
use crate::demo_backend::DemoBackend;
use crate::dups::source::{DemoSource, Denial};
use crate::dups::view::summary_head_key;
use crate::testdir::TestDir;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tesela_cleaner::duplicates::{DupCopyReport, DupGroup};
use tesela_cleaner::log::history_load;
use tesela_cleaner::protect::ProtectionRoots;
use tesela_cleaner::{ApproveOptions, Browser, CategoryId, Plan, Report};

/// A backend that behaves like a real one where the flow can tell.
struct Fake {
    inner: DemoBackend,
    demo: bool,
    elevated: bool,
    data: Option<PathBuf>,
    /// Answers of the next executions; the simulation's once they run out.
    answers: Mutex<VecDeque<Result<DupReport, ExecError>>>,
    /// The requests approved.
    approvals: Mutex<Vec<Vec<DupGroup>>>,
    /// (dry run, had a log, basket entries) of each execution.
    executions: Mutex<Vec<(bool, bool, usize)>>,
}

impl Fake {
    fn new(data: Option<PathBuf>) -> Fake {
        Fake {
            inner: DemoBackend::new(Duration::ZERO),
            demo: false,
            elevated: false,
            data,
            answers: Mutex::new(VecDeque::new()),
            approvals: Mutex::new(Vec::new()),
            executions: Mutex::new(Vec::new()),
        }
    }

    fn answer(&self, a: Result<DupReport, ExecError>) {
        self.answers.lock().unwrap().push_back(a);
    }
}

impl Backend for Fake {
    fn category_roots(&self, id: CategoryId) -> Vec<PathBuf> {
        self.inner.category_roots(id)
    }
    fn downloads_dir(&self) -> Option<PathBuf> {
        self.inner.downloads_dir()
    }
    fn recycle_dir(&self, drive_root: &Path) -> Option<PathBuf> {
        self.inner.recycle_dir(drive_root)
    }
    fn protection(&self) -> Arc<Protection> {
        self.inner.protection()
    }
    fn approve(&self, b: &Basket, o: &ApproveOptions, c: &Arc<AtomicBool>) -> Plan {
        self.inner.approve(b, o, c)
    }
    fn execute(
        &self,
        plan: &Plan,
        opts: &ExecOptions,
        progress: &Arc<Progress>,
    ) -> Result<Report, ExecError> {
        self.inner.execute(plan, opts, progress)
    }
    fn approve_duplicates(
        &self,
        groups: &[DupGroup],
        basket: &Basket,
        cancel: &Arc<AtomicBool>,
    ) -> DupApproval {
        self.approvals.lock().unwrap().push(groups.to_vec());
        self.inner.approve_duplicates(groups, basket, cancel)
    }
    fn execute_duplicates(
        &self,
        approval: &DupApproval,
        basket: &Basket,
        opts: &ExecOptions,
        progress: &Arc<Progress>,
    ) -> Result<DupReport, ExecError> {
        self.executions
            .lock()
            .unwrap()
            .push((opts.dry_run, opts.log.is_some(), basket.len()));
        assert!(!opts.allow_unfit_permanent && !opts.allow_local_mail_permanent);
        match self.answers.lock().unwrap().pop_front() {
            Some(a) => a,
            None => self
                .inner
                .execute_duplicates(approval, basket, opts, progress),
        }
    }
    fn running_browsers(&self) -> Vec<Browser> {
        Vec::new()
    }
    fn data_dir(&self) -> Option<PathBuf> {
        self.data.clone()
    }
    fn is_demo(&self) -> bool {
        self.demo
    }
    fn is_elevated(&self) -> bool {
        self.elevated
    }
}

struct Rig {
    tree: Arc<Tree>,
    protection: Arc<Protection>,
    backend: Arc<dyn Backend>,
    fake: Arc<Fake>,
    basket: Basket,
    dups: Dups,
    ctx: egui::Context,
}

fn rig_with(fake: Fake) -> Rig {
    let fake = Arc::new(fake);
    let backend: Arc<dyn Backend> = fake.clone();
    Rig {
        tree: Arc::new(demo::tree(Variant::Complete)),
        protection: backend.protection(),
        backend,
        fake,
        basket: Basket::new(),
        dups: Dups::new(Arc::new(DemoSource {
            delay: Duration::ZERO,
            own: None,
        })),
        ctx: egui::Context::default(),
    }
}

/// A rig with results already found.
fn rig(fake: Fake) -> Rig {
    let mut r = rig_with(fake);
    let view = View::new(&r.tree, None);
    let root = r.tree.root();
    r.dups
        .search_now(view, &r.protection, &r.backend, &r.basket, root);
    assert_eq!(r.dups.page, Page::Results);
    assert!(!r.results().sets().is_empty());
    r
}

impl Rig {
    fn results(&self) -> &Results {
        &self.dups.outcome.as_ref().expect("results").results
    }

    fn copies(&self) -> usize {
        self.results().sets().iter().map(|s| s.copies.len()).sum()
    }

    /// Polls until `done`, as the screen does every frame.
    fn wait(&mut self, done: impl Fn(&Dups) -> bool) {
        for _ in 0..1000 {
            self.dups.poll(&self.ctx, &self.backend, &self.basket);
            if done(&self.dups) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the thread did not finish");
    }

    fn approve(&mut self) {
        self.dups
            .start_approval(&self.ctx, &self.backend, &self.basket, false);
        self.wait(|d| matches!(d.stage, Stage::Confirm(_)));
    }

    fn execute(&mut self, dry: bool) {
        self.dups.execute(
            &self.ctx,
            &self.backend,
            &self.basket,
            dry,
            VolumeCtx::default(),
            Some(10),
        );
    }

    fn summary(&self) -> &DupReport {
        match &self.dups.stage {
            Stage::Summary(r) => r,
            _ => panic!("no summary"),
        }
    }
}

#[test]
fn setup_offers_the_users_folders_that_are_in_the_tree_all_ticked() {
    let mut r = rig_with(Fake::new(None));
    let view = View::new(&r.tree, None);
    let root = r.tree.root();
    let folders = r.dups.folders(view, &r.protection);
    let kinds: Vec<UserFolder> = folders.iter().map(|&(f, _, _)| f).collect();
    // The demo tree has no Desktop.
    assert_eq!(
        kinds,
        [
            UserFolder::Downloads,
            UserFolder::Documents,
            UserFolder::Pictures,
            UserFolder::Videos,
            UserFolder::Music,
        ]
    );
    assert_eq!(r.dups.roots(view, &r.protection, root).len(), 5);
    // The folder open in the map is offered unticked when it is another one.
    let users = r.tree.child_by_name(root, b"Users").unwrap();
    assert_eq!(r.dups.extra(view, &r.protection, users), Some(users));
    assert_eq!(r.dups.roots(view, &r.protection, users).len(), 5);
    r.dups.extra_ticked = Some(users);
    assert_eq!(r.dups.roots(view, &r.protection, users).len(), 6);
    // Not if it is one of the listed ones, or cannot be searched.
    assert_eq!(r.dups.extra(view, &r.protection, folders[0].1), None);
    let windows = r.tree.child_by_name(root, b"Windows").unwrap();
    assert_eq!(r.dups.extra(view, &r.protection, windows), None);
}

#[test]
fn find_duplicates_here_ticks_only_that_folder() {
    let mut r = rig_with(Fake::new(None));
    let view = View::new(&r.tree, None);
    let root = r.tree.root();
    let folders = r.dups.folders(view, &r.protection);
    r.dups.search_in(view, &r.protection, folders[1].1);
    assert_eq!(r.dups.roots(view, &r.protection, root), [folders[1].1]);
    let users = r.tree.child_by_name(root, b"Users").unwrap();
    r.dups.search_in(view, &r.protection, users);
    assert_eq!(r.dups.roots(view, &r.protection, root), [users]);
}

#[test]
fn nothing_is_ticked_after_a_search_and_one_copy_always_stays() {
    let mut r = rig(Fake::new(None));
    assert_eq!(r.dups.selection(), (0, 0));
    r.dups.keep_all(Keep::Newest);
    let (n, bytes) = r.dups.selection();
    assert!(n > 0 && bytes > 0);
    for s in r.results().sets() {
        assert!(s.copies.iter().any(|c| !c.ticked), "a copy stays");
    }
    r.dups.clear_selection();
    assert_eq!(r.dups.selection(), (0, 0));
    // Nothing ticked: no approval.
    r.dups.start_approval(&r.ctx, &r.backend, &r.basket, false);
    assert!(matches!(r.dups.stage, Stage::Idle));
}

#[test]
fn the_search_runs_on_a_thread_and_can_be_cancelled_or_dropped() {
    let mut r = rig_with(Fake::new(None));
    let root = r.tree.root();
    r.dups
        .start_search(&r.ctx, &r.tree, &None, &r.protection, root);
    assert!(r.dups.is_searching());
    r.wait(|d| !d.is_searching());
    assert_eq!(r.dups.page, Page::Results);

    // Cancelled: back to setup, the thread's result is ignored.
    let slow = Arc::new(DemoSource {
        delay: Duration::from_millis(400),
        own: None,
    });
    r.dups.source = slow;
    r.dups.page = Page::Setup;
    r.dups
        .start_search(&r.ctx, &r.tree, &None, &r.protection, root);
    let cancel = r.dups.search.as_ref().unwrap().cancel.clone();
    r.dups.cancel_search();
    assert!(!r.dups.is_searching() && cancel.load(Ordering::SeqCst));
    assert_eq!(r.dups.page, Page::Setup);

    // Dropped with the exploration.
    r.dups
        .start_search(&r.ctx, &r.tree, &None, &r.protection, root);
    let cancel = r.dups.search.as_ref().unwrap().cancel.clone();
    drop(r.dups);
    assert!(cancel.load(Ordering::SeqCst));
}

#[test]
fn what_a_cleaning_removes_leaves_the_results_even_during_a_search() {
    let mut r = rig(Fake::new(None));
    let set = &r.results().sets()[0];
    let (id, path, n) = (set.id, set.copies[0].path.clone(), set.copies.len());
    let gone = Removed {
        path,
        is_dir: false,
        removed: true,
        bytes: 1,
        logical: 1,
        files: 1,
    };
    let root = r.tree.root();
    r.dups
        .start_search(&r.ctx, &r.tree, &None, &r.protection, root);
    // Only part of it went: nothing says which files, so it all stays listed.
    let partly = Removed {
        removed: false,
        ..gone.clone()
    };
    r.dups.prune_removed(std::slice::from_ref(&partly));
    let same = r.results().sets().iter().find(|s| s.id == id);
    assert_eq!(same.map(|s| s.copies.len()), Some(n));
    r.dups.prune_removed(std::slice::from_ref(&gone));
    let left = r.results().sets().iter().find(|s| s.id == id);
    assert_eq!(left.map_or(1, |s| s.copies.len()), n - 1);
    r.wait(|d| !d.is_searching());
    assert!(
        r.results()
            .sets()
            .iter()
            .flat_map(|s| &s.copies)
            .all(|c| c.path != gone.path),
        "applied to what arrives later"
    );
    // A folder takes everything under it.
    let folder = Removed {
        path: PathBuf::from(format!("{}Users", demo::root_name())),
        is_dir: true,
        ..gone
    };
    r.dups.prune_removed(&[folder]);
    assert!(r.results().sets().is_empty());
}

#[test]
fn the_live_basket_unticks_covers_and_reaches_approval_and_execution() {
    let mut r = rig(Fake::new(None));
    r.fake.answer(Ok(DupReport::default()));
    let protection = r.protection.clone();
    let path = r.results().sets()[0].copies[0].path.clone();
    r.basket.add_path(path.clone(), &protection);
    r.dups.sync_basket(&r.basket, r.backend.as_ref());
    let c = r
        .results()
        .sets()
        .iter()
        .flat_map(|s| &s.copies)
        .find(|c| c.path == path)
        .unwrap();
    assert!(c.in_basket && !c.ticked);
    r.dups.keep_all(Keep::Oldest);
    r.approve();
    let request = r.fake.approvals.lock().unwrap()[0].clone();
    assert!(
        request
            .iter()
            .flat_map(|g| g.keep.iter().chain(&g.send))
            .all(|c| c.path != path),
        "a copy in the basket is neither kept nor sent"
    );
    r.execute(true);
    r.wait(Dups::in_summary);
    assert_eq!(r.fake.executions.lock().unwrap()[0].2, 1);
}

#[test]
fn a_dry_run_changes_nothing_in_the_results() {
    let t = TestDir::new();
    let mut r = rig(Fake::new(Some(t.path().to_path_buf())));
    let copies = r.copies();
    r.dups.keep_all(Keep::Oldest);
    let chosen = r.dups.selection();
    r.approve();
    r.execute(true);
    assert!(r.dups.is_running() && r.dups.modal_open());
    r.wait(Dups::in_summary);
    assert!(r.summary().dry_run);
    assert_eq!(r.summary().recycled as usize, chosen.0);
    assert!(r.dups.take_events().is_empty());
    r.dups.close_summary();
    assert_eq!((r.copies(), r.dups.selection()), (copies, chosen));
    assert_eq!(r.fake.executions.lock().unwrap()[0], (true, true, 0));
    assert!(history_load(t.path()).is_empty());
}

#[test]
fn sending_prunes_the_results_reports_what_left_and_writes_the_history() {
    let t = TestDir::new();
    let mut r = rig(Fake::new(Some(t.path().to_path_buf())));
    let copies = r.copies();
    r.dups.keep_all(Keep::ShortestPath);
    let (n, bytes) = r.dups.selection();
    r.approve();
    r.execute(false);
    r.wait(Dups::in_summary);
    assert_eq!(r.summary().recycled as usize, n);
    assert_eq!(r.summary().recycled_bytes, bytes);
    let events = r.dups.take_events();
    assert_eq!(events.iter().map(Vec::len).sum::<usize>(), n);
    r.dups.close_summary();
    assert!(r.copies() <= copies - n);
    assert!(r.results().sets().iter().all(|s| s.copies.len() > 1));
    assert_eq!(r.dups.selection(), (0, 0));
    let history = history_load(t.path());
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].to_bin, bytes);
    assert_eq!(history[0].used, 10);
}

#[test]
fn odd_outcomes_leave_the_results_too() {
    let t = TestDir::new();
    let mut r = rig(Fake::new(Some(t.path().to_path_buf())));
    r.dups.keep_all(Keep::Oldest);
    let paths: Vec<PathBuf> = r
        .results()
        .sets()
        .iter()
        // One per group: what happens to one says nothing of the others.
        .filter_map(|s| s.copies.iter().find(|c| c.ticked))
        .map(|c| c.path.clone())
        .take(4)
        .collect();
    assert_eq!(paths.len(), 4);
    let statuses = [
        DupStatus::DeletedUnexpectedly,
        DupStatus::Unverified,
        DupStatus::NotSent(DupReason::Missing),
        DupStatus::NotSent(DupReason::InUse),
    ];
    let report = DupReport {
        copies: paths
            .iter()
            .zip(statuses)
            .map(|(p, status)| DupCopyReport {
                group: 0,
                path: p.clone(),
                status,
                kept: None,
                kept_problem: None,
                removed: Vec::new(),
            })
            .collect(),
        ..DupReport::default()
    };
    r.fake.answer(Ok(report));
    r.approve();
    r.execute(false);
    r.wait(Dups::in_summary);
    let left: Vec<&PathBuf> = r
        .results()
        .sets()
        .iter()
        .flat_map(|s| &s.copies)
        .map(|c| &c.path)
        .collect();
    assert!(paths[..3].iter().all(|p| !left.contains(&p)));
    assert!(left.contains(&&paths[3]), "in use: it is still there");
    assert_eq!(r.dups.selection(), (0, 0));
}

#[test]
fn confirm_again_elevated_and_no_log() {
    let t = TestDir::new();
    let mut r = rig(Fake::new(Some(t.path().to_path_buf())));
    r.dups.keep_all(Keep::Oldest);
    let chosen = r.dups.selection();

    // "Confirm again": approved anew and asked anew.
    r.fake.answer(Err(ExecError::NeedsReconfirm(vec![0])));
    r.approve();
    r.execute(false);
    r.wait(|d| matches!(&d.stage, Stage::Confirm(c) if c.reconfirm));
    assert_eq!(r.fake.approvals.lock().unwrap().len(), 2);
    assert_eq!(r.dups.notice.take().map(|n| n.0), Some("dup-reconfirm"));

    // The cleaner refuses: nothing changes and the choice is kept.
    for (error, key) in [
        (ExecError::LogRequired, "dup-no-log"),
        (ExecError::Elevated, "dup-elevated"),
    ] {
        r.dups.stage = Stage::Idle;
        r.fake.answer(Err(error));
        r.approve();
        r.execute(false);
        r.wait(|d| !d.is_running());
        assert!(matches!(r.dups.stage, Stage::Idle));
        assert_eq!(r.dups.notice.take().map(|n| n.0), Some(key));
        assert_eq!(r.dups.selection(), chosen);
    }

    // Nowhere to write the log: the cleaner is not even called.
    let mut r = rig(Fake::new(None));
    r.dups.keep_all(Keep::Oldest);
    r.approve();
    r.execute(false);
    r.wait(|d| !d.is_running());
    assert_eq!(r.dups.notice.take().map(|n| n.0), Some("dup-no-log"));
    assert!(r.fake.executions.lock().unwrap().is_empty());

    // Elevated: refused before the log; a dry run is still allowed.
    let mut fake = Fake::new(None);
    fake.elevated = true;
    let mut r = rig(fake);
    r.dups.keep_all(Keep::Oldest);
    r.approve();
    r.execute(false);
    assert!(matches!(r.dups.stage, Stage::Idle));
    assert_eq!(r.dups.notice.take().map(|n| n.0), Some("dup-elevated"));
    r.approve();
    r.execute(true);
    r.wait(Dups::in_summary);
    assert!(r.fake.executions.lock().unwrap()[0].0);
}

#[test]
fn leaving_cancels_an_approval_or_a_sending() {
    let mut r = rig(Fake::new(None));
    r.dups.keep_all(Keep::Oldest);
    r.dups.start_approval(&r.ctx, &r.backend, &r.basket, false);
    let Stage::Approving { cancel, .. } = &r.dups.stage else {
        panic!("approving");
    };
    let cancel = cancel.clone();
    drop(r.dups);
    assert!(cancel.load(Ordering::SeqCst));

    let t = TestDir::new();
    let mut r = rig(Fake::new(Some(t.path().to_path_buf())));
    r.dups.keep_all(Keep::Oldest);
    r.approve();
    r.execute(true);
    let Stage::Running(run) = &r.dups.stage else {
        panic!("running");
    };
    let progress = run.progress.clone();
    r.dups.block_close();
    assert!(matches!(&r.dups.stage, Stage::Running(x) if x.close_blocked));
    drop(r.dups);
    assert!(progress.is_cancelled());
}

/// A thread that sends nothing and is gone.
fn dead<T>() -> Receiver<T> {
    crossbeam_channel::bounded(1).1
}

fn dead_run(dry: bool) -> Stage {
    Stage::Running(Box::new(Running {
        progress: Progress::new(),
        rx: dead(),
        dry,
        cancelled: false,
        close_blocked: false,
    }))
}

#[test]
fn a_dead_thread_is_never_silent() {
    let mut r = rig(Fake::new(None));
    r.dups.stage = Stage::Approving {
        rx: dead(),
        cancel: Arc::new(AtomicBool::new(false)),
        reconfirm: false,
    };
    r.dups.poll(&r.ctx, &r.backend, &r.basket);
    assert!(matches!(r.dups.stage, Stage::Idle));
    assert_eq!(
        r.dups.notice.take().map(|n| n.0),
        Some("dup-approve-failed")
    );

    // A simulation touches nothing: the results stay.
    r.dups.stage = dead_run(true);
    r.dups.poll(&r.ctx, &r.backend, &r.basket);
    assert!(matches!(r.dups.stage, Stage::Idle));
    assert_eq!(r.dups.notice.take().map(|n| n.0), Some("dup-dry-failed"));
    assert!(r.dups.outcome.is_some() && !r.dups.send_failed);

    // A real sending may have moved some: the results go, and it is said until a new search.
    r.dups.stage = dead_run(false);
    r.dups.poll(&r.ctx, &r.backend, &r.basket);
    assert!(matches!(r.dups.stage, Stage::Idle));
    assert!(r.dups.outcome.is_none() && r.dups.send_failed);
    assert_eq!(r.dups.page, Page::Setup);
    let root = r.tree.root();
    r.dups
        .start_search(&r.ctx, &r.tree, &None, &r.protection, root);
    assert!(!r.dups.send_failed);
}

#[test]
fn teselas_own_folder_is_offered_disabled_with_its_reason() {
    let mut r = rig_with(Fake::new(None));
    let view = View::new(&r.tree, None);
    let root = r.tree.root();
    let downloads = r.dups.folders(view, &r.protection)[0].1;
    let own = r.tree.path(downloads);
    r.protection = Arc::new(Protection::new(&ProtectionRoots {
        denied: vec![own.clone()],
        ..ProtectionRoots::default()
    }));
    r.dups = Dups::new(Arc::new(DemoSource {
        delay: Duration::ZERO,
        own: Some(own),
    }));
    let folders = r.dups.folders(view, &r.protection);
    assert_eq!(folders.len(), 5, "it does not vanish");
    assert_eq!(folders[0].2, Some(Denial::OwnFolder));
    assert_eq!(
        r.dups.denial(&r.tree, &r.protection, downloads),
        Some(Denial::OwnFolder)
    );
    assert!(!r.dups.searchable(view, &r.protection, downloads));
    let roots = r.dups.roots(view, &r.protection, root);
    assert!(roots.len() == 4 && !roots.contains(&downloads));
}

#[test]
fn the_summary_only_says_sent_when_something_was() {
    let report = |dry_run, recycled, unverified| DupReport {
        dry_run,
        recycled,
        unverified,
        ..DupReport::default()
    };
    for (r, key) in [
        (report(false, 2, 0), "dup-sum-head"),
        (report(false, 0, 0), "dup-sum-none"),
        (report(false, 0, 1), "dup-sum-unconfirmed"),
        (report(true, 2, 0), "dup-sum-dry"),
        (report(true, 0, 0), "dup-sum-dry-none"),
    ] {
        assert_eq!(summary_head_key(&r), key);
    }
}
