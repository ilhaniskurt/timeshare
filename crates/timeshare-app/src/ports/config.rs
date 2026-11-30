use crate::config::ProjectConfig;
use crate::ports::git::CheckoutInfo;
use crate::runtime::RuntimeRegistry;
use std::fmt;
use std::path::{Path, PathBuf};

/// A project config and the checkout it was found in.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedConfig {
    pub config: ProjectConfig,
    pub checkout: CheckoutInfo,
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
    /// checkout root. The Bash guard uses it before every command.
    fn load_for_guard(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<ProjectConfig>, ConfigError> {
        Ok(self.load(cwd, registry)?.map(|l| l.config))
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
