//! The engine over real trees: the scanner reads small temporary folders and `find` compares their files.

#[path = "common/tempdir.rs"]
mod tempdir;

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
use tempdir::TempDir;
use tesela_dupes::{Options, Phase, Progress, Report, RootRejection, SkipReason, find};
use tesela_model::{NodeId, Overlay, Tree, View, flags};
use tesela_scanner::{ScanOptions, scan};

/// `len` bytes that depend on `seed` and do not repeat (SplitMix64).
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(len);
    out
}

/// `data` with the byte at `at` changed.
fn flipped(data: &[u8], at: usize) -> Vec<u8> {
    let mut out = data.to_vec();
    out[at] ^= 0xFF;
    out
}

fn scan_options(dir: &TempDir) -> ScanOptions {
    let mut o = ScanOptions::new(dir.root());
    o.threads = 2;
    // No known folders: nothing outside the temporary folder is looked at.
    o.priority_paths = Some(vec![]);
    o
}

fn tree(dir: &TempDir) -> Tree {
    scan(scan_options(dir)).expect("scans").tree
}

/// Options that consider every non-empty file below the root.
fn all() -> Options {
    let mut o = Options::new(vec![0]);
    o.min_size = 1;
    o
}

fn run(tree: &Tree, options: &Options) -> Report {
    let progress = Progress::default();
    let report = find(
        View::new(tree, None),
        options,
        &progress,
        &AtomicBool::new(false),
    )
    .expect("finds");
    assert_eq!(progress.phase(), Phase::Done);
    let load = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    assert_eq!(load(&progress.files_done), load(&progress.files_total));
    assert_eq!(load(&progress.bytes_read), load(&progress.bytes_total));
    report
}

fn node(tree: &Tree, rel: &str) -> NodeId {
    let mut id = tree.root();
    for part in rel.split('/') {
        id = tree
            .child_by_name(id, part.as_bytes())
            .unwrap_or_else(|| panic!("no {rel} in the tree"));
    }
    id
}

/// Each group as the paths of its files below the scan root, with `/`. The groups are sorted, so the comparison does not
/// depend on how much each one takes on disk.
fn groups(tree: &Tree, report: &Report) -> Vec<Vec<String>> {
    let root = tree.path(tree.root());
    let mut out: Vec<Vec<String>> = report
        .groups
        .iter()
        .map(|g| {
            g.files
                .iter()
                .map(|f| {
                    assert_eq!(f.path, tree.path(f.node), "exact path of its node");
                    f.path
                        .strip_prefix(&root)
                        .expect("below the root")
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect()
        })
        .collect();
    out.sort();
    out
}

/// `Report::rejected_roots` for chosen roots that were all rejected for the same reason.
fn rejected(roots: &[NodeId], reason: RootRejection) -> Vec<(NodeId, RootRejection)> {
    let mut out: Vec<_> = roots.iter().map(|&r| (r, reason)).collect();
    out.sort_unstable_by_key(|r| r.0);
    out
}

fn skipped(report: &Report) -> Vec<(SkipReason, u64)> {
    SkipReason::ALL
        .into_iter()
        .map(|r| (r, report.skipped.get(r)))
        .filter(|&(_, n)| n > 0)
        .collect()
}

#[test]
fn equal_and_different_contents() {
    let dir = TempDir::new();
    let data = noise(1, 40_000);
    dir.write("a.bin", &data);
    dir.write("sub/b.bin", &data);
    dir.write("sub/deep/c.bin", &data);
    dir.write("other.bin", &noise(2, 40_000));
    dir.write("lonely.bin", &noise(3, 41_000));
    dir.write("empty", b"");
    dir.write("sub/empty", b"");
    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(
        groups(&tree, &report),
        [["a.bin", "sub/b.bin", "sub/deep/c.bin"]]
    );
    assert_eq!(report.skipped.total(), 0);
    assert!(!report.cancelled);
    let group = &report.groups[0];
    assert_eq!(group.size, 40_000);
    // NTFS shares no clusters between files; other volumes are not predicted here.
    if scan(scan_options(&dir))
        .expect("scans")
        .summary
        .fs_name
        .eq_ignore_ascii_case("NTFS")
    {
        assert!(!group.may_share_clusters);
    }
    assert_eq!(group.hash, *blake3::hash(&data).as_bytes());
    for f in &group.files {
        let meta = fs::metadata(&f.path).unwrap();
        assert_eq!(f.links, 1);
        assert_eq!(f.modified, meta.modified().unwrap());
        assert_eq!(f.created, meta.created().unwrap());
        assert!(f.alloc >= 40_000);
    }
    assert_eq!(group.recoverable(), 2 * group.files[0].alloc);
}

#[test]
fn a_difference_in_the_middle_is_found() {
    let dir = TempDir::new();
    let data = noise(1, 100_000);
    dir.write("a", &data);
    dir.write("b", &data);
    // Same size and same first and last 8 KiB.
    dir.write("c", &flipped(&data, 50_000));
    dir.write("d", &flipped(&data, 8192));
    dir.write("e", &flipped(&data, 100_000 - 8193));
    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
}

#[test]
fn around_16_kib() {
    let dir = TempDir::new();
    for size in [16_383usize, 16_384, 16_385] {
        let data = noise(size as u64, size);
        dir.write(&format!("{size}-a"), &data);
        dir.write(&format!("{size}-b"), &data);
        // Above 16 KiB, byte 8192 is the only one that stage 2 does not read.
        dir.write(&format!("{size}-x"), &flipped(&data, 8192));
    }
    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(
        groups(&tree, &report),
        [
            ["16383-a", "16383-b"],
            ["16384-a", "16384-b"],
            ["16385-a", "16385-b"]
        ]
    );
    for g in &report.groups {
        assert_eq!(
            g.hash,
            *blake3::hash(&fs::read(&g.files[0].path).unwrap()).as_bytes()
        );
    }
}

#[test]
fn hard_links_count_once() {
    let dir = TempDir::new();
    let data = noise(1, 30_000);
    dir.write("a", &data);
    fs::hard_link(dir.path("a"), dir.path("b")).unwrap();
    dir.write("c", &data);
    let only = noise(2, 31_000);
    dir.write("d", &only);
    fs::hard_link(dir.path("d"), dir.path("e")).unwrap();

    // With the scanner's deduplication the extra link has no size; without it, the engine tells by identity.
    for dedup in [true, false] {
        let mut o = scan_options(&dir);
        o.dedup_hard_links = dedup;
        let tree = scan(o).unwrap().tree;
        let report = run(&tree, &all());
        assert_eq!(groups(&tree, &report), [["a", "c"]], "dedup {dedup}");
        assert_eq!(report.groups[0].files[0].links, 2);
        assert_eq!(report.groups[0].files[1].links, 1);
        // Removing `c` while keeping `a` frees something, the other way round nothing: the sure figure is 0.
        assert_eq!(report.groups[0].recoverable(), 0);
        assert_eq!(report.skipped.total(), 0);
    }
}

#[test]
fn hard_linked_copies_do_not_raise_a_group_in_the_order() {
    let dir = TempDir::new();
    let big = noise(1, 200_000);
    dir.write("big-a", &big);
    dir.write("big-b", &big);
    fs::hard_link(dir.path("big-a"), dir.path("big-z")).unwrap();
    let small = noise(2, 20_000);
    dir.write("small-a", &small);
    dir.write("small-b", &small);
    let tree = tree(&dir);
    let report = run(&tree, &all());
    let sizes: Vec<u64> = report.groups.iter().map(|g| g.size).collect();
    assert_eq!(sizes, [20_000, 200_000]);
    assert!(report.groups[0].recoverable() >= 20_000);
    assert_eq!(report.groups[1].recoverable(), 0);
}

#[test]
fn overlapping_roots_give_each_file_once() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    dir.write("x/a", &data);
    dir.write("x/y/b", &data);
    dir.write("z/c", &data);
    let tree = tree(&dir);
    let (x, y, z) = (node(&tree, "x"), node(&tree, "x/y"), node(&tree, "z"));
    let mut options = all();
    options.roots = vec![y, x, 0, x, z, node(&tree, "x/a"), 9_999];
    let report = run(&tree, &options);
    assert_eq!(groups(&tree, &report), [["x/a", "x/y/b", "z/c"]]);

    options.roots = vec![x];
    assert_eq!(
        groups(&tree, &run(&tree, &options)),
        [["x/a", "x/y/b"]],
        "only below the root"
    );
    options.roots = vec![node(&tree, "x/a"), node(&tree, "z/c")];
    assert_eq!(
        groups(&tree, &run(&tree, &options)),
        [["x/a", "z/c"]],
        "a file can be a root"
    );
    options.roots = vec![];
    assert!(run(&tree, &options).groups.is_empty());
}

#[test]
fn what_the_overlay_removed_is_not_looked_at() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    for rel in ["a", "b", "gone/c", "gone/d"] {
        dir.write(rel, &data);
    }
    let tree = tree(&dir);
    let mut overlay = Overlay::new(&tree);
    overlay.remove(&tree, node(&tree, "gone"));
    overlay.remove(&tree, node(&tree, "b"));
    let view = View::new(&tree, Some(&overlay));
    let progress = Progress::default();
    let cancel = AtomicBool::new(false);
    let report = find(view, &all(), &progress, &cancel).unwrap();
    assert!(report.groups.is_empty());
    assert_eq!(report.skipped.total(), 0);
    let mut options = all();
    options.roots = vec![node(&tree, "gone")];
    assert!(
        find(view, &options, &progress, &cancel)
            .unwrap()
            .groups
            .is_empty()
    );
}

#[test]
fn minimum_size() {
    let dir = TempDir::new();
    for (name, size) in [("small", 4_999), ("exact", 5_000), ("big", 5_001)] {
        let data = noise(size as u64, size);
        dir.write(&format!("{name}-1"), &data);
        dir.write(&format!("{name}-2"), &data);
    }
    let tree = tree(&dir);
    let mut options = all();
    options.min_size = 5_000;
    assert_eq!(
        groups(&tree, &run(&tree, &options)),
        [["big-1", "big-2"], ["exact-1", "exact-2"]]
    );
    // The default is 1 MiB.
    assert!(run(&tree, &Options::new(vec![0])).groups.is_empty());
    options.min_size = 0;
    assert_eq!(run(&tree, &options).groups.len(), 3);
}

#[test]
fn project_folders_are_left_out() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    let keep = ["keep-1", "plain/deeper/keep-2"];
    for rel in keep {
        dir.write(rel, &data);
    }
    let projects = [
        ("p1", ".git/HEAD"),
        ("p2", ".hg/x"),
        ("p3", ".svn/x"),
        ("a/b/p4", "Cargo.TOML"),
        ("a/p5", "package.json"),
        ("p6", "pyproject.toml"),
        ("p7", "go.mod"),
        ("p8", "pom.xml"),
        ("p9", "App.SLN"),
        ("p11", "All.SlnX"),
        // A worktree or a submodule has a `.git` FILE.
        ("p10", ".git"),
    ];
    for (folder, marker) in projects {
        dir.write(&format!("{folder}/{marker}"), b"m");
        dir.write(&format!("{folder}/copy"), &data);
        dir.write(&format!("{folder}/src/deep/copy"), &data);
    }
    dir.write("plain/Node_Modules/pkg/copy", &data);
    // A project inside a project is not reported on its own.
    dir.write("p1/inner/package.json", b"m");
    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [keep]);
    let mut expected: Vec<NodeId> = projects.iter().map(|(f, _)| node(&tree, f)).collect();
    expected.push(node(&tree, "plain/Node_Modules"));
    expected.sort_unstable();
    assert_eq!(report.project_folders, expected);
    assert!(report.rejected_roots.is_empty() && report.partial_roots.is_empty());
    assert_eq!(report.unlisted_folders, 0);

    // A chosen folder that is a project is left out and reported.
    let chosen = [node(&tree, "p1"), node(&tree, "plain/Node_Modules")];
    let mut options = all();
    options.roots = chosen.to_vec();
    let report = run(&tree, &options);
    assert!(report.groups.is_empty() && report.project_folders.is_empty());
    assert_eq!(
        report.rejected_roots,
        rejected(&chosen, RootRejection::Project)
    );

    // What is chosen INSIDE a project is compared: folders and files.
    options.roots = vec![
        node(&tree, "a/b/p4/src/deep"),
        node(&tree, "plain/Node_Modules/pkg"),
        node(&tree, "p9/copy"),
    ];
    let report = run(&tree, &options);
    assert_eq!(
        groups(&tree, &report),
        [[
            "a/b/p4/src/deep/copy",
            "p9/copy",
            "plain/Node_Modules/pkg/copy"
        ]]
    );
    assert!(report.rejected_roots.is_empty());
}

#[test]
fn a_marker_above_a_chosen_folder_is_ignored() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    // A home folder kept in git.
    dir.write(".git/HEAD", b"m");
    dir.write("Documents/a", &data);
    dir.write("Documents/b", &data);
    dir.write("Downloads/c", &data);
    let tree = tree(&dir);
    let mut options = all();
    options.roots = vec![node(&tree, "Documents"), node(&tree, "Downloads")];
    let report = run(&tree, &options);
    assert_eq!(
        groups(&tree, &report),
        [["Documents/a", "Documents/b", "Downloads/c"]]
    );
    assert!(report.rejected_roots.is_empty() && report.project_folders.is_empty());

    // Choosing the folder that holds the marker is another matter.
    let report = run(&tree, &all());
    assert!(report.groups.is_empty());
    assert_eq!(
        report.rejected_roots,
        rejected(&[0], RootRejection::Project)
    );
}

#[test]
fn overlapping_roots_and_projects_do_not_depend_on_the_order() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    dir.write("top/a", &data);
    dir.write("top/b", &data);
    dir.write("top/proj/Cargo.toml", b"m");
    dir.write("top/proj/c", &data);
    dir.write("top/proj/inner/d", &data);
    dir.write("top/proj/inner/e", &data);
    let tree = tree(&dir);
    let (top, proj, inner) = (
        node(&tree, "top"),
        node(&tree, "top/proj"),
        node(&tree, "top/proj/inner"),
    );
    let check = |orders: &[&[NodeId]], files: &[&str], found: &[NodeId], chosen: &[NodeId]| {
        for roots in orders {
            let mut options = all();
            options.roots = roots.to_vec();
            let report = run(&tree, &options);
            assert_eq!(groups(&tree, &report), [files], "{roots:?}");
            assert_eq!(report.project_folders, found, "{roots:?}");
            assert_eq!(
                report.rejected_roots,
                rejected(chosen, RootRejection::Project),
                "{roots:?}"
            );
        }
    };
    // The project is chosen along with the folder that contains it: it stays out.
    check(
        &[&[top, proj], &[proj, top]],
        &["top/a", "top/b"],
        &[proj],
        &[proj],
    );
    // A folder chosen inside a project that is below another root is compared.
    check(
        &[&[top, inner], &[inner, top]],
        &["top/a", "top/b", "top/proj/inner/d", "top/proj/inner/e"],
        &[proj],
        &[],
    );
    check(
        &[&[proj, inner], &[inner, proj]],
        &["top/proj/inner/d", "top/proj/inner/e"],
        &[],
        &[proj],
    );
    check(
        &[
            &[top, proj, inner],
            &[top, inner, proj],
            &[proj, top, inner],
            &[proj, inner, top],
            &[inner, top, proj],
            &[inner, proj, top],
        ],
        &["top/a", "top/b", "top/proj/inner/d", "top/proj/inner/e"],
        &[proj],
        &[proj],
    );
}

#[test]
fn only_the_last_component_of_the_scan_root_is_its_name() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    dir.write("node_modules/pkg/a", &data);
    dir.write("node_modules/pkg/b", &data);
    let scan_at = |rel: &str| {
        let o = ScanOptions {
            priority_paths: Some(vec![]),
            ..ScanOptions::new(dir.path(rel))
        };
        scan(o).unwrap().tree
    };
    let tree = scan_at("node_modules");
    let report = run(&tree, &all());
    assert!(report.groups.is_empty());
    assert_eq!(
        report.rejected_roots,
        rejected(&[0], RootRejection::Project)
    );

    let tree = scan_at("node_modules/pkg");
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert!(report.rejected_roots.is_empty());
}

#[test]
fn denied_nodes_stay_out() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    for rel in ["a", "b", "denied/c", "denied/sub/d", "e"] {
        dir.write(rel, &data);
    }
    let tree = tree(&dir);
    let denied = [node(&tree, "denied"), node(&tree, "e")];
    let chosen = [node(&tree, "denied/sub"), denied[1]];
    let mut options = all();
    options.excluded = Some(Arc::new(move |id| denied.contains(&id)));
    let report = run(&tree, &options);
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert!(
        report.rejected_roots.is_empty(),
        "nothing denied was chosen"
    );
    // A denied root, and one inside a denied folder, are rejected and reported.
    options.roots = vec![chosen[0], chosen[1], node(&tree, "a"), node(&tree, "b")];
    let report = run(&tree, &options);
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert_eq!(
        report.rejected_roots,
        rejected(&chosen, RootRejection::Denied)
    );
}

#[test]
fn a_chosen_link_is_reported_and_not_followed() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    dir.write("target/a", &data);
    dir.write("target/b", &data);
    let path = dir.path("junction");
    // A junction needs no privilege. Its target is inside this test's own folder.
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&path)
        .arg(dir.path("target"))
        .output()
        .expect("runs cmd");
    assert!(made.status.success(), "mklink failed");

    let tree = tree(&dir);
    let link = node(&tree, "junction");
    let mut options = all();
    options.roots = vec![link];
    let report = run(&tree, &options);
    assert!(report.groups.is_empty());
    assert_eq!(
        report.rejected_roots,
        rejected(&[link], RootRejection::Link)
    );

    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["target/a", "target/b"]]);
    assert!(report.rejected_roots.is_empty());
    assert_eq!(report.unlisted_folders, 0);
}

#[test]
fn files_that_changed_since_the_scan_are_left_out() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    for rel in [
        "a",
        "b",
        "rewritten",
        "truncated",
        "grown",
        "removed",
        "sub/removed",
    ] {
        dir.write(rel, &data);
    }
    dir.write("replaced", &data);
    let tree = tree(&dir);
    let open = |rel: &str| OpenOptions::new().write(true).open(dir.path(rel)).unwrap();
    // Same size, different contents and time.
    let mut f = open("rewritten");
    f.write_all(b"changed").unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(86_400))
        .unwrap();
    drop(f);
    open("truncated").set_len(100).unwrap();
    open("grown").set_len(30_000).unwrap();
    fs::remove_file(dir.path("removed")).unwrap();
    fs::remove_dir_all(dir.path("sub")).unwrap();
    fs::remove_file(dir.path("replaced")).unwrap();
    fs::create_dir(dir.path("replaced")).unwrap();

    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert_eq!(
        skipped(&report),
        [
            (SkipReason::ChangedSinceScan, 5),
            // A folder cannot be opened as a file.
            (SkipReason::CouldNotOpen, 1)
        ]
    );
}

#[test]
fn a_file_locked_by_another_program_is_left_out() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    for rel in ["a", "b", "locked"] {
        dir.write(rel, &data);
    }
    let tree = tree(&dir);
    let _lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.path("locked"))
        .unwrap();
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert_eq!(skipped(&report), [(SkipReason::CouldNotOpen, 1)]);
}

#[test]
fn a_file_open_for_writing_is_still_compared() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    for rel in ["a", "b"] {
        dir.write(rel, &data);
    }
    let tree = tree(&dir);
    // The writer only lets others read.
    let _writer = OpenOptions::new()
        .write(true)
        .share_mode(1)
        .open(dir.path("b"))
        .unwrap();
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert_eq!(report.skipped.total(), 0);
}

#[test]
fn system_and_offline_attributes() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    for rel in ["a", "b"] {
        dir.write(rel, &data);
    }
    for (rel, attribute) in [("system", 0x4), ("offline", 0x1000)] {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(attribute)
            .open(dir.path(rel))
            .unwrap();
        f.write_all(&data).unwrap();
        drop(f);
        assert_ne!(
            fs::metadata(dir.path(rel)).unwrap().file_attributes() & attribute,
            0
        );
    }
    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "b"]]);
    assert_eq!(
        skipped(&report),
        [(SkipReason::System, 1), (SkipReason::CloudOnly, 1)]
    );
}

#[test]
fn names_that_are_not_unicode_and_names_windows_would_trim() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    // An unpaired surrogate.
    let odd = OsString::from_wide(&[0x61, 0xD800, 0x62]);
    fs::write(dir.root().join(&odd), &data).unwrap();
    dir.write("copy", &data);
    // `name.` and `name` are different files, reachable only through a verbatim path.
    let verbatim_root = fs::canonicalize(dir.root()).unwrap();
    let other = noise(2, 20_000);
    fs::write(verbatim_root.join("name."), &data).unwrap();
    fs::write(verbatim_root.join("name"), &other).unwrap();
    fs::write(verbatim_root.join("twin "), &other).unwrap();

    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(report.skipped.total(), 0);
    assert_eq!(report.groups.len(), 2);
    let root = tree.path(tree.root());
    let mut names: Vec<Vec<OsString>> = report
        .groups
        .iter()
        .map(|g| {
            g.files
                .iter()
                .map(|f| f.path.strip_prefix(&root).unwrap().as_os_str().to_owned())
                .collect()
        })
        .collect();
    for n in &mut names {
        n.sort();
    }
    names.sort();
    let mut expected = vec![
        vec![odd, OsString::from("copy"), OsString::from("name.")],
        vec![OsString::from("name"), OsString::from("twin ")],
    ];
    for n in &mut expected {
        n.sort();
    }
    expected.sort();
    assert_eq!(names, expected);
}

#[test]
fn paths_longer_than_260() {
    let dir = TempDir::new();
    let data = noise(1, 20_000);
    let deep = ["a-folder-with-a-rather-long-name-0123456789"; 7].join("/");
    let long = dir.write(&format!("{deep}/copy"), &data);
    assert!(long.as_os_str().len() > 300);
    dir.write("copy", &data);
    let tree = tree(&dir);
    let report = run(&tree, &all());
    assert_eq!(
        groups(&tree, &report),
        [[format!("{deep}/copy"), "copy".into()]]
    );
    assert_eq!(report.skipped.total(), 0);
}

#[test]
fn cancellation() {
    let dir = TempDir::new();
    let data = noise(1, 100_000);
    for rel in ["a", "b", "sub/c"] {
        dir.write(rel, &data);
    }
    let tree = tree(&dir);
    let view = View::new(&tree, None);

    let progress = Progress::default();
    let report = find(view, &all(), &progress, &AtomicBool::new(true)).unwrap();
    assert!(report.cancelled && report.groups.is_empty());
    assert_eq!(progress.phase(), Phase::Done);

    // Cancelled while the candidates are chosen.
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let last = node(&tree, "sub/c");
    let mut options = all();
    options.excluded = Some(Arc::new(move |id| {
        if id == last {
            flag.store(true, Ordering::Relaxed);
        }
        false
    }));
    let report = find(view, &options, &progress, &cancel).unwrap();
    assert!(report.cancelled && report.groups.is_empty());
}

#[test]
fn the_result_does_not_depend_on_the_threads() {
    let dir = TempDir::new();
    // Several groups that take the same on disk, and some larger ones.
    for g in 0..12u64 {
        let data = noise(g, 20_000 + 40_000 * (g as usize % 3));
        for copy in 0..2 + g % 3 {
            dir.write(&format!("d{copy}/g{g:02}"), &data);
        }
    }
    let tree = tree(&dir);
    let mut options = all();
    options.threads = 1;
    let one = run(&tree, &options);
    assert_eq!(one.groups.len(), 12);
    options.threads = 4;
    for _ in 0..3 {
        let four = run(&tree, &options);
        assert_eq!(one.groups, four.groups);
        assert_eq!(one.skipped, four.skipped);
    }
    let order: Vec<(u64, PathBuf)> = one
        .groups
        .iter()
        .map(|g| (g.recoverable(), g.files[0].path.clone()))
        .collect();
    let mut sorted = order.clone();
    sorted.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    assert_eq!(order, sorted);
    for g in &one.groups {
        assert!(g.files.windows(2).all(|w| w[0].path < w[1].path));
    }
}

/// Attributes, size and times of every file below `dir`.
fn snapshot(dir: &Path, out: &mut Vec<(PathBuf, u32, u64, u64, u64)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let m = fs::metadata(&path).unwrap();
        if m.is_dir() {
            snapshot(&path, out);
        } else {
            out.push((
                path,
                m.file_attributes(),
                m.file_size(),
                m.last_write_time(),
                m.creation_time(),
            ));
        }
    }
}

#[test]
fn nothing_is_written() {
    let dir = TempDir::new();
    let data = noise(1, 100_000);
    for rel in ["a", "b", "sub/c", "sub/read-only"] {
        dir.write(rel, &data);
    }
    let read_only = dir.path("sub/read-only");
    let set_read_only = |value: bool| {
        let mut p = fs::metadata(&read_only).unwrap().permissions();
        p.set_readonly(value);
        fs::set_permissions(&read_only, p).unwrap();
    };
    set_read_only(true);
    let old = File::options().write(true).open(dir.path("a")).unwrap();
    old.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    drop(old);
    let tree = tree(&dir);
    let mut before = Vec::new();
    snapshot(dir.root(), &mut before);
    let report = run(&tree, &all());
    let mut after = Vec::new();
    snapshot(dir.root(), &mut after);
    assert_eq!(report.groups[0].files.len(), 4);
    assert_eq!(before, after);
    assert_eq!(before.len(), 4);
    for (path, ..) in &after {
        assert_eq!(fs::read(path).unwrap(), data);
    }
    set_read_only(false);
}

/// Files compressed by the system (WOF) are reparse points that a normal listing hides. Opened without following
/// reparse points they must still give their real contents, or be left out; never, say, zeros that would make different
/// files look alike.
#[test]
fn system_compressed_files_are_never_confused() {
    let dir = TempDir::new();
    let data = vec![b'a'; 128 * 1024];
    let files = [
        dir.write("a", &data),
        dir.write("b", &flipped(&data, 64 * 1024)),
        dir.write("c", &data),
    ];
    let compressed = std::process::Command::new("compact")
        .args(["/c", "/exe:xpress4k"])
        .args(&files)
        .output()
        .is_ok_and(|o| o.status.success());
    let tree = tree(&dir);
    if !compressed || tree.node(node(&tree, "a")).alloc >= data.len() as u64 {
        // Written past the test harness capture, so that a run that checked nothing says so.
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED system_compressed_files_are_never_confused: the files were not compressed"
        );
        return;
    }
    assert_eq!(tree.node(node(&tree, "a")).flags & flags::REPARSE, 0);
    let report = run(&tree, &all());
    assert_eq!(groups(&tree, &report), [["a", "c"]]);
    assert_eq!(report.skipped.total(), 0);
}
