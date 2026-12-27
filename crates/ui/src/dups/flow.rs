//! The state of the duplicates screen: setup, search (on its own thread), results, and sending the ticked copies to the
//! Recycle Bin (approval, confirmation, execution and summary, as cleaning does).
//!
//! Reading and deleting happen on worker threads; the interface only reads atomics and channels.

use crate::clean::{VolumeCtx, abort_without_log, blocked_by_elevation, unix_now};
use crate::dups::select::{Keep, Results};
use crate::dups::source::{
    Denial, DupSource, Found, Ground, Request, SearchProgress, UserFolder, denial,
};
use crate::dups::view::{LeftLine, ListState};
use crate::treepath::Locator;
use crossbeam_channel::{Receiver, TryRecvError};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tesela_cleaner::duplicates::{DupPreview, DupReason, DupReport, DupStatus};
use tesela_cleaner::log::{HistoryEntry, history_append};
use tesela_cleaner::paths::PathKey;
use tesela_cleaner::{
    Backend, Basket, DupApproval, ExecError, ExecOptions, LogWriter, Progress, Protection, Removed,
    Source,
};
use tesela_dupes::{FindError, RootRejection, SkipReason};
use tesela_model::{NodeId, Overlay, Tree, View};

/// Minimum file sizes offered, with their catalog identifiers.
pub(crate) const MIN_SIZES: [(u64, &str); 3] = [
    (1 << 20, "dup-min-1"),
    (10 << 20, "dup-min-10"),
    (100 << 20, "dup-min-100"),
];

/// Setup form or results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Setup,
    Results,
}

/// What a search left out.
#[derive(Clone, Debug, Default)]
pub(crate) struct LeftOut {
    pub skipped: [u64; SkipReason::COUNT],
    pub project_folders: Vec<NodeId>,
    pub rejected_roots: Vec<(NodeId, RootRejection)>,
    pub partial_roots: Vec<NodeId>,
    pub unlisted_folders: u64,
}

impl LeftOut {
    pub fn skipped_total(&self) -> u64 {
        self.skipped.iter().sum()
    }

    pub fn is_empty(&self) -> bool {
        self.skipped_total() == 0
            && self.project_folders.is_empty()
            && self.rejected_roots.is_empty()
            && self.partial_roots.is_empty()
            && self.unlisted_folders == 0
    }
}

/// A finished search.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    pub results: Results,
    pub left_out: LeftOut,
}

struct Search {
    rx: Receiver<Result<Option<Found>, FindError>>,
    progress: Arc<SearchProgress>,
    cancel: Arc<AtomicBool>,
    /// What disappeared while searching: applied to the results when they arrive.
    removed: Vec<Removed>,
}

pub(crate) struct Confirm {
    pub approval: Arc<DupApproval>,
    /// "See the full list."
    pub show_all: bool,
    /// It is confirmed again because something changed.
    pub reconfirm: bool,
    /// The initial focus has been given.
    pub focused: bool,
    pub sums: Sums,
}

/// What the confirmation shows about the whole preview, worked out once: it is drawn on every frame.
pub(crate) struct Sums {
    /// The items of the preview, largest first.
    pub order: Vec<usize>,
    pub bytes: u64,
    pub cloud: u64,
    pub unfit_bytes: u64,
}

impl Sums {
    fn of(p: &DupPreview) -> Sums {
        let mut order: Vec<usize> = (0..p.items.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&p.items[a], &p.items[b]);
            b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path))
        });
        Sums {
            order,
            bytes: p.bytes(),
            cloud: p.items.iter().filter(|i| i.cloud_synced).count() as u64,
            unfit_bytes: p.unfit.iter().map(|u| u.bytes).sum(),
        }
    }
}

/// A control a window was opened from: the focus goes back to it when the window closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opener {
    /// "Send to the Recycle Bin".
    Send,
    /// The line about what was left out.
    LeftOut,
}

pub(crate) struct Running {
    pub progress: Arc<Progress>,
    rx: Receiver<Result<DupReport, ExecError>>,
    pub dry: bool,
    pub cancelled: bool,
    /// The user tried to close the window while it was running.
    pub close_blocked: bool,
}

pub(crate) enum Stage {
    Idle,
    Approving {
        rx: Receiver<DupApproval>,
        cancel: Arc<AtomicBool>,
        reconfirm: bool,
    },
    Confirm(Box<Confirm>),
    Running(Box<Running>),
    Summary(Box<DupReport>),
}

/// The sending itself (on a worker thread): the log first, then the cleaner, then the history, as cleaning does.
fn send(
    backend: &Arc<dyn Backend>,
    approval: &DupApproval,
    basket: &Basket,
    dry: bool,
    vol: VolumeCtx,
    used_before: Option<u64>,
    progress: &Arc<Progress>,
) -> Result<DupReport, ExecError> {
    let log = if backend.is_demo() {
        None
    } else {
        backend
            .data_dir()
            .and_then(|d| LogWriter::create(&d, dry).ok())
            .map(Arc::new)
    };
    if abort_without_log(log.is_some(), dry, backend.is_demo()) {
        return Err(ExecError::LogRequired);
    }
    let opts = ExecOptions {
        dry_run: dry,
        log,
        ..ExecOptions::default()
    };
    let report = backend.execute_duplicates(approval, basket, &opts, progress)?;
    if !dry && let Some(dir) = backend.data_dir() {
        let entry = HistoryEntry {
            unix: unix_now(),
            drive: vol.drive.map_or(0, |c| c as u8),
            used: used_before.unwrap_or(0),
            freed_now: report.freed_now.unwrap_or(0).max(0) as u64,
            to_bin: report.recycled_bytes,
        };
        let _ = history_append(&dir, &entry);
    }
    Ok(report)
}

/// The message for a sending that was refused before touching anything.
fn refusal_key(e: &ExecError) -> &'static str {
    match e {
        ExecError::LogRequired => "dup-no-log",
        ExecError::Elevated => "dup-elevated",
        ExecError::NeedsReconfirm(_) => "dup-reconfirm",
    }
}

/// The duplicates of one exploration.
pub(crate) struct Dups {
    pub source: Arc<dyn DupSource>,
    /// What the results list remembers between frames.
    pub list: ListState,
    /// The user's folders inside the tree, with why they cannot be searched (located on first use).
    known: Option<Vec<(UserFolder, NodeId, Option<Denial>)>>,
    /// Where the scan really is (asked on first use).
    ground: OnceCell<Ground>,
    /// User folders the user unticked (they start ticked).
    pub unticked: HashSet<NodeId>,
    /// The extra folder, when the user ticked it.
    pub extra_ticked: Option<NodeId>,
    /// The folder "Find duplicates here" was chosen on.
    pub forced: Option<NodeId>,
    pub min_size: u64,
    pub page: Page,
    search: Option<Search>,
    pub outcome: Option<Outcome>,
    pub stage: Stage,
    /// What a deletion removed, for the owner of the tree.
    events: Vec<Vec<Removed>>,
    /// A message to show briefly: catalog identifier and seconds.
    pub notice: Option<(&'static str, f64)>,
    /// Revision of the basket the results were last checked against.
    basket_seen: Option<u64>,
    /// The "left out" detail is open.
    pub left_out_open: bool,
    /// Its lines, built when it opens.
    pub left_out_lines: Vec<LeftLine>,
    /// The sending stopped by an error: said until a new search.
    pub send_failed: bool,
    /// The control to give the focus back to, and for how many more frames to try (counted down by `poll`, so that a
    /// control that cannot take it now does not take it later).
    pub return_focus: Option<(Opener, u8)>,
}

impl Drop for Dups {
    /// Leaving the exploration cancels the search, the approval or the execution (what already started ends well).
    fn drop(&mut self) {
        if let Some(s) = &self.search {
            s.cancel.store(true, Ordering::SeqCst);
        }
        match &self.stage {
            Stage::Approving { cancel, .. } => cancel.store(true, Ordering::SeqCst),
            Stage::Running(r) => r.progress.cancel(),
            _ => {}
        }
    }
}

/// Which keys of the results the basket covers (its paths, its contents and its categories).
fn coverage(basket: &Basket, backend: &dyn Backend) -> impl Fn(&PathKey) -> bool {
    let roots: Vec<PathKey> = basket
        .sources()
        .filter_map(|s| match s {
            Source::Category(id) => Some(backend.category_roots(*id)),
            _ => None,
        })
        .flatten()
        .map(|p| PathKey::new(&p))
        .collect();
    let basket = basket.clone();
    move |key| basket.covers(key) || roots.iter().any(|r| key.is_same_or_under(r))
}

/// The copies that are no longer what the results say after an execution.
fn outdated(report: &DupReport) -> HashSet<PathKey> {
    report
        .copies
        .iter()
        .filter(|c| {
            matches!(
                c.status,
                DupStatus::Recycled
                    | DupStatus::DeletedUnexpectedly
                    | DupStatus::RecycledOther
                    | DupStatus::Unverified
                    | DupStatus::NotSent(
                        DupReason::Missing | DupReason::Changed | DupReason::DifferentContents
                    )
            )
        })
        .map(|c| PathKey::new(&c.path))
        .collect()
}

impl Dups {
    pub fn new(source: Arc<dyn DupSource>) -> Dups {
        Dups {
            source,
            list: ListState::default(),
            known: None,
            ground: OnceCell::new(),
            unticked: HashSet::new(),
            extra_ticked: None,
            forced: None,
            min_size: MIN_SIZES[0].0,
            page: Page::Setup,
            search: None,
            outcome: None,
            stage: Stage::Idle,
            events: Vec::new(),
            notice: None,
            basket_seen: None,
            left_out_open: false,
            left_out_lines: Vec::new(),
            send_failed: false,
            return_focus: None,
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Setup
    // -----------------------------------------------------------------------------------------------------------------

    /// Why a search does not look in `id`, if it does not.
    pub fn denial(&self, tree: &Tree, protection: &Protection, id: NodeId) -> Option<Denial> {
        let ground = self
            .ground
            .get_or_init(|| self.source.ground(&tree.path(tree.root())));
        denial(tree, id, protection, ground)
    }

    /// Can a search look in `id`: a folder that exists and is not off limits.
    pub fn searchable(&self, view: View<'_>, protection: &Protection, id: NodeId) -> bool {
        let tree = view.tree();
        tree.node(id).is_dir()
            && view.is_visible(id)
            && crate::describe::special(tree, id).is_none()
            && self.denial(tree, protection, id).is_none()
    }

    /// The user's folders inside the tree, each with why it cannot be searched, if it cannot.
    pub fn folders(
        &mut self,
        view: View<'_>,
        protection: &Protection,
    ) -> Vec<(UserFolder, NodeId, Option<Denial>)> {
        if self.known.is_none() {
            let tree = view.tree();
            let mut locator = Locator::new(tree);
            let mut seen = HashSet::new();
            let found = self
                .source
                .user_folders()
                .into_iter()
                .filter_map(|(f, path)| Some((f, locator.locate(&path)?)))
                .filter(|&(_, id)| tree.node(id).is_dir() && seen.insert(id))
                .map(|(f, id)| (f, id, self.denial(tree, protection, id)))
                .collect();
            self.known = Some(found);
        }
        self.known
            .iter()
            .flatten()
            .filter(|(_, id, _)| view.is_visible(*id))
            .copied()
            .collect()
    }

    /// The folder offered besides the user's ones: the one chosen with "Find duplicates here", or the one open in the
    /// map.
    pub fn extra(
        &mut self,
        view: View<'_>,
        protection: &Protection,
        current: NodeId,
    ) -> Option<NodeId> {
        let folders = self.folders(view, protection);
        let id = self.forced.unwrap_or(current);
        (!folders.iter().any(|&(_, k, _)| k == id) && self.searchable(view, protection, id))
            .then_some(id)
    }

    /// The folders a search would look in now.
    pub fn roots(
        &mut self,
        view: View<'_>,
        protection: &Protection,
        current: NodeId,
    ) -> Vec<NodeId> {
        let extra = self.extra(view, protection, current);
        let mut roots: Vec<NodeId> = self
            .folders(view, protection)
            .into_iter()
            .filter(|(_, _, why)| why.is_none())
            .map(|(_, id, _)| id)
            .filter(|id| !self.unticked.contains(id))
            .collect();
        roots.extend(extra.filter(|&id| self.extra_ticked == Some(id)));
        roots
    }

    /// "Find duplicates here": the setup with only `node` ticked.
    pub fn search_in(&mut self, view: View<'_>, protection: &Protection, node: NodeId) {
        let folders = self.folders(view, protection);
        self.unticked = folders
            .iter()
            .map(|&(_, id, _)| id)
            .filter(|&id| id != node)
            .collect();
        let known = folders.iter().any(|&(_, id, _)| id == node);
        self.forced = (!known).then_some(node);
        self.extra_ticked = (!known).then_some(node);
        self.page = Page::Setup;
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Search
    // -----------------------------------------------------------------------------------------------------------------

    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    /// Progress of the search under way.
    pub fn search_progress(&self) -> Option<&SearchProgress> {
        self.search.as_ref().map(|s| &*s.progress)
    }

    fn request(
        &mut self,
        tree: &Tree,
        overlay: Option<&Overlay>,
        protection: &Protection,
        current: NodeId,
    ) -> Option<Request> {
        let roots = self.roots(View::new(tree, overlay), protection, current);
        (!roots.is_empty() && self.search.is_none()).then_some(Request {
            roots,
            min_size: self.min_size,
        })
    }

    /// Starts searching on a thread of its own.
    pub fn start_search(
        &mut self,
        ctx: &egui::Context,
        tree: &Arc<Tree>,
        overlay: &Option<Arc<Overlay>>,
        protection: &Arc<Protection>,
        current: NodeId,
    ) {
        let Some(request) = self.request(tree, overlay.as_deref(), protection, current) else {
            return;
        };
        self.send_failed = false;
        let (tx, rx) = crossbeam_channel::bounded(1);
        let progress = Arc::new(SearchProgress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (source, tree, overlay, protection) = (
            self.source.clone(),
            tree.clone(),
            overlay.clone(),
            protection.clone(),
        );
        let (p, c, ctx2) = (progress.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let view = View::new(&tree, overlay.as_deref());
            let _ = tx.send(source.find(view, &protection, &request, &p, &c));
            ctx2.request_repaint();
        });
        self.search = Some(Search {
            rx,
            progress,
            cancel,
            removed: Vec::new(),
        });
        ctx.request_repaint();
    }

    /// For captures and tests with the SIMULATED source: searches right here.
    pub fn search_now(
        &mut self,
        view: View<'_>,
        protection: &Protection,
        backend: &Arc<dyn Backend>,
        basket: &Basket,
        current: NodeId,
    ) {
        let roots = self.roots(view, protection, current);
        let request = Request {
            roots,
            min_size: self.min_size,
        };
        let progress = SearchProgress::default();
        let result = self.source.find(
            view,
            protection,
            &request,
            &progress,
            &AtomicBool::new(false),
        );
        self.finish_search(result, Vec::new(), backend, basket);
    }

    pub fn cancel_search(&mut self) {
        if let Some(s) = self.search.take() {
            s.cancel.store(true, Ordering::SeqCst);
        }
    }

    fn finish_search(
        &mut self,
        result: Result<Option<Found>, FindError>,
        removed: Vec<Removed>,
        backend: &Arc<dyn Backend>,
        basket: &Basket,
    ) {
        let found = match result {
            Ok(Some(found)) => found,
            Ok(None) => return,
            Err(_) => {
                self.notice = Some(("dup-search-failed", 8.0));
                return;
            }
        };
        self.outcome = Some(Outcome {
            results: Results::new(&found.groups),
            left_out: LeftOut {
                skipped: found.skipped,
                project_folders: found.project_folders,
                rejected_roots: found.rejected_roots,
                partial_roots: found.partial_roots,
                unlisted_folders: found.unlisted_folders,
            },
        });
        self.page = Page::Results;
        self.forced = None;
        self.prune_removed(&removed);
        self.basket_seen = None;
        self.sync_basket(basket, backend.as_ref());
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Results
    // -----------------------------------------------------------------------------------------------------------------

    /// Marks what the basket covers, when the basket changed.
    pub fn sync_basket(&mut self, basket: &Basket, backend: &dyn Backend) {
        if self.basket_seen == Some(basket.rev()) {
            return;
        }
        if let Some(o) = &mut self.outcome {
            let covered = coverage(basket, backend);
            o.results.apply_basket(|c| covered(c.key()));
            self.basket_seen = Some(basket.rev());
        }
    }

    /// Drops from the results what a cleaning (or this screen) removed. An entry that only lost part of its contents
    /// says nothing about which files are gone: what is under it stays listed, and approval checks it anyway.
    pub fn prune_removed(&mut self, removed: &[Removed]) {
        if removed.is_empty() {
            return;
        }
        if let Some(s) = &mut self.search {
            s.removed.extend_from_slice(removed);
        }
        let gone: Vec<PathKey> = removed
            .iter()
            .filter(|r| r.removed)
            .map(|r| PathKey::new(&r.path))
            .collect();
        if gone.is_empty() {
            return;
        }
        if let Some(o) = &mut self.outcome {
            o.results
                .remove(|c| gone.iter().any(|g| c.key().is_same_or_under(g)));
        }
    }

    /// Ticked copies and their bytes on disk.
    pub fn selection(&self) -> (usize, u64) {
        self.outcome
            .as_ref()
            .map_or((0, 0), |o| o.results.selection())
    }

    pub fn keep_all(&mut self, how: Keep) {
        if let Some(o) = &mut self.outcome {
            o.results.keep_all(how);
        }
    }

    pub fn clear_selection(&mut self) {
        if let Some(o) = &mut self.outcome {
            o.results.clear();
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Sending to the Recycle Bin
    // -----------------------------------------------------------------------------------------------------------------

    /// Is there a modal window open? The screen's keys do not work.
    pub fn modal_open(&self) -> bool {
        self.left_out_open
            || matches!(
                self.stage,
                Stage::Approving { .. } | Stage::Confirm(_) | Stage::Running(_)
            )
    }

    /// Is the summary showing (it takes the whole window)?
    pub fn in_summary(&self) -> bool {
        matches!(self.stage, Stage::Summary(_))
    }

    /// Is it sending copies? Closing the window then would leave it halfway.
    pub fn is_running(&self) -> bool {
        matches!(self.stage, Stage::Running(_))
    }

    /// Note that closing the window was attempted during execution (the progress window explains it).
    pub fn block_close(&mut self) {
        if let Stage::Running(r) = &mut self.stage {
            r.close_blocked = true;
        }
    }

    /// A window opened from `to` has closed.
    pub fn focus_back(&mut self, to: Opener) {
        // A few frames: in the first one egui may still count the closed window as open.
        self.return_focus = Some((to, 4));
    }

    pub fn close_summary(&mut self) {
        if self.in_summary() {
            self.stage = Stage::Idle;
        }
    }

    pub fn take_events(&mut self) -> Vec<Vec<Removed>> {
        std::mem::take(&mut self.events)
    }

    /// Approves what is ticked against the live basket, on a thread; then the confirmation opens.
    pub fn start_approval(
        &mut self,
        ctx: &egui::Context,
        backend: &Arc<dyn Backend>,
        basket: &Basket,
        reconfirm: bool,
    ) {
        if !matches!(self.stage, Stage::Idle) {
            return;
        }
        let request = self
            .outcome
            .as_ref()
            .map(|o| o.results.request())
            .unwrap_or_default();
        if request.is_empty() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let (b, basket, c, ctx2) = (backend.clone(), basket.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(b.approve_duplicates(&request, &basket, &c));
            ctx2.request_repaint();
        });
        self.stage = Stage::Approving {
            rx,
            cancel,
            reconfirm,
        };
    }

    /// For captures and tests with a SIMULATED backend: approves right here and opens the confirmation.
    pub fn confirm_now(&mut self, backend: &Arc<dyn Backend>, basket: &Basket) {
        let Some(o) = &self.outcome else { return };
        let approval = backend.approve_duplicates(
            &o.results.request(),
            basket,
            &Arc::new(AtomicBool::new(false)),
        );
        self.open_confirm(approval, false);
    }

    fn open_confirm(&mut self, approval: DupApproval, reconfirm: bool) {
        self.stage = Stage::Confirm(Box::new(Confirm {
            show_all: false,
            reconfirm,
            focused: false,
            sums: Sums::of(approval.preview()),
            approval: Arc::new(approval),
        }));
    }

    /// The confirmation was accepted: sends on a thread.
    pub fn execute(
        &mut self,
        ctx: &egui::Context,
        backend: &Arc<dyn Backend>,
        basket: &Basket,
        dry: bool,
        vol: VolumeCtx,
        used_before: Option<u64>,
    ) {
        let Stage::Confirm(c) = &self.stage else {
            return;
        };
        let approval = c.approval.clone();
        // Elevated processes do not delete (the cleaner also refuses); said before creating the log.
        if blocked_by_elevation(backend.is_elevated(), dry, backend.is_demo()) {
            self.stage = Stage::Idle;
            self.notice = Some(("dup-elevated", 12.0));
            self.focus_back(Opener::Send);
            return;
        }
        let progress = Progress::new();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (b, basket, p, ctx2) = (
            backend.clone(),
            basket.clone(),
            progress.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(send(&b, &approval, &basket, dry, vol, used_before, &p));
            ctx2.request_repaint();
        });
        self.stage = Stage::Running(Box::new(Running {
            progress,
            rx,
            dry,
            cancelled: false,
            close_blocked: false,
        }));
        ctx.request_repaint();
    }

    /// For captures and tests with a SIMULATED backend: sends right here and leaves the summary.
    pub fn run_now(
        &mut self,
        backend: &Arc<dyn Backend>,
        basket: &Basket,
        dry: bool,
        vol: VolumeCtx,
        used_before: Option<u64>,
    ) {
        let Stage::Confirm(c) = &self.stage else {
            return;
        };
        let result = send(
            backend,
            &c.approval,
            basket,
            dry,
            vol,
            used_before,
            &Progress::new(),
        );
        match result {
            Ok(report) => self.finish_execution(report),
            Err(e) => self.refused(&e),
        }
    }

    fn refused(&mut self, e: &ExecError) {
        self.stage = Stage::Idle;
        self.notice = Some((refusal_key(e), 12.0));
        self.focus_back(Opener::Send);
    }

    /// The thread that was sending died: what it did is not known, so the results are not to be trusted.
    fn sending_died(&mut self, dry: bool) {
        self.stage = Stage::Idle;
        if dry {
            self.notice = Some(("dup-dry-failed", 12.0));
            self.focus_back(Opener::Send);
        } else {
            self.outcome = None;
            self.page = Page::Setup;
            self.basket_seen = None;
            self.send_failed = true;
        }
    }

    fn finish_execution(&mut self, report: DupReport) {
        if !report.dry_run {
            let removed: Vec<Removed> = report
                .copies
                .iter()
                .flat_map(|c| c.removed.iter().cloned())
                .collect();
            if !removed.is_empty() {
                self.events.push(removed);
            }
            let gone = outdated(&report);
            if let Some(o) = &mut self.outcome {
                o.results.remove(|c| gone.contains(c.key()));
                o.results.clear();
            }
        }
        self.stage = Stage::Summary(Box::new(report));
    }

    /// Collects what the threads finished and asks for repaints while they work.
    pub fn poll(&mut self, ctx: &egui::Context, backend: &Arc<dyn Backend>, basket: &Basket) {
        self.return_focus = self
            .return_focus
            .and_then(|(to, frames)| (frames > 1).then(|| (to, frames - 1)));
        if let Some(s) = &self.search {
            match s.rx.try_recv() {
                Ok(result) => {
                    let removed = self.search.take().map(|s| s.removed).unwrap_or_default();
                    self.finish_search(result, removed, backend, basket);
                }
                Err(TryRecvError::Disconnected) => {
                    self.search = None;
                    self.notice = Some(("dup-search-failed", 8.0));
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        }
        match &mut self.stage {
            Stage::Approving {
                rx,
                cancel,
                reconfirm,
            } => match rx.try_recv() {
                Ok(approval) => {
                    let (cancelled, reconfirm) = (cancel.load(Ordering::SeqCst), *reconfirm);
                    if cancelled {
                        self.stage = Stage::Idle;
                        self.focus_back(Opener::Send);
                    } else {
                        self.open_confirm(approval, reconfirm);
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    let cancelled = cancel.load(Ordering::SeqCst);
                    self.stage = Stage::Idle;
                    if !cancelled {
                        self.notice = Some(("dup-approve-failed", 12.0));
                    }
                    self.focus_back(Opener::Send);
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(50)),
            },
            Stage::Running(run) => {
                let dry = run.dry;
                match run.rx.try_recv() {
                    Ok(Ok(report)) => self.finish_execution(report),
                    Ok(Err(e @ ExecError::NeedsReconfirm(_))) => {
                        // What fits in the Recycle Bin changed: approve again and ask again.
                        self.stage = Stage::Idle;
                        self.notice = Some((refusal_key(&e), 8.0));
                        self.start_approval(ctx, backend, basket, true);
                    }
                    Ok(Err(e)) => self.refused(&e),
                    Err(TryRecvError::Disconnected) => self.sending_died(dry),
                    Err(TryRecvError::Empty) => {
                        ctx.request_repaint_after(Duration::from_millis(80));
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
