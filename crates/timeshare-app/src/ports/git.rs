use std::fmt;
use std::path::{Path, PathBuf};

/// The git checkout a directory belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutInfo {
    pub root: PathBuf,
    pub common_dir: Option<PathBuf>,
    pub is_primary: bool,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub dirty: bool,
}

/// Reads git metadata.
pub trait GitInfo: Send + Sync {
    fn checkout(&self, dir: &Path) -> Result<CheckoutInfo, GitError>;

    /// The root of the checkout `dir` is in, or `None` outside a repository. It must be
    /// cheap (no `git status`): the Bash guard calls it before every command.
    fn root(&self, dir: &Path) -> Result<Option<PathBuf>, GitError>;
}

/// git could not describe the directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    /// The directory is not inside a git repository.
    NotARepo,
    /// The directory is inside the git checkout at this root, but the `git` command cannot
    /// be found. Outside a checkout a missing git is `NotARepo`: nothing needs it there.
    NotInstalled(PathBuf),
    Failed(String),
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotARepo => f.write_str("not a git repository"),
            Self::NotInstalled(root) => write!(
                f,
                "{} is a git checkout, but the `git` command was not found on PATH. \
                 timeshare needs git to identify the project and its worktrees here. \
                 Install git (for example `sudo apt install git`) or add it to PATH",
                root.display()
            ),
            Self::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for GitError {}
