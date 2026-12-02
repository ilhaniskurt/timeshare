//! Env files of a variant, read from the local file system.

use std::io;
use std::path::{Path, PathBuf};
use timeshare_app::ports::env_files::EnvFileSource;

/// Reads with `std::fs`. `home` is what `~` stands for.
#[derive(Clone, Debug)]
pub struct StdEnvFiles {
    home: Option<PathBuf>,
}

impl StdEnvFiles {
    pub const fn new(home: Option<PathBuf>) -> Self {
        Self { home }
    }
}

impl EnvFileSource for StdEnvFiles {
    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }
}
