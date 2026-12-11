//! Loads `timeshare.toml` (and `timeshare.local.toml` on top) into a `ProjectConfig`.

mod checks;
mod guard_facts;
mod node;
mod source;
mod validate;

pub use source::CONFIG_FILE;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use timeshare_app::config::ProjectConfig;
use timeshare_app::ports::config::{ConfigError, ConfigLoader, GuardConfig, LoadedConfig};
use timeshare_app::ports::git::{CheckoutInfo, GitError, GitInfo};
use timeshare_app::runtime::RuntimeRegistry;

#[cfg(test)]
pub(crate) use validate::{
    CAPABILITY_KEYS, COMMON_SERVICE_KEYS, PROFILE_KEYS, READY_KEYS, TOGGLE_KEYS, TOP_KEYS,
    VARIANT_KEYS, VARIANT_SERVICE_KEYS,
};

type Res<T> = Result<T, ConfigError>;

/// Reads `timeshare.toml` files, finding them from a directory upward.
pub struct TomlConfigLoader {
    git: Arc<dyn GitInfo>,
}

impl TomlConfigLoader {
    pub fn new(git: Arc<dyn GitInfo>) -> Self {
        Self { git }
    }

    /// The directory holding the nearest `timeshare.toml`, and the checkout it is in.
    /// Only "not a repository" means a non-git project; any other git failure is an error.
    fn locate(&self, cwd: &Path) -> Res<Option<(PathBuf, CheckoutInfo)>> {
        match self.git.checkout(cwd) {
            Ok(checkout) => Ok(walk_up(cwd, Some(&checkout.root)).map(|dir| (dir, checkout))),
            Err(GitError::NotARepo) => Ok(walk_up(cwd, None).map(|dir| {
                let checkout = CheckoutInfo {
                    root: dir.clone(),
                    common_dir: None,
                    is_primary: true,
                    branch: None,
                    head: None,
                    dirty: false,
                };
                (dir, checkout)
            })),
            Err(e) => Err(git_failed(&e)),
        }
    }
}

/// The first directory from `cwd` up to `stop_at` (inclusive) that holds a config file.
fn walk_up(cwd: &Path, stop_at: Option<&Path>) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        if dir.join(CONFIG_FILE).is_file() {
            return Some(dir.to_path_buf());
        }
        if Some(dir) == stop_at {
            return None;
        }
    }
    None
}

/// The checkout root is canonical, so the upward walk must start from a canonical path to
/// ever reach it.
fn canonical(cwd: &Path) -> PathBuf {
    std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

fn git_failed(e: &GitError) -> ConfigError {
    ConfigError {
        file: None,
        key: None,
        message: match e {
            // Already a full sentence that says what to do.
            GitError::NotInstalled(_) => e.to_string(),
            GitError::NotARepo | GitError::Failed(_) => format!("git failed: {e}"),
        },
    }
}

fn parse(root: &Path, registry: &RuntimeRegistry) -> Res<ProjectConfig> {
    let (merged, cx) = source::read(root)?;
    validate::build(&cx, &merged, root, registry)
}

impl ConfigLoader for TomlConfigLoader {
    fn load(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<LoadedConfig>, ConfigError> {
        let Some((root, checkout)) = self.locate(&canonical(cwd))? else {
            return Ok(None);
        };
        let config = parse(&root, registry)?;
        Ok(Some(LoadedConfig { config, checkout }))
    }

    fn load_for_guard(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<GuardConfig>, ConfigError> {
        let cwd = canonical(cwd);
        let stop_at = self.git.root(&cwd).map_err(|e| git_failed(&e))?;
        walk_up(&cwd, stop_at.as_deref())
            .map(|root| {
                let config = parse(&root, registry)?;
                Ok(GuardConfig {
                    facts: guard_facts::guard_facts(&config, registry),
                    config,
                })
            })
            .transpose()
    }
}
