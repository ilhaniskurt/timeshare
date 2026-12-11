use std::io;
use std::path::{Path, PathBuf};

/// Reads the env file of a variant (`VariantService::env_file`).
pub trait EnvFileSource: Send + Sync {
    /// The home directory that a leading `~` in an env file path stands for; `None` when
    /// the user has none.
    fn home(&self) -> Option<PathBuf>;

    /// The text of the file at `path`. The error names no content of the file.
    fn read(&self, path: &Path) -> io::Result<String>;
}
