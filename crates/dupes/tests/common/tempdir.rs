//! A folder under the temporary directory, removed on drop. Tests write and delete only inside it, and never create
//! junctions or symbolic links in it.

use std::fs;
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
        if ours {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
