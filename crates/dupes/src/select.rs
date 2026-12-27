//! Stage 1: candidates, taken from the tree alone. No file system access.

use crate::{Options, RootRejection};
use std::sync::atomic::{AtomicBool, Ordering};
use tesela_model::{NodeId, Tree, View, flags};

/// Outcome of the selection.
#[derive(Debug, Default)]
pub(crate) struct Selection {
    /// Files whose logical size at least one other candidate shares, as `(size, node)`, sorted by both.
    pub files: Vec<(u64, NodeId)>,
    /// Links (reparse points that are not cloud files) that are large enough to have been candidates.
    pub links: u64,
    pub project_folders: Vec<NodeId>,
    pub rejected_roots: Vec<(NodeId, RootRejection)>,
    pub partial_roots: Vec<NodeId>,
    pub unlisted_folders: u64,
}

/// A file or folder whose presence makes its folder a project.
fn is_marker(name: &[u8]) -> bool {
    const MARKERS: [&[u8]; 8] = [
        b".git",
        b".hg",
        b".svn",
        b"Cargo.toml",
        b"package.json",
        b"pyproject.toml",
        b"go.mod",
        b"pom.xml",
    ];
    MARKERS.iter().any(|m| name.eq_ignore_ascii_case(m))
        || [b".sln".as_slice(), b".slnx"].iter().any(|suffix| {
            name.len() >= suffix.len()
                && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        })
}

/// Is `id` a folder that is left out, with everything below it: `node_modules`, or one holding a marker?
///
/// The marker is looked up in the base tree, even if the overlay has removed it: leaving out too much is the safe side.
/// The name of the tree's root is the whole scanned path: only its last component is the folder's name.
fn is_project(tree: &Tree, id: NodeId) -> bool {
    if !tree.node(id).is_dir() {
        return false;
    }
    let mut name = tree.name_bytes(id);
    if id == tree.root() {
        let last = name.rsplit(|&b| b == b'\\').find(|c| !c.is_empty());
        name = last.unwrap_or(name);
    }
    name.eq_ignore_ascii_case(b"node_modules")
        || tree
            .children(id)
            .any(|c| tree.node(c).flags & flags::SYSTEM_INFO == 0 && is_marker(tree.name_bytes(c)))
}

/// A reparse point without the CLOUD flag is a link; the scanner applies the same rule to folders.
fn is_link(node_flags: u16) -> bool {
    node_flags & flags::REPARSE != 0 && node_flags & flags::CLOUD == 0
}

pub(crate) fn select(view: View<'_>, options: &Options, cancel: &AtomicBool) -> Selection {
    let tree = view.tree();
    let excluded = |id: NodeId| options.excluded.as_ref().is_some_and(|f| f(id));
    let removed = |id: NodeId| view.overlay().is_some_and(|o| o.is_removed(id));
    let min_size = options.min_size.max(1);
    let mut out = Selection::default();
    let mut seen = vec![false; tree.len()];
    let mut stack: Vec<NodeId> = Vec::new();

    let mut roots = options.roots.clone();
    roots.sort_unstable();
    roots.dedup();
    'roots: for &root in &roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if root as usize >= tree.len() || !view.is_visible(root) {
            continue;
        }
        // Denial reaches down from above a chosen root. Being inside a project does not: choosing the folder is
        // explicit, and a home folder kept in git must not rule out everything in it.
        let mut cur = Some(root);
        while let Some(id) = cur {
            if excluded(id) {
                out.rejected_roots.push((root, RootRejection::Denied));
                continue 'roots;
            }
            cur = tree.parent(id);
        }
        let node = tree.node(root);
        let rejection = if is_link(node.flags) {
            Some(RootRejection::Link)
        } else if is_project(tree, root) {
            Some(RootRejection::Project)
        } else if node.is_dir() && node.flags & flags::ERROR != 0 {
            Some(RootRejection::Unreadable)
        } else {
            None
        };
        if let Some(rejection) = rejection {
            out.rejected_roots.push((root, rejection));
            continue;
        }
        if node.is_dir() && node.flags & flags::INCOMPLETE != 0 {
            out.partial_roots.push(root);
        }

        stack.push(root);
        while let Some(id) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                break 'roots;
            }
            if std::mem::replace(&mut seen[id as usize], true) || removed(id) || excluded(id) {
                continue;
            }
            let node = tree.node(id);
            if node.flags & flags::SYSTEM_INFO != 0 {
                continue;
            }
            let link = is_link(node.flags);
            if node.is_dir() {
                if link {
                    continue;
                }
                if is_project(tree, id) {
                    out.project_folders.push(id);
                    continue;
                }
                // The chosen folders are reported by name, not counted here.
                if node.flags & (flags::ERROR | flags::INCOMPLETE) != 0
                    && roots.binary_search(&id).is_err()
                {
                    out.unlisted_folders += 1;
                }
                stack.extend(tree.children(id));
                continue;
            }
            // Extra hard links have size 0 in the tree; the flag says why.
            let size = view.logical(id);
            if node.flags & flags::HARDLINK != 0 || size < min_size {
                continue;
            }
            if link {
                out.links += 1;
            } else {
                out.files.push((size, id));
            }
        }
    }

    out.project_folders.sort_unstable();
    out.project_folders.dedup();
    out.files.sort_unstable();
    // A size with a single file cannot have a duplicate.
    out.files = out
        .files
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|same| same.len() > 1)
        .flatten()
        .copied()
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tesela_model::{Batch, EntryData, FinishOptions, Tree, TreeBuilder};

    /// The flags the scanner sets for files that cannot be created in a test, such as synced ones.
    #[test]
    fn synced_files_are_candidates_and_links_are_not() {
        let file = |flags: u16| EntryData {
            flags,
            logical: 1000,
            alloc: 4096,
            ..EntryData::default()
        };
        let mut builder = TreeBuilder::new();
        let mut root = Batch::detached(0);
        root.push(
            0,
            br"C:\data",
            EntryData {
                flags: flags::DIR,
                ..EntryData::default()
            },
        );
        builder.add_batch(root).unwrap();
        let mut list = Batch::listing(0, 1);
        list.push(0, b"plain", file(0));
        // Synced and on disk, with the placeholder exposed.
        list.push(0, b"synced", file(flags::REPARSE | flags::CLOUD));
        // Cloud only: the handle decides.
        list.push(0, b"online", file(flags::CLOUD));
        list.push(0, b"link", file(flags::REPARSE));
        list.push(0, b"extra-link", file(flags::HARDLINK));
        list.push(0, b"system-data", file(flags::SYSTEM_INFO));
        builder.add_batch(list).unwrap();
        let tree = builder.finish(&FinishOptions::new(0));

        let mut options = Options::new(vec![0]);
        options.min_size = 1;
        let selection = select(View::new(&tree, None), &options, &AtomicBool::new(false));
        let mut names: Vec<String> = selection
            .files
            .iter()
            .map(|&(_, id)| tree.name_lossy(id).into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["online", "plain", "synced"]);
        assert_eq!(selection.links, 1);
    }

    #[test]
    fn project_markers_ignore_ascii_case() {
        for name in [
            ".git",
            ".HG",
            ".svn",
            "cargo.TOML",
            "Package.json",
            "pyproject.toml",
            "GO.MOD",
            "pom.xml",
            "App.sln",
            "APP.SLN",
            ".sln",
            "App.slnx",
            "APP.SLNX",
        ] {
            assert!(is_marker(name.as_bytes()), "{name}");
        }
        for name in [
            "git",
            ".gitignore",
            "Cargo.lock",
            "package-lock.json",
            "app.slnxx",
            "app.sl",
            "sln",
            "go.mod.bak",
        ] {
            assert!(!is_marker(name.as_bytes()), "{name}");
        }
    }

    fn folder(flags_of: u16) -> EntryData {
        EntryData {
            flags: flags::DIR | flags_of,
            ..EntryData::default()
        }
    }

    fn sized(flags: u16) -> EntryData {
        EntryData {
            flags,
            logical: 1000,
            alloc: 4096,
            ..EntryData::default()
        }
    }

    /// Folders in every state the report tells apart. Some of them cannot be made in a test.
    fn mixed_tree() -> Tree {
        let mut builder = TreeBuilder::new();
        let mut root = Batch::detached(0);
        root.push(0, br"C:\data", folder(0));
        builder.add_batch(root).unwrap();
        let mut list = Batch::listing(0, 1);
        for (name, entry) in [
            ("plain", folder(0)),                 // 1
            ("junction", folder(flags::REPARSE)), // 2
            ("broken", folder(0)),                // 3
            ("stopped", folder(0)),               // 4: never listed
            ("proj", folder(0)),                  // 5
            ("denied", folder(0)),                // 6
            ("link", sized(flags::REPARSE)),      // 7
        ] {
            list.push(0, name.as_bytes(), entry);
        }
        builder.add_batch(list).unwrap();
        let mut plain = Batch::listing(1, 8);
        plain.push(1, b"x", sized(0));
        plain.push(1, b"broken-too", folder(0)); // 9
        plain.push(1, b"stopped-too", folder(0)); // 10: never listed
        builder.add_batch(plain).unwrap();
        builder.add_batch(Batch::failed(3, 5)).unwrap();
        builder.add_batch(Batch::failed(9, 5)).unwrap();
        let mut proj = Batch::listing(5, 11);
        proj.push(5, b"Cargo.toml", sized(0));
        builder.add_batch(proj).unwrap();
        builder.add_batch(Batch::listing(6, 12)).unwrap();
        builder.finish(&FinishOptions::new(0))
    }

    fn id(tree: &Tree, path: &str) -> NodeId {
        path.split('/').fold(tree.root(), |parent, name| {
            tree.child_by_name(parent, name.as_bytes()).expect(name)
        })
    }

    #[test]
    fn roots_that_give_nothing_and_folders_not_listed_are_reported() {
        let tree = mixed_tree();
        let denied = id(&tree, "denied");
        let mut options = Options::new(vec![]);
        options.min_size = 1;
        options.excluded = Some(std::sync::Arc::new(move |n| n == denied));
        let mut run = |roots: &[&str]| {
            options.roots = roots
                .iter()
                .map(|r| if r.is_empty() { 0 } else { id(&tree, r) })
                .collect();
            select(View::new(&tree, None), &options, &AtomicBool::new(false))
        };

        let s = run(&["junction", "broken", "stopped", "proj", "denied", "link"]);
        let mut expected = vec![
            (id(&tree, "junction"), RootRejection::Link),
            (id(&tree, "broken"), RootRejection::Unreadable),
            (id(&tree, "proj"), RootRejection::Project),
            (denied, RootRejection::Denied),
            (id(&tree, "link"), RootRejection::Link),
        ];
        expected.sort_unstable_by_key(|r| r.0);
        assert_eq!(s.rejected_roots, expected);
        // A folder that was not listed is still looked in, and said to be partial.
        assert_eq!(s.partial_roots, [id(&tree, "stopped")]);
        assert_eq!((s.unlisted_folders, s.links), (0, 0));

        let s = run(&[""]);
        assert!(s.rejected_roots.is_empty() && s.partial_roots.is_empty());
        // broken, stopped and the two inside plain.
        assert_eq!(s.unlisted_folders, 4);
        assert_eq!(s.links, 1);

        // Chosen folders are named, not counted, even when another root contains them.
        let s = run(&["", "stopped", "broken"]);
        assert_eq!(s.partial_roots, [id(&tree, "stopped")]);
        assert_eq!(
            s.rejected_roots,
            [(id(&tree, "broken"), RootRejection::Unreadable)]
        );
        assert_eq!(s.unlisted_folders, 2);
    }

    #[test]
    fn project_folders_are_sorted_after_a_cancellation() {
        let mut builder = TreeBuilder::new();
        let mut root = Batch::detached(0);
        root.push(0, br"C:\data", folder(0));
        builder.add_batch(root).unwrap();
        let mut list = Batch::listing(0, 1);
        for name in ["a", "b", "c"] {
            list.push(0, name.as_bytes(), folder(0));
        }
        builder.add_batch(list).unwrap();
        // Children are listed largest first and walked from the end: these sizes make the walk meet `c`, `b`, `a`.
        for (dir, base, name, alloc) in [
            (1, 4, "big", 65_536),
            (2, 5, ".git", 8192),
            (3, 6, ".git", 4096),
        ] {
            let mut inside = Batch::listing(dir, base);
            let entry = EntryData {
                alloc,
                ..EntryData::default()
            };
            inside.push(dir, name.as_bytes(), entry);
            builder.add_batch(inside).unwrap();
        }
        let tree = builder.finish(&FinishOptions::new(0));

        // Cancelled when the walk reaches `a`, after it met `c` and `b`.
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let (flag, last) = (cancel.clone(), id(&tree, "a"));
        let mut options = Options::new(vec![0]);
        options.excluded = Some(std::sync::Arc::new(move |n| {
            if n == last {
                flag.store(true, Ordering::Relaxed);
            }
            false
        }));
        let s = select(View::new(&tree, None), &options, &cancel);
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(s.project_folders, [id(&tree, "b"), id(&tree, "c")]);
    }
}
