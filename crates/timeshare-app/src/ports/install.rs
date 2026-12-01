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

/// The kind of work an install step is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallPhase {
    /// Looking at what is installed and what is new.
    Checking,
    /// Fetching sources or an index.
    Fetching,
    /// Compiling.
    Building,
    /// Downloading files.
    Downloading,
    /// Putting the new binary in place.
    Installing,
    /// Running a `claude plugin` command.
    Plugin,
    /// Stopping running instances.
    Stopping,
}

/// What an [`Amount`] counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Items,
    Bytes,
    /// `done` is a percentage, `total` is 100.
    Percent,
}

/// How far a phase has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Amount {
    pub done: u64,
    /// `None` when the total is not known.
    pub total: Option<u64>,
    pub unit: Unit,
}

impl Amount {
    pub fn items(done: u64, total: u64) -> Self {
        Self {
            done,
            total: Some(total),
            unit: Unit::Items,
        }
    }

    pub fn bytes(done: u64, total: Option<u64>) -> Self {
        Self {
            done,
            total,
            unit: Unit::Bytes,
        }
    }

    /// `percent` is clamped to 100.
    pub fn percent(percent: u64) -> Self {
        Self {
            done: percent.min(100),
            total: Some(100),
            unit: Unit::Percent,
        }
    }
}

/// One report of progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallProgress {
    pub phase: InstallPhase,
    pub amount: Option<Amount>,
    /// What the phase works on now: a crate, a file, a command line.
    pub detail: Option<String>,
}

impl InstallProgress {
    /// A phase with no amount and no detail.
    pub fn new(phase: InstallPhase) -> Self {
        Self {
            phase,
            amount: None,
            detail: None,
        }
    }

    #[must_use]
    pub fn amount(mut self, amount: Amount) -> Self {
        self.amount = Some(amount);
        self
    }

    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// Receives the progress of install work. Calls come from any thread, so an observer is
/// cheap and never blocks.
///
/// Work reports to `progress` whether or not anybody watches; `Unobserved` drops it.
pub trait InstallObserver: Send + Sync {
    /// False when nobody looks: the work then skips what exists for the report alone (a
    /// watcher thread, an extra environment, the streaming of a tool's output).
    fn watching(&self) -> bool;
    fn progress(&self, p: InstallProgress);
}

/// The observer that nobody looks at.
pub struct Unobserved;

impl InstallObserver for Unobserved {
    fn watching(&self) -> bool {
        false
    }
    fn progress(&self, _: InstallProgress) {}
}

/// Replaces the binary for one kind of install source.
pub trait SourceUpdater: Send + Sync {
    fn handles(&self, step: &BinaryStep) -> bool;
    /// The state schema of the binary `step` would install, when it can be known before
    /// installing it.
    fn new_state_schema(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<Option<u32>, InstallError>;
    fn update(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<UpdatedBinary, InstallError>;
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
