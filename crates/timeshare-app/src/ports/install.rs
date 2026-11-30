use std::fmt;
use std::path::{Path, PathBuf};
use timeshare_domain::install::{BinaryStep, InstallSource};

/// The user directories that install probes and harnesses look in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPaths {
    pub home: PathBuf,
    pub cargo_home: PathBuf,
    pub config_dir: PathBuf,
    /// The base of user state (`$XDG_STATE_HOME`).
    pub state_home: PathBuf,
}

/// The running binary's own path.
pub trait CurrentExe: Send + Sync {
    /// The real path of the binary, with symlinks resolved.
    fn path(&self) -> Result<PathBuf, InstallError>;
}

/// Reads facts about files.
pub trait Files: Send + Sync {
    fn is_file(&self, path: &Path) -> bool;
}

/// Checks whether one install source put the binary where it is.
pub trait InstallProbe: Send + Sync {
    fn name(&self) -> &'static str;
    /// `Some` only when this source installed `exe`.
    fn probe(&self, exe: &Path, paths: &UserPaths) -> Result<Option<InstallSource>, InstallError>;
}

/// The binary after an update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatedBinary {
    pub version: String,
    /// False when the source had nothing newer, so the binary was left as it was.
    pub changed: bool,
}

/// Replaces the binary for one kind of install source.
pub trait SourceUpdater: Send + Sync {
    fn handles(&self, step: &BinaryStep) -> bool;
    /// The state schema of the binary `step` would install, when it can be known before
    /// installing it.
    fn new_state_schema(&self, step: &BinaryStep) -> Result<Option<u32>, InstallError>;
    fn update(&self, step: &BinaryStep) -> Result<UpdatedBinary, InstallError>;
}

/// An install or update step failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallError {
    NotFound(String),
    /// An external tool failed.
    Tool {
        tool: String,
        message: String,
    },
    Io(String),
    /// Output or a file could not be understood.
    Parse(String),
}

impl InstallError {
    /// The external tool `tool` failed with `message`.
    pub fn tool(tool: &str, message: String) -> Self {
        Self::Tool {
            tool: tool.to_owned(),
            message,
        }
    }
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::Io(m) | Self::Parse(m) => f.write_str(m),
            Self::Tool { tool, message } => write!(f, "{tool}: {message}"),
        }
    }
}

impl std::error::Error for InstallError {}
