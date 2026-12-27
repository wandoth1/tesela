//! Stage 1: candidates, taken from the tree alone. No file system access.

use crate::Options;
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
    pub roots_in_project: Vec<NodeId>,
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
        || (name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(b".sln"))
}

/// Is `id` a folder that is left out, with everything below it: `node_modules`, or one holding a marker?
///
/// The marker is looked up in the base tree, even if the overlay has removed it: leaving out too much is the safe side.
/// The name of the tree's root is the whole scanned path, so each of its components counts.
fn is_project(tree: &Tree, id: NodeId) -> bool {
    if !tree.node(id).is_dir() {
        return false;
    }
    let name = tree.name_bytes(id);
    let named = |n: &[u8]| n.eq_ignore_ascii_case(b"node_modules");
    let is_node_modules = if id == tree.root() {
        name.split(|&b| b == b'\\').any(named)
    } else {
        named(name)
    };
    is_node_modules
        || tree
            .children(id)
            .any(|c| tree.node(c).flags & flags::SYSTEM_INFO == 0 && is_marker(tree.name_bytes(c)))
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
    'roots: for root in roots {
        if root as usize >= tree.len() || !view.is_visible(root) {
            continue;
        }
        // The folders above a chosen root count too: it may be inside a denied folder or inside a project.
        let mut project = None;
        let mut cur = Some(root);
        while let Some(id) = cur {
            if excluded(id) {
                continue 'roots;
            }
            if is_project(tree, id) {
                project = Some(id);
            }
            cur = tree.parent(id);
        }
        if let Some(outermost) = project {
            out.project_folders.push(outermost);
            out.roots_in_project.push(root);
            continue;
        }

        stack.push(root);
        while let Some(id) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                return out;
            }
            if std::mem::replace(&mut seen[id as usize], true) || removed(id) || excluded(id) {
                continue;
            }
            let node = tree.node(id);
            if node.flags & flags::SYSTEM_INFO != 0 {
                continue;
            }
            // A reparse point without the CLOUD flag is a link; the scanner applies the same rule to folders.
            let link = node.flags & flags::REPARSE != 0 && node.flags & flags::CLOUD == 0;
            if node.is_dir() {
                if link {
                    continue;
                }
                if is_project(tree, id) {
                    out.project_folders.push(id);
                    continue;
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
    use tesela_model::{Batch, EntryData, FinishOptions, TreeBuilder};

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
        ] {
            assert!(is_marker(name.as_bytes()), "{name}");
        }
        for name in [
            "git",
            ".gitignore",
            "Cargo.lock",
            "package-lock.json",
            "app.slnx",
            "sln",
            "go.mod.bak",
        ] {
            assert!(!is_marker(name.as_bytes()), "{name}");
        }
    }
}
