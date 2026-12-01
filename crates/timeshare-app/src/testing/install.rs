use super::{FakeGit, lock_of};
use crate::deps::InstallDeps;
use crate::ports::harness::{Harness, HarnessRegistry};
use crate::ports::install::{
    CurrentExe, Files, InstallError, InstallObserver, InstallPhase, InstallProbe, InstallProgress,
    SourceUpdater, UpdatedBinary, UserPaths,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use timeshare_domain::install::{
    BinaryStep, BuildInfo, BuildKind, HarnessStatus, InstallSource, MarketplaceSource, PluginStep,
};

/// An observer that keeps every report, for tests.
pub struct RecordingObserver {
    watching: bool,
    seen: Mutex<Vec<InstallProgress>>,
}

impl RecordingObserver {
    /// An observer that watches.
    pub fn new() -> Self {
        Self {
            watching: true,
            seen: Mutex::default(),
        }
    }

    /// An observer that says nobody watches; it still keeps what it is sent.
    pub fn unwatched() -> Self {
        Self {
            watching: false,
            seen: Mutex::default(),
        }
    }

    /// Every report so far, in order.
    pub fn seen(&self) -> Vec<InstallProgress> {
        lock_of(&self.seen).clone()
    }

    /// The phase of every report so far, in order.
    pub fn phases(&self) -> Vec<InstallPhase> {
        lock_of(&self.seen).iter().map(|p| p.phase).collect()
    }
}

impl Default for RecordingObserver {
    fn default() -> Self {
        Self::new()
    }
}

impl InstallObserver for RecordingObserver {
    fn watching(&self) -> bool {
        self.watching
    }
    fn progress(&self, p: InstallProgress) {
        lock_of(&self.seen).push(p);
    }
}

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
    schema_progress: Mutex<Vec<InstallProgress>>,
    update_progress: Mutex<Vec<InstallProgress>>,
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
            schema_progress: Mutex::default(),
            update_progress: Mutex::default(),
        }
    }
}

impl FakeUpdater {
    /// What `new_state_schema` reports.
    pub fn set_schema_progress(&self, reports: Vec<InstallProgress>) {
        *lock_of(&self.schema_progress) = reports;
    }
    /// What `update` reports.
    pub fn set_update_progress(&self, reports: Vec<InstallProgress>) {
        *lock_of(&self.update_progress) = reports;
    }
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
        !matches!(
            step,
            BinaryStep::Skip | BinaryStep::Current | BinaryStep::Refuse(_)
        )
    }
    fn new_state_schema(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<Option<u32>, InstallError> {
        lock_of(&self.schema_calls).push(step.clone());
        emit(observer, &self.schema_progress);
        lock_of(&self.schema).clone()
    }
    fn update(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<UpdatedBinary, InstallError> {
        emit(observer, &self.update_progress);
        let hook = lock_of(&self.on_update).clone();
        if let Some(hook) = hook {
            hook();
        }
        lock_of(&self.steps).push(step.clone());
        lock_of(&self.result).clone()
    }
}

/// Sends `reports` to `observer`. Like the real adapters, a fake reports whether or not
/// anybody watches: `watching` only gates work that exists for the report alone.
fn emit(observer: &dyn InstallObserver, reports: &Mutex<Vec<InstallProgress>>) {
    for p in lock_of(reports).iter() {
        observer.progress(p.clone());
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
    current: Mutex<bool>,
    current_calls: Mutex<usize>,
}

impl FakeHarness {
    /// A harness that reports `NotInstalled`.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            status: Mutex::new(Ok(HarnessStatus::NotInstalled)),
            failure: Mutex::new(None),
            calls: Mutex::default(),
            current: Mutex::default(),
            current_calls: Mutex::default(),
        }
    }
    /// What `is_current` says of a directory source (false by default).
    pub fn set_current(&self, current: bool) {
        *lock_of(&self.current) = current;
    }
    /// How often `is_current` was asked.
    pub fn current_calls(&self) -> usize {
        *lock_of(&self.current_calls)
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

    /// Like the real harness, tells a watcher which command it runs: `name verb ...`.
    fn record(
        &self,
        call: HarnessCall,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        let line = match &call {
            HarnessCall::Install(m) => format!("{} install {}", self.name, describe(m)),
            HarnessCall::Finish => format!("{} finish", self.name),
            HarnessCall::Update(m, _) => format!("{} update {}", self.name, describe(m)),
            HarnessCall::Remove => format!("{} remove", self.name),
        };
        observer.progress(InstallProgress::new(InstallPhase::Plugin).detail(line));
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
    fn is_current(&self, m: &MarketplaceSource) -> bool {
        *lock_of(&self.current_calls) += 1;
        matches!(m, MarketplaceSource::Directory(_)) && *lock_of(&self.current)
    }
    fn install_commands(&self, m: &MarketplaceSource) -> Vec<Vec<String>> {
        vec![vec![self.name.to_owned(), "install".into(), describe(m)]]
    }
    fn install(
        &self,
        m: &MarketplaceSource,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        self.record(HarnessCall::Install(m.clone()), observer)
    }
    fn finish_commands(&self) -> Vec<Vec<String>> {
        vec![vec![self.name.to_owned(), "finish".into()]]
    }
    fn finish(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.record(HarnessCall::Finish, observer)
    }
    fn update(
        &self,
        m: &MarketplaceSource,
        step: &PluginStep,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        self.record(HarnessCall::Update(m.clone(), step.clone()), observer)
    }
    fn remove(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.record(HarnessCall::Remove, observer)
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
