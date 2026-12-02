use crate::config::ProjectConfig;
use crate::ports::git::CheckoutInfo;
use crate::runtime::{GuardFacts, RuntimeRegistry};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use timeshare_domain::ids::ServiceName;

/// A project config and the checkout it was found in.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedConfig {
    pub config: ProjectConfig,
    pub checkout: CheckoutInfo,
}

/// What the Bash guard needs: the project config and the facts that the project's files
/// give about each service.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardConfig {
    pub config: ProjectConfig,
    /// A service without an entry has no facts.
    pub facts: BTreeMap<ServiceName, GuardFacts>,
}

/// Finds and parses the project config for a directory.
pub trait ConfigLoader: Send + Sync {
    /// `Ok(None)` when no config covers `cwd`.
    fn load(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<LoadedConfig>, ConfigError>;

    /// Like [`ConfigLoader::load`], without the checkout details, so that it needs only the
    /// checkout root, and with the facts of the guard. The Bash guard uses it before every
    /// command: it runs no git and no process.
    fn load_for_guard(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<GuardConfig>, ConfigError> {
        Ok(self.load(cwd, registry)?.map(|l| GuardConfig {
            config: l.config,
            facts: BTreeMap::new(),
        }))
    }
}

/// The config is missing a value or has a wrong one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    pub file: Option<PathBuf>,
    pub key: Option<String>,
    pub message: String,
}

impl ConfigError {
    /// An error that names no file or key.
    pub fn message(message: String) -> Self {
        Self {
            file: None,
            key: None,
            message,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{}: ", file.display())?;
        }
        if let Some(key) = &self.key {
            write!(f, "{key}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}
