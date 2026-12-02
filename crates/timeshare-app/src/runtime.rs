//! The runtime adapter trait and the registry of adapters.

use crate::config::ServiceConfig;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_domain::fingerprint::ReloadMode;
use timeshare_domain::guard::LaunchSignature;
use timeshare_domain::ids::ServiceName;

/// Knows how to launch one kind of service (dotnet, npm, ...).
pub trait RuntimeAdapter: Send + Sync {
    /// The `runtime` value in the config that selects this adapter.
    fn name(&self) -> &'static str;
    /// JSON Schema of the runtime-specific keys.
    fn entry_schema(&self) -> serde_json::Value;
    /// How to launch `svc`; argv and env are still templated.
    /// Adapters ignore `svc.ready`. The use case applies `ReadyOverride`.
    fn plan(&self, svc: &ServiceConfig, root: &Path) -> Result<LaunchPlan, RuntimeError>;
    /// Commands that launch `svc` outside timeshare. `facts` come from the project's files.
    fn launch_signatures(
        &self,
        svc: &ServiceConfig,
        root: &Path,
        facts: &GuardFacts,
    ) -> Vec<LaunchSignature>;
    /// The script of a JSON file that holds the launch command of `svc`, for the guard.
    /// Most runtimes have none.
    fn script_source(&self, _svc: &ServiceConfig, _root: &Path) -> Option<ScriptSource> {
        None
    }
    /// Input globs used when the config names none.
    fn default_inputs(&self, svc: &ServiceConfig, root: &Path) -> Vec<String>;
}

/// What the guard learns from the project's files about one service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GuardFacts {
    /// The text of the script that a [`ScriptSource`] names, when it could be read.
    pub script_body: Option<String>,
}

/// The script `script` in the `scripts` object of the JSON file `file`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptSource {
    pub file: PathBuf,
    pub script: String,
}

/// A templated launch: argv and env still hold `{port}` and friends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub reload: ReloadMode,
    pub ready: ReadySpec,
    /// Log patterns that mean the port was taken: literal text in which `\d+` matches digits.
    pub port_conflict_patterns: Vec<String>,
    /// The first signal of the stop sequence; SIGKILL follows after the grace.
    pub stop_signal: StopSignal,
    pub stdin: ChildStdin,
}

/// What a service child reads as stdin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChildStdin {
    #[default]
    Null,
    /// A pseudo-terminal that no process has as its controlling terminal. For a tool that
    /// handles SIGINT only when stdin is a terminal.
    Terminal,
}

/// The signal that asks a service's process group to stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StopSignal {
    #[default]
    Term,
    Int,
}

/// What counts as an answer from the service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadyCheck {
    Http { path: String, insecure_tls: bool },
    Tcp,
}

/// The readiness check and how long to wait for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadySpec {
    pub check: ReadyCheck,
    pub timeout: Duration,
}

/// A runtime could not plan a launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    /// `key` is the entry key that the message is about, when there is one.
    Invalid {
        service: ServiceName,
        key: Option<String>,
        message: String,
    },
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid {
                service, message, ..
            } => write!(f, "services.{}: {message}", service.0),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// Runtime adapters by name.
#[derive(Default)]
pub struct RuntimeRegistry {
    adapters: BTreeMap<&'static str, Box<dyn RuntimeAdapter>>,
}

impl RuntimeRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `a`, replacing any adapter with the same name.
    pub fn register(&mut self, a: Box<dyn RuntimeAdapter>) {
        self.adapters.insert(a.name(), a);
    }

    /// The adapter called `name`.
    pub fn get(&self, name: &str) -> Option<&dyn RuntimeAdapter> {
        self.adapters.get(name).map(AsRef::as_ref)
    }

    /// All adapter names, sorted.
    pub fn names(&self) -> Vec<&'static str> {
        self.adapters.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Stub(&'static str, &'static str);

    impl RuntimeAdapter for Stub {
        fn name(&self) -> &'static str {
            self.0
        }
        fn entry_schema(&self) -> serde_json::Value {
            serde_json::Value::String(self.1.into())
        }
        fn plan(&self, _: &ServiceConfig, _: &Path) -> Result<LaunchPlan, RuntimeError> {
            Err(RuntimeError::Invalid {
                service: ServiceName("api".into()),
                key: None,
                message: self.1.into(),
            })
        }
        fn launch_signatures(
            &self,
            _: &ServiceConfig,
            _: &Path,
            _: &GuardFacts,
        ) -> Vec<LaunchSignature> {
            Vec::new()
        }
        fn default_inputs(&self, _: &ServiceConfig, _: &Path) -> Vec<String> {
            Vec::new()
        }
    }

    #[test]
    fn runtime_registry_lookup_and_names_sorted() {
        let mut reg = RuntimeRegistry::new();
        reg.register(Box::new(Stub("npm", "v1")));
        reg.register(Box::new(Stub("dotnet", "v1")));
        reg.register(Box::new(Stub("npm", "v2")));

        assert_eq!(reg.names(), vec!["dotnet", "npm"]);
        assert_eq!(
            reg.get("npm").map(RuntimeAdapter::entry_schema),
            Some(serde_json::Value::String("v2".into()))
        );
        assert!(reg.get("cargo").is_none());
    }
}
