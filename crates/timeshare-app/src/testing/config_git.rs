use super::{lock_of, longest_prefix};
use crate::ports::config::{ConfigError, ConfigLoader, GuardConfig, LoadedConfig};
use crate::ports::fingerprint::{FingerprintError, Fingerprinter, InputSpec};
use crate::ports::git::{CheckoutInfo, GitError, GitInfo};
use crate::runtime::{GuardFacts, RuntimeRegistry};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::ServiceName;

/// Configs keyed by directory prefix; the longest matching prefix wins.
#[derive(Default)]
pub struct FakeConfig {
    configs: Mutex<BTreeMap<PathBuf, Result<LoadedConfig, ConfigError>>>,
    facts: Mutex<BTreeMap<ServiceName, GuardFacts>>,
}

impl FakeConfig {
    /// The guard gets `facts` for `service` from `load_for_guard`.
    pub fn set_guard_facts(&self, service: &str, facts: GuardFacts) {
        lock_of(&self.facts).insert(ServiceName(service.into()), facts);
    }

    pub fn set(&self, cwd_prefix: impl Into<PathBuf>, cfg: LoadedConfig) {
        lock_of(&self.configs).insert(cwd_prefix.into(), Ok(cfg));
    }
    /// Loading under `cwd_prefix` fails with `e`.
    pub fn set_error(&self, cwd_prefix: impl Into<PathBuf>, e: ConfigError) {
        lock_of(&self.configs).insert(cwd_prefix.into(), Err(e));
    }
}

impl ConfigLoader for FakeConfig {
    fn load(&self, cwd: &Path, _: &RuntimeRegistry) -> Result<Option<LoadedConfig>, ConfigError> {
        longest_prefix(&lock_of(&self.configs), cwd)
            .cloned()
            .transpose()
    }

    fn load_for_guard(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<GuardConfig>, ConfigError> {
        Ok(self.load(cwd, registry)?.map(|loaded| GuardConfig {
            config: loaded.config,
            facts: lock_of(&self.facts).clone(),
        }))
    }
}

/// Checkouts keyed by directory prefix; the longest matching prefix wins.
#[derive(Default)]
pub struct FakeGit(Mutex<BTreeMap<PathBuf, Result<CheckoutInfo, GitError>>>);

impl FakeGit {
    pub fn set(&self, dir: impl Into<PathBuf>, info: CheckoutInfo) {
        lock_of(&self.0).insert(dir.into(), Ok(info));
    }
    /// Reading a checkout under `dir` fails with `e`, as for a directory that is gone.
    pub fn set_error(&self, dir: impl Into<PathBuf>, e: GitError) {
        lock_of(&self.0).insert(dir.into(), Err(e));
    }
}

impl GitInfo for FakeGit {
    fn checkout(&self, dir: &Path) -> Result<CheckoutInfo, GitError> {
        longest_prefix(&lock_of(&self.0), dir)
            .cloned()
            .unwrap_or(Err(GitError::NotARepo))
    }
    fn root(&self, dir: &Path) -> Result<Option<PathBuf>, GitError> {
        match self.checkout(dir) {
            Ok(c) => Ok(Some(c.root)),
            Err(GitError::NotARepo) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Runs at the start of each fingerprint call, with the checkout.
type FingerprintHook = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

/// Fingerprints by checkout. Unset checkouts get `"fp-<checkout>"` in `full` and group `other`.
#[derive(Default)]
pub struct FakeFingerprinter {
    prints: Mutex<BTreeMap<PathBuf, Fingerprint>>,
    failing: Mutex<BTreeSet<PathBuf>>,
    on_fingerprint: Mutex<Option<FingerprintHook>>,
}

impl FakeFingerprinter {
    pub fn set(&self, checkout: impl Into<PathBuf>, fp: Fingerprint) {
        lock_of(&self.prints).insert(checkout.into(), fp);
    }

    /// Runs `hook` at the start of every fingerprint call, so a test can change the state
    /// between a command's read and its lock.
    pub fn on_fingerprint(&self, hook: impl Fn(&Path) + Send + Sync + 'static) {
        *lock_of(&self.on_fingerprint) = Some(std::sync::Arc::new(hook));
    }

    /// From now on, fingerprinting `checkout` fails.
    pub fn fail(&self, checkout: impl Into<PathBuf>) {
        lock_of(&self.failing).insert(checkout.into());
    }
}

impl Fingerprinter for FakeFingerprinter {
    fn fingerprint(&self, checkout: &Path, _: &InputSpec) -> Result<Fingerprint, FingerprintError> {
        let hook = lock_of(&self.on_fingerprint).clone();
        if let Some(hook) = hook {
            hook(checkout);
        }
        if lock_of(&self.failing).contains(checkout) {
            return Err(FingerprintError::Io(format!(
                "cannot read {}",
                checkout.display()
            )));
        }
        Ok(lock_of(&self.prints)
            .get(checkout)
            .cloned()
            .unwrap_or_else(|| {
                let full = format!("fp-{}", checkout.display());
                Fingerprint {
                    groups: BTreeMap::from([("other".to_owned(), full.clone())]),
                    full,
                }
            }))
    }
}
