//! Everything a use case needs, as trait objects.

use crate::ports::clock::Clock;
use crate::ports::config::ConfigLoader;
use crate::ports::dev_runs::DevRunStore;
use crate::ports::env_files::EnvFileSource;
use crate::ports::events::EventLog;
use crate::ports::fingerprint::Fingerprinter;
use crate::ports::git::GitInfo;
use crate::ports::harness::HarnessRegistry;
use crate::ports::ids::IdSource;
use crate::ports::install::{CurrentExe, Files, InstallProbe, SourceUpdater, UserPaths};
use crate::ports::lock::Lock;
use crate::ports::logs::LogSink;
use crate::ports::port_probe::PortProbe;
use crate::ports::process::{ProcessIdentityProbe, ProcessSignaller, ProcessSpawner};
use crate::ports::readiness::ReadinessProbe;
use crate::ports::session::SessionResolver;
use crate::ports::store::StateStore;
use crate::runtime::RuntimeRegistry;
use crate::telemetry::Telemetry;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::install::BuildInfo;
use timeshare_domain::session::LivenessPolicy;
use timeshare_domain::telemetry::Fact;
use timeshare_domain::time::Timestamp;

/// The ports and settings every use case takes.
#[derive(Clone)]
pub struct Deps {
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdSource>,
    pub config: Arc<dyn ConfigLoader>,
    pub git: Arc<dyn GitInfo>,
    pub fingerprinter: Arc<dyn Fingerprinter>,
    pub store: Arc<dyn StateStore>,
    pub dev_runs: Arc<dyn DevRunStore>,
    pub env_files: Arc<dyn EnvFileSource>,
    pub events: Arc<dyn EventLog>,
    pub lock: Arc<dyn Lock>,
    pub spawner: Arc<dyn ProcessSpawner>,
    pub signaller: Arc<dyn ProcessSignaller>,
    pub identity: Arc<dyn ProcessIdentityProbe>,
    pub ports: Arc<dyn PortProbe>,
    pub readiness: Arc<dyn ReadinessProbe>,
    pub logs: Arc<dyn LogSink>,
    pub sessions: Arc<dyn SessionResolver>,
    pub runtimes: Arc<RuntimeRegistry>,
    /// `None` when telemetry is off.
    pub telemetry: Option<Telemetry>,
    pub settings: Settings,
}

impl Deps {
    /// With telemetry on, records `facts` for `project` at the current time, with one
    /// store write.
    pub(crate) fn record(&self, project: &ProjectId, facts: &[Fact]) {
        self.record_at(project, facts, self.clock.now());
    }

    /// With telemetry on, records `facts` for `project` at `at`, with one store write.
    pub(crate) fn record_at(&self, project: &ProjectId, facts: &[Fact], at: Timestamp) {
        if let Some(t) = &self.telemetry {
            t.record_all(at, Some(project), facts);
        }
    }

    /// With telemetry on, records `facts` outside any project (they count globally) at
    /// the current time, with one store write. A store error is dropped.
    pub fn record_outside_project(&self, facts: &[Fact]) {
        if let Some(t) = &self.telemetry {
            t.record_all(self.clock.now(), None, facts);
        }
    }
}

/// What `setup` and `update` need.
#[derive(Clone)]
pub struct InstallDeps {
    pub build: BuildInfo,
    pub exe: Arc<dyn CurrentExe>,
    pub paths: UserPaths,
    pub probes: Vec<Arc<dyn InstallProbe>>,
    pub updaters: Vec<Arc<dyn SourceUpdater>>,
    pub harnesses: Arc<HarnessRegistry>,
    pub git: Arc<dyn GitInfo>,
    pub files: Arc<dyn Files>,
    /// `owner/repo` of the GitHub repository that holds the plugin marketplace.
    pub github_repo: String,
    /// The state schema version this binary writes.
    pub state_schema: u32,
}

/// Tunable limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub port_range: RangeInclusive<u16>,
    pub holder_check: Duration,
    pub stop_grace: Duration,
    pub liveness: LivenessPolicy,
    /// What `doctor` reports as the platform.
    pub platform: String,
    /// The user config file, named in the text shown when telemetry is off.
    pub user_config_path: PathBuf,
    /// Live instances across all projects; `None` is no limit.
    pub max_instances: Option<u32>,
    /// The linger of a service that sets none, for an instance that a human started.
    pub default_linger: Duration,
    /// The linger of an instance that an agent started and that sets none, and of a
    /// variant instance whose variant sets none.
    pub agent_linger: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port_range: 20000..=29999,
            holder_check: Duration::from_secs(15),
            stop_grace: Duration::from_secs(10),
            liveness: LivenessPolicy::default(),
            platform: "unknown".into(),
            user_config_path: PathBuf::new(),
            max_instances: None,
            default_linger: Duration::from_mins(10),
            agent_linger: Duration::from_mins(2),
        }
    }
}
