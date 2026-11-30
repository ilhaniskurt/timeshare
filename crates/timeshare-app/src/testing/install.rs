use super::{FakeGit, lock_of};
use crate::deps::InstallDeps;
use crate::ports::harness::{Harness, HarnessRegistry};
use crate::ports::install::{
    CurrentExe, Files, InstallError, InstallProbe, SourceUpdater, UpdatedBinary, UserPaths,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use timeshare_domain::install::{
    BinaryStep, BuildInfo, BuildKind, HarnessStatus, InstallSource, MarketplaceSource, PluginStep,
};

/// A fixed binary path.
pub struct FakeExe(pub PathBuf);

impl CurrentExe for FakeExe {
    fn path(&self) -> Result<PathBuf, InstallError> {
        Ok(self.0.clone())
    }
}

/// A set of paths that are files.
#[derive(Default)]
pub(super) struct FakeFiles(Mutex<BTreeSet<PathBuf>>);

impl Files for FakeFiles {
    fn is_file(&self, path: &Path) -> bool {
        lock_of(&self.0).contains(path)
    }
}

/// A probe with a fixed answer.
pub struct FakeProbe {
    name: &'static str,
    result: Result<Option<InstallSource>, InstallError>,
}

impl FakeProbe {
    pub fn new(name: &'static str, result: Result<Option<InstallSource>, InstallError>) -> Self {
        Self { name, result }
    }
}

impl InstallProbe for FakeProbe {
    fn name(&self) -> &'static str {
        self.name
    }
    fn probe(&self, _: &Path, _: &UserPaths) -> Result<Option<InstallSource>, InstallError> {
        self.result.clone()
    }
}

/// Handles every step that changes the binary, and records the steps it ran.
pub struct FakeUpdater {
    schema: Mutex<Result<Option<u32>, InstallError>>,
    result: Mutex<Result<UpdatedBinary, InstallError>>,
    steps: Mutex<Vec<BinaryStep>>,
    schema_calls: Mutex<Vec<BinaryStep>>,
    on_update: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for FakeUpdater {
    fn default() -> Self {
        Self {
            schema: Mutex::new(Ok(None)),
            result: Mutex::new(Ok(UpdatedBinary {
                version: "0.2.0".into(),
                changed: true,
            })),
            steps: Mutex::default(),
            schema_calls: Mutex::default(),
            on_update: Mutex::default(),
        }
    }
}

impl FakeUpdater {
    pub fn set_schema(&self, schema: Result<Option<u32>, InstallError>) {
        *lock_of(&self.schema) = schema;
    }
    pub fn set_result(&self, result: Result<UpdatedBinary, InstallError>) {
        *lock_of(&self.result) = result;
    }
    /// Runs `f` at the start of every `update`, before it records the step.
    pub fn on_update(&self, f: Box<dyn Fn() + Send + Sync>) {
        *lock_of(&self.on_update) = Some(Arc::from(f));
    }
    /// The steps `new_state_schema` was asked about, in order.
    pub fn schema_calls(&self) -> Vec<BinaryStep> {
        lock_of(&self.schema_calls).clone()
    }
    /// The steps `update` ran, in order.
    pub fn steps(&self) -> Vec<BinaryStep> {
        lock_of(&self.steps).clone()
    }
}

impl SourceUpdater for FakeUpdater {
    fn handles(&self, step: &BinaryStep) -> bool {
        !matches!(step, BinaryStep::Skip | BinaryStep::Refuse(_))
    }
    fn new_state_schema(&self, step: &BinaryStep) -> Result<Option<u32>, InstallError> {
        lock_of(&self.schema_calls).push(step.clone());
        lock_of(&self.schema).clone()
    }
    fn update(&self, step: &BinaryStep) -> Result<UpdatedBinary, InstallError> {
        let hook = lock_of(&self.on_update).clone();
        if let Some(hook) = hook {
            hook();
        }
        lock_of(&self.steps).push(step.clone());
        lock_of(&self.result).clone()
    }
}

/// A call a [`FakeHarness`] received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessCall {
    Install(MarketplaceSource),
    Finish,
    Update(MarketplaceSource, PluginStep),
    Remove,
}

/// A harness with a settable status and failure that records its calls.
pub struct FakeHarness {
    name: &'static str,
    status: Mutex<Result<HarnessStatus, InstallError>>,
    failure: Mutex<Option<InstallError>>,
    calls: Mutex<Vec<HarnessCall>>,
}

impl FakeHarness {
    /// A harness that reports `NotInstalled`.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            status: Mutex::new(Ok(HarnessStatus::NotInstalled)),
            failure: Mutex::new(None),
            calls: Mutex::default(),
        }
    }
    pub fn set_status(&self, status: Result<HarnessStatus, InstallError>) {
        *lock_of(&self.status) = status;
    }
    /// `install`, `update` and `remove` fail with `e` (still recorded), or succeed again
    /// with `None`.
    pub fn set_failure(&self, e: Option<InstallError>) {
        *lock_of(&self.failure) = e;
    }
    pub fn calls(&self) -> Vec<HarnessCall> {
        lock_of(&self.calls).clone()
    }

    fn record(&self, call: HarnessCall) -> Result<(), InstallError> {
        lock_of(&self.calls).push(call);
        let failure = lock_of(&self.failure).clone();
        failure.map_or(Ok(()), Err)
    }
}

fn describe(m: &MarketplaceSource) -> String {
    match m {
        MarketplaceSource::Directory(p) => p.display().to_string(),
        MarketplaceSource::GitHub { repo, git_ref } => match git_ref {
            Some(r) => format!("{repo}@{r}"),
            None => repo.clone(),
        },
    }
}

impl Harness for FakeHarness {
    fn name(&self) -> &'static str {
        self.name
    }
    fn status(&self) -> Result<HarnessStatus, InstallError> {
        lock_of(&self.status).clone()
    }
    fn install_commands(&self, m: &MarketplaceSource) -> Vec<Vec<String>> {
        vec![vec![self.name.to_owned(), "install".into(), describe(m)]]
    }
    fn install(&self, m: &MarketplaceSource) -> Result<(), InstallError> {
        self.record(HarnessCall::Install(m.clone()))
    }
    fn finish_commands(&self) -> Vec<Vec<String>> {
        vec![vec![self.name.to_owned(), "finish".into()]]
    }
    fn finish(&self) -> Result<(), InstallError> {
        self.record(HarnessCall::Finish)
    }
    fn update(&self, m: &MarketplaceSource, step: &PluginStep) -> Result<(), InstallError> {
        self.record(HarnessCall::Update(m.clone(), step.clone()))
    }
    fn remove(&self) -> Result<(), InstallError> {
        self.record(HarnessCall::Remove)
    }
}

/// Fakes for the install and update use cases. `deps()` hands out `InstallDeps` that
/// share them.
pub struct InstallWorld {
    probes: Mutex<Vec<Arc<FakeProbe>>>,
    updater: Arc<FakeUpdater>,
    harness: Arc<FakeHarness>,
    git: Arc<FakeGit>,
    files: Arc<FakeFiles>,
    pub exe: PathBuf,
    pub paths: UserPaths,
    pub build: BuildInfo,
    pub github_repo: String,
    pub state_schema: u32,
}

/// A fresh [`InstallWorld`]: a local build at `/home/u/.cargo/bin/timeshare`, no probes,
/// and one harness named `claude` that is not installed.
pub fn install_world() -> InstallWorld {
    InstallWorld {
        exe: "/home/u/.cargo/bin/timeshare".into(),
        paths: UserPaths {
            home: "/home/u".into(),
            cargo_home: "/home/u/.cargo".into(),
            config_dir: "/home/u/.config".into(),
            state_home: "/home/u/.local/state".into(),
        },
        probes: Mutex::default(),
        updater: Arc::default(),
        harness: Arc::new(FakeHarness::new("claude")),
        git: Arc::default(),
        files: Arc::default(),
        build: BuildInfo {
            version: "0.1.0".into(),
            kind: BuildKind::Local,
            sha: Some("abc1234".into()),
            dirty: false,
        },
        github_repo: "owner/timeshare".into(),
        state_schema: 1,
    }
}

impl InstallWorld {
    /// `InstallDeps` backed by this world's fakes.
    pub fn deps(&self) -> InstallDeps {
        let mut harnesses = HarnessRegistry::new();
        harnesses.register(Arc::<FakeHarness>::clone(&self.harness));
        InstallDeps {
            build: self.build.clone(),
            exe: Arc::new(FakeExe(self.exe.clone())),
            paths: self.paths.clone(),
            probes: lock_of(&self.probes)
                .iter()
                .map(|p| -> Arc<dyn InstallProbe> { Arc::<FakeProbe>::clone(p) })
                .collect(),
            updaters: vec![Arc::<FakeUpdater>::clone(&self.updater)],
            harnesses: Arc::new(harnesses),
            git: Arc::<FakeGit>::clone(&self.git),
            files: Arc::<FakeFiles>::clone(&self.files),
            github_repo: self.github_repo.clone(),
            state_schema: self.state_schema,
        }
    }

    /// From now on, `path` is a file.
    pub fn add_file(&self, path: impl Into<PathBuf>) {
        lock_of(&self.files.0).insert(path.into());
    }

    /// Adds a probe, which later `deps()` calls include.
    pub fn add_probe(
        &self,
        name: &'static str,
        result: Result<Option<InstallSource>, InstallError>,
    ) {
        lock_of(&self.probes).push(Arc::new(FakeProbe::new(name, result)));
    }

    pub fn updater(&self) -> &FakeUpdater {
        &self.updater
    }
    pub fn harness(&self) -> &FakeHarness {
        &self.harness
    }
    pub fn git(&self) -> &FakeGit {
        &self.git
    }
}
