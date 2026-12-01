use crate::ports::install::{InstallError, InstallObserver};
use std::sync::Arc;
use timeshare_domain::install::{HarnessStatus, MarketplaceSource, PluginStep};

/// One agent harness the plugin can be installed into.
pub trait Harness: Send + Sync {
    fn name(&self) -> &'static str;
    fn status(&self) -> Result<HarnessStatus, InstallError>;
    /// Whether the installed plugin has the same files as its source `m`. False when that
    /// cannot be told, and for every source that is not a local directory.
    fn is_current(&self, m: &MarketplaceSource) -> bool;
    /// The commands `install` would run, one argv per command, for the confirmation prompt.
    fn install_commands(&self, m: &MarketplaceSource) -> Vec<Vec<String>>;
    fn install(
        &self,
        m: &MarketplaceSource,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError>;
    /// The commands `finish` would run: install the plugin from the marketplace already added.
    fn finish_commands(&self) -> Vec<Vec<String>>;
    /// Installs the plugin when its marketplace is already added.
    fn finish(&self, observer: &dyn InstallObserver) -> Result<(), InstallError>;
    fn update(
        &self,
        m: &MarketplaceSource,
        step: &PluginStep,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError>;
    /// Uninstalls the plugin when it is installed, then removes its marketplace.
    fn remove(&self, observer: &dyn InstallObserver) -> Result<(), InstallError>;
}

/// The harnesses `setup` and `update` know, in registration order.
#[derive(Default)]
pub struct HarnessRegistry {
    harnesses: Vec<Arc<dyn Harness>>,
}

impl HarnessRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, h: Arc<dyn Harness>) {
        self.harnesses.push(h);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Harness>> {
        self.harnesses.iter().find(|h| h.name() == name).cloned()
    }

    /// Every harness, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Harness>> {
        self.harnesses.iter()
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.harnesses.iter().map(|h| h.name()).collect()
    }
}
