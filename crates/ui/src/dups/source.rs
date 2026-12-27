//! Where the duplicates screen gets its results: the real engine (`tesela-dupes`) or, for `--demo`, a simulation that
//! only reads the tree in memory. Also what a search must never look at, and why.

use crate::platform;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, UNIX_EPOCH};
use tesela_cleaner::paths::{PathKey, canonical_path};
use tesela_cleaner::{Protection, Verdict, volume};
use tesela_dupes::{
    FileEntry, FileIdentity, FindError, Group, Options, Phase, Report, RootRejection, SkipReason,
};
use tesela_model::{NodeId, Tree, View, flags};

/// The user's folders offered for a search, in the order shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserFolder {
    Downloads,
    Desktop,
    Documents,
    Pictures,
    Videos,
    Music,
}

impl UserFolder {
    pub const ALL: [UserFolder; 6] = [
        UserFolder::Downloads,
        UserFolder::Desktop,
        UserFolder::Documents,
        UserFolder::Pictures,
        UserFolder::Videos,
        UserFolder::Music,
    ];

    /// Catalog identifier of its name.
    pub fn name_key(self) -> &'static str {
        match self {
            UserFolder::Downloads => "known-downloads",
            UserFolder::Desktop => "dup-folder-desktop",
            UserFolder::Documents => "dup-folder-documents",
            UserFolder::Pictures => "dup-folder-pictures",
            UserFolder::Videos => "dup-folder-videos",
            UserFolder::Music => "dup-folder-music",
        }
    }
}

/// What to search.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub roots: Vec<NodeId>,
    pub min_size: u64,
}

/// Live state of a search. The counters are the engine's; the simulation also sets its own phase.
#[derive(Debug, Default)]
pub(crate) struct SearchProgress {
    pub counters: tesela_dupes::Progress,
    simulated: AtomicU8,
}

impl SearchProgress {
    pub fn phase(&self) -> Phase {
        match self.simulated.load(Ordering::Relaxed) {
            1 => Phase::Selecting,
            2 => Phase::Ends,
            3 => Phase::Contents,
            _ => self.counters.phase(),
        }
    }
}

/// What a finished search found.
#[derive(Clone, Debug, Default)]
pub(crate) struct Found {
    pub groups: Vec<Group>,
    /// Files left out, by [`SkipReason`] index.
    pub skipped: [u64; SkipReason::COUNT],
    pub project_folders: Vec<NodeId>,
    pub rejected_roots: Vec<(NodeId, RootRejection)>,
    pub partial_roots: Vec<NodeId>,
    pub unlisted_folders: u64,
}

impl From<Report> for Found {
    fn from(r: Report) -> Found {
        let mut skipped = [0; SkipReason::COUNT];
        for reason in SkipReason::ALL {
            skipped[reason as usize] = r.skipped.get(reason);
        }
        Found {
            groups: r.groups,
            skipped,
            project_folders: r.project_folders,
            rejected_roots: r.rejected_roots,
            partial_roots: r.partial_roots,
            unlisted_folders: r.unlisted_folders,
        }
    }
}

/// What the duplicates screen needs to search.
pub(crate) trait DupSource: Send + Sync {
    /// Where the user's folders are.
    fn user_folders(&self) -> Vec<(UserFolder, PathBuf)>;

    /// Blocks until the search ends. `Ok(None)` if it was cancelled.
    fn find(
        &self,
        view: View<'_>,
        protection: &Protection,
        request: &Request,
        progress: &SearchProgress,
        cancel: &AtomicBool,
    ) -> Result<Option<Found>, FindError>;

    /// Where the scan of `scan_root` really is, to judge what to leave out.
    fn ground(&self, scan_root: &Path) -> Ground;

    /// Calendar date (year, month, day) of `unix` seconds.
    fn date(&self, unix: i64) -> (i64, u32, u32);
}

/// Entries at a volume root that belong to Windows, besides everything starting with `$`.
const SYSTEM_NAMES: [&str; 4] = [
    "system volume information",
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
];

/// Folders that hold Windows or programs when they are at the root of a volume. Protection only knows the ones of the
/// system drive; these are left out on every drive.
const PROGRAM_FOLDERS: [&str; 8] = [
    "windows",
    "program files",
    "program files (x86)",
    "program files (arm)",
    "programdata",
    "windowsapps",
    "xboxgames",
    "steamlibrary",
];

/// The games of a Steam library, wherever it is.
const STEAM_APPS: &str = "steamapps";

/// Where a scan really is: its tree may have been reached through a link or a substituted drive, or start at a folder.
#[derive(Clone, Debug)]
pub(crate) struct Ground {
    /// Real path of the scan root.
    pub root: PathKey,
    /// Root of the volume that holds it, when known: a volume mounted in a folder has no drive letter to tell it by.
    pub volume: Option<PathKey>,
    /// The folder Tesela runs from.
    pub own: Option<PathKey>,
}

impl Ground {
    /// Nothing but the path itself.
    pub fn of_path(scan_root: &Path) -> Ground {
        Ground {
            root: PathKey::new(scan_root),
            volume: None,
            own: None,
        }
    }

    /// Real path of node `id` of `tree`.
    fn key(&self, tree: &Tree, id: NodeId) -> PathKey {
        let mut names = Vec::new();
        let mut at = id;
        while let Some(up) = tree.parent(at) {
            names.push(tree.name_lossy(at));
            at = up;
        }
        names
            .iter()
            .rev()
            .fold(self.root.clone(), |key, name| key.join(name))
    }
}

/// Why a search does not look in a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Denial {
    /// It is the folder Tesela runs from.
    OwnFolder,
    /// It is inside the folder Tesela runs from.
    InOwnFolder,
    AppData,
    /// A known folder of Windows or of programs, on any drive.
    Programs,
    /// Anything else that protection denies.
    Protected,
}

impl Denial {
    /// Catalog identifier of the reason.
    pub fn key(self) -> &'static str {
        match self {
            Denial::OwnFolder => "dup-denied-own",
            Denial::InOwnFolder => "dup-denied-own-inside",
            Denial::AppData => "dup-denied-appdata",
            Denial::Programs => "dup-denied-programs",
            Denial::Protected => "dup-denied-protected",
        }
    }
}

fn denied(protection: &Protection, key: &PathKey) -> bool {
    protection.target_verdict(key) == Verdict::Denied
}

/// Is the folder at `key` itself one of programs (see [`PROGRAM_FOLDERS`] and [`STEAM_APPS`])?
fn is_program_folder(key: &PathKey, volume: Option<&PathKey>) -> bool {
    let name = key.file_name();
    name == STEAM_APPS
        || (PROGRAM_FOLDERS.contains(&name)
            && key
                .parent()
                .is_some_and(|p| p.is_drive_root() || volume == Some(&p)))
}

/// Why `id` is off limits for a search, if it is: it is inside `AppData`, a folder of programs or something protection
/// denies completely.
///
/// Folders that cannot be deleted themselves but whose contents can (known folders, the profile, `Users`) are not.
pub(crate) fn denial(
    tree: &Tree,
    id: NodeId,
    protection: &Protection,
    ground: &Ground,
) -> Option<Denial> {
    let key = ground.key(tree, id);
    let chain: Vec<PathKey> = std::iter::once(key.clone())
        .chain(key.ancestors())
        .collect();
    // Exemptions under a denied folder (what cleaning may reach in `Windows\\Temp`) stay off limits here.
    let protected = chain.iter().any(|k| denied(protection, k));
    let appdata = key.as_str().split('\\').any(|c| c == "appdata");
    let programs = chain
        .iter()
        .any(|k| is_program_folder(k, ground.volume.as_ref()));
    if !(protected || appdata || programs) {
        return None;
    }
    // Tesela's folder is denied by protection: said by its name, which is the reason the user can act on.
    Some(match &ground.own {
        Some(own) if protected && key == *own => Denial::OwnFolder,
        Some(own) if protected && key.is_same_or_under(own) => Denial::InOwnFolder,
        _ if appdata => Denial::AppData,
        _ if programs => Denial::Programs,
        _ => Denial::Protected,
    })
}

/// The topmost nodes that are off limits (see [`denial`]): the engine skips each with everything below it. Stops,
/// with what it has, when `cancel` is set.
pub(crate) fn off_limits(
    view: View<'_>,
    protection: &Protection,
    ground: &Ground,
    cancel: &AtomicBool,
) -> HashSet<NodeId> {
    let tree = view.tree();
    let mut out = HashSet::new();
    if denial(tree, tree.root(), protection, ground).is_some() {
        out.insert(tree.root());
        return out;
    }
    let mut stack = vec![(tree.root(), ground.root.clone())];
    while let Some((id, key)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        for child in view.kids(id).iter() {
            let is_dir = tree.node(child).is_dir();
            let name = tree.name_lossy(child);
            // Protection only denies single files among the system entries: no need for a path per file.
            if !is_dir
                && !name.starts_with('$')
                && !SYSTEM_NAMES.iter().any(|s| name.eq_ignore_ascii_case(s))
            {
                continue;
            }
            let child_key = key.join(&name);
            let folder = is_dir
                && (name.eq_ignore_ascii_case("appdata")
                    || is_program_folder(&child_key, ground.volume.as_ref()));
            if folder || denied(protection, &child_key) {
                out.insert(child);
            } else if is_dir {
                stack.push((child, child_key));
            }
        }
    }
    out
}

/// The real engine, on this computer.
pub(crate) struct SystemSource;

impl DupSource for SystemSource {
    fn user_folders(&self) -> Vec<(UserFolder, PathBuf)> {
        use windows_sys::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
            FOLDERID_Pictures, FOLDERID_Videos,
        };
        UserFolder::ALL
            .into_iter()
            .filter_map(|f| {
                let id = match f {
                    UserFolder::Downloads => &FOLDERID_Downloads,
                    UserFolder::Desktop => &FOLDERID_Desktop,
                    UserFolder::Documents => &FOLDERID_Documents,
                    UserFolder::Pictures => &FOLDERID_Pictures,
                    UserFolder::Videos => &FOLDERID_Videos,
                    UserFolder::Music => &FOLDERID_Music,
                };
                tesela_scanner::known_folder(id).map(|p| (f, p))
            })
            .collect()
    }

    fn find(
        &self,
        view: View<'_>,
        protection: &Protection,
        request: &Request,
        progress: &SearchProgress,
        cancel: &AtomicBool,
    ) -> Result<Option<Found>, FindError> {
        // A spinning disk reads one file at a time far faster than several at once.
        let threads = if platform::seek_penalty(&view.tree().path(view.tree().root())) == Some(true)
        {
            1
        } else {
            tesela_dupes::default_threads()
        };
        let ground = self.ground(&view.tree().path(view.tree().root()));
        let excluded = off_limits(view, protection, &ground, cancel);
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        read_and_compare(view, excluded, threads, request, progress, cancel)
    }

    fn ground(&self, scan_root: &Path) -> Ground {
        let real = canonical_path(scan_root).unwrap_or_else(|_| scan_root.to_path_buf());
        // As the backend does to deny it.
        let own = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .and_then(|d| canonical_path(&d).ok());
        Ground {
            root: PathKey::new(&real),
            volume: volume::volume_root(&real).map(|v| PathKey::new(&v)),
            own: own.map(|d| PathKey::new(&d)),
        }
    }

    fn date(&self, unix: i64) -> (i64, u32, u32) {
        platform::local_date(unix)
    }
}

/// The engine over the files below the requested folders, leaving `excluded` out.
fn read_and_compare(
    view: View<'_>,
    excluded: HashSet<NodeId>,
    threads: usize,
    request: &Request,
    progress: &SearchProgress,
    cancel: &AtomicBool,
) -> Result<Option<Found>, FindError> {
    let options = Options {
        roots: request.roots.clone(),
        min_size: request.min_size,
        threads,
        excluded: Some(Arc::new(move |id| excluded.contains(&id))),
    };
    let report = tesela_dupes::find(view, &options, &progress.counters, cancel)?;
    Ok((!report.cancelled).then(|| report.into()))
}

/// The simulation of `--demo`: files of the synthetic tree with the same size and extension stand for identical ones.
/// It reads nothing but the tree.
pub(crate) struct DemoSource {
    /// How long a search pretends to take (0 in tests).
    pub delay: Duration,
    /// The folder Tesela pretends to run from (tests).
    pub own: Option<PathBuf>,
}

/// Volume and file number of a node of the demo tree (the demo backend uses the same).
pub(crate) fn demo_identity(node: NodeId) -> FileIdentity {
    FileIdentity {
        volume_serial: 0xDE30,
        file_id: u128::from(node) + 1,
    }
}

/// Is the folder left out as a project? The demo tree only has `node_modules` folders.
fn demo_project(tree: &Tree, id: NodeId) -> bool {
    tree.node(id).is_dir() && tree.name_lossy(id).eq_ignore_ascii_case("node_modules")
}

impl DemoSource {
    fn collect(
        &self,
        view: View<'_>,
        protection: &Protection,
        request: &Request,
        cancel: &AtomicBool,
    ) -> Found {
        let tree = view.tree();
        let ground = self.ground(&tree.path(tree.root()));
        let excluded = off_limits(view, protection, &ground, cancel);
        let mut found = Found::default();
        let mut seen = vec![false; tree.len()];
        let mut buckets: BTreeMap<(u64, String), Vec<NodeId>> = BTreeMap::new();
        for &root in &request.roots {
            let mut up = Some(root);
            while let Some(id) = up {
                if excluded.contains(&id) {
                    break;
                }
                up = tree.parent(id);
            }
            if up.is_some() {
                found.rejected_roots.push((root, RootRejection::Denied));
                continue;
            }
            let mut stack = vec![root];
            while let Some(id) = stack.pop() {
                if std::mem::replace(&mut seen[id as usize], true)
                    || !view.is_visible(id)
                    || excluded.contains(&id)
                {
                    continue;
                }
                let node = tree.node(id);
                if demo_project(tree, id) {
                    found.project_folders.push(id);
                } else if node.is_dir() {
                    if node.flags & flags::INCOMPLETE != 0 {
                        found.unlisted_folders += 1;
                    }
                    stack.extend(view.kids(id).iter());
                } else if node.flags & flags::CLOUD != 0 && node.alloc == 0 {
                    found.skipped[SkipReason::CloudOnly as usize] += 1;
                } else if node.logical >= request.min_size {
                    let name = tree.name_lossy(id).to_lowercase();
                    let ext = name.rsplit('.').next().unwrap_or_default().to_string();
                    buckets.entry((node.logical, ext)).or_default().push(id);
                }
            }
        }
        found.project_folders.sort_unstable();
        let mut linked = false;
        // Largest first: the hard-linked name goes to the largest group of three or more copies.
        for ((size, ext), mut nodes) in buckets.into_iter().rev() {
            if nodes.len() < 2 {
                continue;
            }
            nodes.sort_unstable();
            let mut hash = [0u8; 32];
            hash[..8].copy_from_slice(&size.to_le_bytes());
            for (slot, b) in hash[8..].iter_mut().zip(ext.bytes()) {
                *slot = b;
            }
            // One group with a hard-linked name, so that the demo shows that case.
            let link_first = !linked && nodes.len() > 2;
            linked |= link_first;
            found.groups.push(Group {
                size,
                hash,
                may_share_clusters: false,
                files: nodes
                    .into_iter()
                    .enumerate()
                    .map(|(i, id)| {
                        let modified = UNIX_EPOCH + Duration::from_secs(u64::from(tree.mtime(id)));
                        FileEntry {
                            node: id,
                            path: tree.path(id),
                            identity: demo_identity(id),
                            links: if link_first && i == 0 { 2 } else { 1 },
                            modified,
                            created: modified,
                            alloc: tree.node(id).alloc,
                        }
                    })
                    .collect(),
            });
        }
        if !found.groups.is_empty() {
            // And one file that could not be opened, as on a real disk.
            found.skipped[SkipReason::CouldNotOpen as usize] += 1;
        }
        found
    }
}

impl DupSource for DemoSource {
    fn user_folders(&self) -> Vec<(UserFolder, PathBuf)> {
        let me = format!("{}Users\\{}", crate::demo::root_name(), crate::demo::USER);
        [
            (UserFolder::Downloads, "Descargas"),
            (UserFolder::Desktop, "Escritorio"),
            (UserFolder::Documents, "Documentos"),
            (UserFolder::Pictures, "Imágenes"),
            (UserFolder::Videos, "Vídeos"),
            (UserFolder::Music, "Música"),
        ]
        .into_iter()
        .map(|(f, name)| (f, Path::new(&me).join(name)))
        .collect()
    }

    fn find(
        &self,
        view: View<'_>,
        protection: &Protection,
        request: &Request,
        progress: &SearchProgress,
        cancel: &AtomicBool,
    ) -> Result<Option<Found>, FindError> {
        progress.simulated.store(1, Ordering::Relaxed);
        let found = self.collect(view, protection, request, cancel);
        let files: u64 = found.groups.iter().map(|g| g.files.len() as u64).sum();
        let bytes: u64 = found
            .groups
            .iter()
            .map(|g| g.size * g.files.len() as u64)
            .sum();
        const STEPS: u64 = 20;
        for (phase, total) in [(2, files * (16 << 10)), (3, bytes)] {
            progress.simulated.store(phase, Ordering::Relaxed);
            progress
                .counters
                .files_total
                .store(files, Ordering::Relaxed);
            progress
                .counters
                .bytes_total
                .store(total, Ordering::Relaxed);
            for step in 0..=STEPS {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                progress
                    .counters
                    .files_done
                    .store(files * step / STEPS, Ordering::Relaxed);
                progress
                    .counters
                    .bytes_read
                    .store(total / STEPS * step, Ordering::Relaxed);
                if !self.delay.is_zero() {
                    std::thread::sleep(self.delay / (2 * STEPS as u32));
                }
            }
        }
        Ok((!cancel.load(Ordering::Relaxed)).then_some(found))
    }

    fn ground(&self, scan_root: &Path) -> Ground {
        Ground {
            own: self.own.as_deref().map(PathKey::new),
            ..Ground::of_path(scan_root)
        }
    }

    fn date(&self, unix: i64) -> (i64, u32, u32) {
        platform::utc_date(unix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::{self, Variant};
    use tesela_cleaner::Backend;

    fn protection() -> Arc<Protection> {
        crate::demo_backend::DemoBackend::new(Duration::ZERO).protection()
    }

    fn at(tree: &Tree, rel: &str) -> NodeId {
        rel.split('\\').fold(tree.root(), |dir, name| {
            tree.child_by_name(dir, name.as_bytes())
                .unwrap_or_else(|| panic!("no `{rel}` in the demo tree"))
        })
    }

    /// Over a temporary folder of its own (which is inside AppData, so `off_limits` is not what is tried here): the
    /// real engine, its results and what is excluded.
    #[test]
    fn the_engine_finds_real_copies_and_skips_what_is_excluded() {
        let dir = crate::testdir::TestDir::new();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::create_dir(dir.join("out")).unwrap();
        for name in ["a.bin", "b.bin", "out\\c.bin"] {
            std::fs::write(dir.join(name), &data).unwrap();
        }
        let mut options = tesela_scanner::ScanOptions::new(dir.path());
        options.threads = 2;
        // No known folders: nothing outside the temporary folder is looked at.
        options.priority_paths = Some(vec![]);
        let tree = tesela_scanner::scan(options).expect("scans").tree;
        let out = tree.child_by_name(tree.root(), b"out").unwrap();
        let request = Request {
            roots: vec![tree.root()],
            min_size: 1,
        };
        let search = |excluded: HashSet<NodeId>, cancelled: bool| {
            read_and_compare(
                View::new(&tree, None),
                excluded,
                1,
                &request,
                &SearchProgress::default(),
                &AtomicBool::new(cancelled),
            )
            .expect("searches")
        };
        let names = |found: Found| {
            let mut names: Vec<String> = found.groups[0]
                .files
                .iter()
                .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let all = search(HashSet::new(), false).unwrap();
        assert_eq!(names(all), ["a.bin", "b.bin", "c.bin"]);
        let some = search(HashSet::from([out]), false).unwrap();
        assert_eq!(names(some), ["a.bin", "b.bin"]);
        assert!(search(HashSet::new(), true).is_none(), "cancelled");
    }

    #[test]
    fn what_protection_denies_and_appdata_are_off_limits_but_not_the_users_folders() {
        let t = demo::tree(Variant::Complete);
        let p = protection();
        let set = judged(&t, &p, None);
        let ground = Ground::of_path(&t.path(t.root()));
        let is_off_limits = |id| denial(&t, id, &p, &ground).is_some();
        let me = format!("Users\\{}", demo::USER);
        for rel in [
            "Windows".to_string(),
            "Archivos de programa".to_string(),
            "ProgramData".to_string(),
            format!("{me}\\AppData"),
        ] {
            let id = at(&t, &rel);
            assert!(set.contains(&id), "{rel}");
            assert!(is_off_limits(id), "{rel}");
        }
        // Untouchable as deletion targets, but their contents can be searched.
        for rel in [
            "Users".to_string(),
            me.clone(),
            format!("{me}\\Descargas"),
            format!("{me}\\Documentos"),
            format!("{me}\\Imágenes"),
            format!("{me}\\Vídeos"),
            format!("{me}\\Música"),
            format!("{me}\\Proyectos"),
        ] {
            let id = at(&t, &rel);
            assert!(!set.contains(&id), "{rel}");
            assert!(!is_off_limits(id), "{rel}");
        }
        assert!(!set.contains(&t.root()));
        // Only the topmost nodes are kept: what is below goes with them.
        for &id in &set {
            let mut up = t.parent(id);
            while let Some(a) = up {
                assert!(!set.contains(&a));
                up = t.parent(a);
            }
        }
        // Every node is judged the same way as one by one.
        for id in 0..t.len() as NodeId {
            let mut chain = Some(id);
            let mut covered = false;
            while let Some(a) = chain {
                covered |= set.contains(&a);
                chain = t.parent(a);
            }
            if t.node(id).is_dir() && t.node(id).flags & flags::SYSTEM_INFO == 0 {
                assert_eq!(covered, is_off_limits(id), "{}", t.path_lossy(id));
            }
        }
    }

    #[test]
    fn a_tree_inside_appdata_or_a_denied_folder_is_all_off_limits() {
        use tesela_cleaner::protect::ProtectionRoots;
        let p = Protection::new(&ProtectionRoots {
            denied: vec![PathBuf::from("C:\\Windows")],
            ..ProtectionRoots::default()
        });
        for root in ["C:\\Windows\\Temp", "C:\\Data\\AppData\\Local"] {
            let tree = tree_of(root);
            let set = judged(&tree, &p, None);
            assert!(set.contains(&tree.root()), "{root}");
        }
        // A `$Recycle.Bin` at the drive root, whatever the lists say.
        let tree = tree_of("C:\\");
        let set = judged(&tree, &p, None);
        let bin = tree.child_by_name(0, b"$Recycle.Bin").unwrap();
        let own = tree.child_by_name(0, b"Data").unwrap();
        let page = tree.child_by_name(0, b"pagefile.sys").unwrap();
        assert!(set.contains(&bin) && set.contains(&page) && !set.contains(&own));
    }

    fn judged(tree: &Tree, p: &Protection, volume: Option<&str>) -> HashSet<NodeId> {
        let ground = Ground {
            volume: volume.map(|v| PathKey::new(Path::new(v))),
            ..Ground::of_path(&tree.path(tree.root()))
        };
        off_limits(View::new(tree, None), p, &ground, &AtomicBool::new(false))
    }

    /// The names left out of a tree at `root` that holds `dirs`, with nothing protected.
    fn left_out(root: &str, volume: Option<&str>, dirs: &[&str]) -> Vec<String> {
        let tree = demo::tree_at(root, dirs, &[]);
        let p = Protection::new(&Default::default());
        let mut names: Vec<String> = judged(&tree, &p, volume)
            .into_iter()
            .map(|id| tree.name_lossy(id).into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn program_folders_are_left_out_whatever_protection_knows() {
        let all = [
            "Windows",
            "PROGRAM FILES",
            "Program Files (x86)",
            "Program Files (Arm)",
            "ProgramData",
            "WindowsApps",
            "XboxGames",
            "SteamLibrary",
            "SteamApps",
            "Fotos",
            "Windows 11 ISOs",
        ];
        let mut expected: Vec<&str> = all[..9].to_vec();
        expected.sort_unstable();
        assert_eq!(left_out("C:\\", None, &all), expected);
        // Deeper than a volume root, only `steamapps` is: a folder called `Windows` there may hold anything.
        assert_eq!(left_out("C:\\Copias", None, &all), ["SteamApps"]);
        // A volume mounted in a folder has its own root.
        assert_eq!(
            left_out("C:\\discos\\dos", Some("C:\\discos\\dos\\"), &all),
            expected
        );
        // A scan that starts at or inside one of them is left out whole.
        for root in [
            "C:\\Program Files",
            "C:\\SteamLibrary\\mods",
            "C:\\Juegos\\steamapps\\common",
        ] {
            let tree = demo::tree_at(root, &["Data"], &[]);
            let p = Protection::new(&Default::default());
            assert!(judged(&tree, &p, None).contains(&tree.root()), "{root}");
        }
    }

    #[test]
    fn the_reason_of_a_denial_is_the_true_one() {
        use tesela_cleaner::protect::ProtectionRoots;
        let own = "C:\\Data\\Descargas";
        let p = Protection::new(&ProtectionRoots {
            denied: vec![PathBuf::from(own), PathBuf::from("C:\\Data\\Public")],
            ..ProtectionRoots::default()
        });
        let tree = demo::tree_at(
            "C:\\Data",
            &["Descargas", "Public", "AppData", "SteamApps", "Mias"],
            &[],
        );
        let ground = Ground {
            own: Some(PathKey::new(Path::new(own))),
            ..Ground::of_path(&tree.path(tree.root()))
        };
        let why = |name: &str| {
            let id = tree.child_by_name(0, name.as_bytes()).unwrap();
            denial(&tree, id, &p, &ground)
        };
        assert_eq!(why("Descargas"), Some(Denial::OwnFolder));
        assert_eq!(why("Public"), Some(Denial::Protected));
        assert_eq!(why("AppData"), Some(Denial::AppData));
        assert_eq!(why("SteamApps"), Some(Denial::Programs));
        assert_eq!(why("Mias"), None);
        let inside = demo::tree_at(own, &["sub"], &[]);
        let ground = Ground {
            root: PathKey::new(Path::new(own)),
            ..ground.clone()
        };
        let sub = inside.child_by_name(0, b"sub").unwrap();
        assert_eq!(denial(&inside, sub, &p, &ground), Some(Denial::InOwnFolder));
    }

    /// A scan reached through a link or a substituted drive is judged by where it really is.
    #[test]
    fn the_real_path_of_the_scan_root_is_what_counts() {
        let tree = demo::tree_at("C:\\Link", &["Local", "Data"], &[]);
        let p = Protection::new(&Default::default());
        let ground = Ground::of_path(Path::new("C:\\Users\\<user>\\AppData"));
        let set = off_limits(View::new(&tree, None), &p, &ground, &AtomicBool::new(false));
        assert!(set.contains(&tree.root()));
    }

    #[test]
    fn a_cancelled_walk_stops() {
        let tree = demo::tree_at("C:\\", &["Windows"], &[]);
        let p = Protection::new(&Default::default());
        let ground = Ground::of_path(&tree.path(tree.root()));
        let cancelled = AtomicBool::new(true);
        assert!(off_limits(View::new(&tree, None), &p, &ground, &cancelled).is_empty());
    }

    #[test]
    fn the_system_ground_is_the_real_path_and_its_volume() {
        let dir = crate::testdir::TestDir::new();
        let ground = SystemSource.ground(dir.path());
        assert!(ground.root.is_drive_path());
        let volume = ground.volume.expect("a volume");
        assert!(ground.root.is_same_or_under(&volume));
        assert!(ground.own.is_some(), "the folder of the test binary");
    }

    fn tree_of(root: &str) -> Tree {
        demo::tree_at(root, &["$Recycle.Bin", "Data"], &["pagefile.sys"])
    }

    #[test]
    fn the_demo_search_is_deterministic_and_only_looks_in_the_roots() {
        let t = demo::tree(Variant::Complete);
        let p = protection();
        let src = DemoSource {
            delay: Duration::ZERO,
            own: None,
        };
        let me = format!("Users\\{}", demo::USER);
        let roots = vec![
            at(&t, &format!("{me}\\Imágenes")),
            at(&t, &format!("{me}\\Música")),
        ];
        let request = Request {
            roots: roots.clone(),
            min_size: 1 << 20,
        };
        let run = || {
            src.find(
                View::new(&t, None),
                &p,
                &request,
                &SearchProgress::default(),
                &AtomicBool::new(false),
            )
            .unwrap()
            .unwrap()
        };
        let found = run();
        assert!(!found.groups.is_empty());
        assert_eq!(found.groups, run().groups);
        for g in &found.groups {
            assert!(g.files.len() > 1 && g.size >= 1 << 20);
            for f in &g.files {
                assert_eq!(t.node(f.node).logical, g.size);
                let mut up = Some(f.node);
                while up.is_some_and(|a| !roots.contains(&a)) {
                    up = t.parent(up.unwrap());
                }
                assert!(up.is_some(), "{} is outside the roots", f.path.display());
            }
        }
        // Cancelled: nothing.
        let cancelled = src
            .find(
                View::new(&t, None),
                &p,
                &request,
                &SearchProgress::default(),
                &AtomicBool::new(true),
            )
            .unwrap();
        assert!(cancelled.is_none());
    }
}
