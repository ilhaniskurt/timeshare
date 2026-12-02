use super::lock_of;
use crate::ports::env_files::EnvFileSource;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Env files by path, and a home directory. A file that was never set is not found.
pub struct FakeEnvFiles {
    home: Mutex<Option<PathBuf>>,
    files: Mutex<BTreeMap<PathBuf, String>>,
    reads: Mutex<Vec<PathBuf>>,
}

impl Default for FakeEnvFiles {
    /// Home is `/home/test`, and there is no file.
    fn default() -> Self {
        Self {
            home: Mutex::new(Some(PathBuf::from("/home/test"))),
            files: Mutex::default(),
            reads: Mutex::default(),
        }
    }
}

impl FakeEnvFiles {
    /// The file at `path` has `text`.
    pub fn set(&self, path: impl Into<PathBuf>, text: &str) {
        lock_of(&self.files).insert(path.into(), text.to_owned());
    }

    /// The file at `path` is gone.
    pub fn remove(&self, path: &Path) {
        lock_of(&self.files).remove(path);
    }

    /// The user has no home directory.
    pub fn set_no_home(&self) {
        *lock_of(&self.home) = None;
    }

    /// Every path that was read, in order.
    pub fn reads(&self) -> Vec<PathBuf> {
        lock_of(&self.reads).clone()
    }
}

impl EnvFileSource for FakeEnvFiles {
    fn home(&self) -> Option<PathBuf> {
        lock_of(&self.home).clone()
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        lock_of(&self.reads).push(path.to_path_buf());
        lock_of(&self.files)
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}
