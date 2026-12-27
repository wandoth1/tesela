//! A folder under the temporary directory, removed on drop. Tests write and delete only inside it. The few that make a
//! link point it inside the folder; links are removed as links before the folder is cleared.

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

const PREFIX: &str = "tesela-dupes-test-";

pub struct TempDir(PathBuf);

// Not every test binary uses every helper.
#[allow(dead_code)]
impl TempDir {
    pub fn new() -> TempDir {
        let root = std::env::temp_dir().join(format!("{PREFIX}{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).expect("creates the temporary folder");
        TempDir(root)
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    /// `rel` beneath the folder, with `/` as the separator.
    pub fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel.replace('/', "\\"))
    }

    /// Creates a file (and its folders) with `data`.
    pub fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().expect("has a parent")).expect("creates the folders");
        fs::write(&path, data).expect("writes the file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let ours = self.0.parent() == Some(std::env::temp_dir().as_path())
            && self
                .0
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(PREFIX));
        // The canonical path is verbatim: names ending in a dot or a space stay as they are below it.
        if ours && fs::canonicalize(&self.0).is_ok_and(|root| remove_links(&root).is_ok()) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// Removes every reparse point below `dir` itself, never what it points at.
fn remove_links(dir: &Path) -> std::io::Result<()> {
    const DIRECTORY: u32 = 0x10;
    const REPARSE_POINT: u32 = 0x400;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        // From the listing: the entry is not opened.
        let attributes = entry.metadata()?.file_attributes();
        let is_dir = attributes & DIRECTORY != 0;
        if attributes & REPARSE_POINT != 0 {
            if is_dir {
                fs::remove_dir(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        } else if is_dir {
            remove_links(&path)?;
        }
    }
    Ok(())
}
