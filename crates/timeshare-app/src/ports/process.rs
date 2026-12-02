use crate::runtime::{ChildStdin, StopSignal};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::process::{ProbeResult, ProcessIdentity};

/// A launch with every template rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLaunch {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub stdin: ChildStdin,
}

/// A spawned service child, leader of its own process group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildHandle {
    pub identity: ProcessIdentity,
    pub pgid: u32,
}

/// How a child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// What the child's own process used; `None` when the spawner cannot tell.
    pub usage: Option<ExitUsage>,
}

/// CPU time and peak memory of one child that has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitUsage {
    pub cpu_ms: u64,
    pub max_rss_bytes: u64,
}

/// Starts supervisors and service children.
pub trait ProcessSpawner: Send + Sync {
    fn spawn_supervisor(&self, id: &InstanceId) -> Result<ProcessIdentity, SpawnError>;
    /// Starts the detached starter of the dev run `id`. It writes its own identity into the
    /// record; the returned identity lets the caller tell that it died before that.
    fn spawn_dev_run(
        &self,
        project: &ProjectId,
        id: &DevRunId,
    ) -> Result<ProcessIdentity, SpawnError>;
    fn spawn_child(&self, l: &ResolvedLaunch, log: &Path) -> Result<ChildHandle, SpawnError>;
    /// Blocks until the child exits.
    fn wait_child(&self, c: &ChildHandle) -> Result<ExitInfo, SpawnError>;
    fn become_subreaper(&self) -> Result<(), SpawnError>;
    /// Reaps exited adopted descendants and returns their pids.
    ///
    /// Run it only on the supervisor's driver thread, and never while a
    /// `std::process::Command` (git, fingerprinting) runs: it can reap that child too.
    fn reap_adopted(&self) -> Vec<u32>;
}

/// Sends signals. Every method re-probes the identity first and refuses unless it is `Same`.
pub trait ProcessSignaller: Send + Sync {
    /// Sends `sig` to the group: the first step of the stop sequence.
    fn terminate_group(&self, c: &ChildHandle, sig: StopSignal) -> Result<(), SignalError>;
    fn kill_group(&self, c: &ChildHandle) -> Result<(), SignalError>;
    fn group_empty(&self, pgid: u32) -> bool;
    /// SIGKILLs every proven child of this process except the main child.
    ///
    /// Run it only on the supervisor's driver thread, and never while a
    /// `std::process::Command` (git, fingerprinting) runs: it can kill that child too.
    fn kill_adopted(&self) -> Result<(), SignalError>;
    fn notify_supervisor(&self, s: &ProcessIdentity) -> Result<(), SignalError>;
    /// Sends SIGTERM to the supervisor `s`, which treats it as a full stop and deletes its own
    /// record. For an instance that an older build runs: its record cannot get a request.
    /// `Unproven` and no signal when `s` is not proven, as for `notify_supervisor`.
    fn terminate_supervisor(&self, s: &ProcessIdentity) -> Result<(), SignalError>;
}

/// Checks whether a recorded process is still the same process.
pub trait ProcessIdentityProbe: Send + Sync {
    fn probe(&self, id: &ProcessIdentity) -> ProbeResult;
    fn current(&self, pid: u32) -> Option<ProcessIdentity>;
    /// The identity of this process.
    fn own(&self) -> Option<ProcessIdentity> {
        self.current(std::process::id())
    }
}

/// A process could not be started or waited for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnError {
    Io(String),
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SpawnError {}

/// A signal was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalError {
    Io(String),
    /// The target's identity was not proven the same, so nothing was sent.
    Unproven,
}

impl fmt::Display for SignalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => f.write_str(m),
            Self::Unproven => f.write_str("process identity not proven; no signal sent"),
        }
    }
}

impl std::error::Error for SignalError {}
