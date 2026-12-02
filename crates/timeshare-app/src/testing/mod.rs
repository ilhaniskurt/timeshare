//! Deterministic, thread-safe in-memory fakes for every port. Feature `testing`.

mod clock_ids;
mod config_git;
mod contract;
mod dev_runs;
mod env_files;
mod install;
mod lock;
mod logs;
mod ports_readiness;
mod process;
mod runtime;
mod sessions;
mod store_events;
mod telemetry;

pub use clock_ids::{FakeClock, FakeIds};
pub use config_git::{FakeConfig, FakeFingerprinter, FakeGit};
pub use contract::{
    dev_run_store_contract, log_parts_of_a_missing_log_are_empty, log_read_part_caps_at_one_mib,
    log_rotated_part_is_readable_after_rotation, state_store_contract,
};
pub use dev_runs::MemDevRuns;
pub use env_files::FakeEnvFiles;
pub use install::{
    FakeExe, FakeHarness, FakeProbe, FakeUpdater, HarnessCall, InstallWorld, RecordingObserver,
    install_world,
};
pub use lock::FakeLock;
pub use logs::FakeLogs;
pub use ports_readiness::{FakePortProbe, FakeReadiness};
pub use process::{FAKE_BOOT, FakeProcesses, FakeSpawner};
pub use runtime::FakeRuntime;
pub use sessions::FakeSessions;
pub use store_events::{MemEvents, MemStore};
pub use telemetry::{FakeResourceProbe, MemTelemetry};
pub use timeshare_domain::testing::{
    TestError, TestResult, dev_run, expect_err, instance, session,
};

use crate::deps::{Deps, Settings};
use crate::ports::process::ExitInfo;
use crate::ports::store::SupervisorRequest;
use crate::runtime::RuntimeRegistry;
use crate::telemetry::Telemetry;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::instance::{Instance, InstanceEvent, InstanceState};
use timeshare_domain::telemetry::Tallies;

fn lock_of<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn longest_prefix<'a, V>(map: &'a BTreeMap<PathBuf, V>, dir: &Path) -> Option<&'a V> {
    map.iter()
        .filter(|(prefix, _)| dir.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.components().count())
        .map(|(_, v)| v)
}

/// A full set of fakes. `deps()` hands out `Deps` that share them.
pub struct World {
    clock: Arc<FakeClock>,
    ids: Arc<FakeIds>,
    config: Arc<FakeConfig>,
    git: Arc<FakeGit>,
    fingerprinter: Arc<FakeFingerprinter>,
    store: Arc<MemStore>,
    dev_runs: Arc<MemDevRuns>,
    env_files: Arc<FakeEnvFiles>,
    events: Arc<MemEvents>,
    lock: Arc<FakeLock>,
    spawner: Arc<FakeSpawner>,
    processes: Arc<FakeProcesses>,
    ports: Arc<FakePortProbe>,
    readiness: Arc<FakeReadiness>,
    logs: Arc<FakeLogs>,
    sessions: Arc<FakeSessions>,
    runtimes: Arc<RuntimeRegistry>,
    /// Always present, so tests can read its call counter even with telemetry off.
    resources: Arc<FakeResourceProbe>,
    /// `Some` once [`World::with_telemetry`] turns telemetry on.
    telemetry: Option<Arc<MemTelemetry>>,
    settings: Settings,
}

impl World {
    /// Fresh fakes, default settings, and a registry holding [`FakeRuntime`].
    pub fn new() -> Self {
        let processes = Arc::new(FakeProcesses::default());
        let clock = FakeClock::new();
        let mut runtimes = RuntimeRegistry::new();
        runtimes.register(Box::new(FakeRuntime));
        Self {
            logs: Arc::new(FakeLogs::new(clock.clone())),
            clock: Arc::new(clock),
            ids: Arc::default(),
            config: Arc::default(),
            git: Arc::default(),
            fingerprinter: Arc::default(),
            store: Arc::default(),
            dev_runs: Arc::default(),
            env_files: Arc::default(),
            events: Arc::default(),
            lock: Arc::default(),
            spawner: Arc::new(FakeSpawner::new(Arc::clone(&processes))),
            processes,
            ports: Arc::default(),
            readiness: Arc::default(),
            sessions: Arc::default(),
            runtimes: Arc::new(runtimes),
            resources: Arc::default(),
            telemetry: None,
            settings: Settings {
                platform: "test".into(),
                ..Settings::default()
            },
        }
    }

    /// The settings that [`World::deps`] hands out.
    pub fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }

    /// Turns telemetry on: `Deps.telemetry` records into [`MemTelemetry`].
    #[must_use]
    pub fn with_telemetry(mut self) -> Self {
        self.telemetry = Some(Arc::default());
        self
    }

    /// Everything recorded so far; empty while telemetry is off.
    pub fn telemetry(&self) -> Tallies {
        self.telemetry.as_ref().map_or_default(|t| t.snapshot())
    }

    /// `Deps` backed by this world's fakes.
    pub fn deps(&self) -> Deps {
        Deps {
            clock: Arc::<FakeClock>::clone(&self.clock),
            ids: Arc::<FakeIds>::clone(&self.ids),
            config: Arc::<FakeConfig>::clone(&self.config),
            git: Arc::<FakeGit>::clone(&self.git),
            fingerprinter: Arc::<FakeFingerprinter>::clone(&self.fingerprinter),
            store: Arc::<MemStore>::clone(&self.store),
            dev_runs: Arc::<MemDevRuns>::clone(&self.dev_runs),
            env_files: Arc::<FakeEnvFiles>::clone(&self.env_files),
            events: Arc::<MemEvents>::clone(&self.events),
            lock: Arc::<FakeLock>::clone(&self.lock),
            spawner: Arc::<FakeSpawner>::clone(&self.spawner),
            signaller: Arc::<FakeProcesses>::clone(&self.processes),
            identity: Arc::<FakeProcesses>::clone(&self.processes),
            ports: Arc::<FakePortProbe>::clone(&self.ports),
            readiness: Arc::<FakeReadiness>::clone(&self.readiness),
            logs: Arc::<FakeLogs>::clone(&self.logs),
            sessions: Arc::<FakeSessions>::clone(&self.sessions),
            runtimes: Arc::clone(&self.runtimes),
            telemetry: self.telemetry.as_ref().map(|t| Telemetry {
                store: Arc::<MemTelemetry>::clone(t),
                probe: Arc::<FakeResourceProbe>::clone(&self.resources),
            }),
            settings: self.settings.clone(),
        }
    }

    /// Ends a spawned child; see [`FakeProcesses::exit_child`].
    pub fn exit_child(&self, pid: u32, info: ExitInfo) {
        self.processes.exit_child(pid, info);
    }

    pub fn clock(&self) -> &FakeClock {
        &self.clock
    }
    pub fn config(&self) -> &FakeConfig {
        &self.config
    }
    pub fn git(&self) -> &FakeGit {
        &self.git
    }
    pub fn fingerprinter(&self) -> &FakeFingerprinter {
        &self.fingerprinter
    }
    pub fn store(&self) -> &MemStore {
        &self.store
    }
    pub fn dev_runs(&self) -> &MemDevRuns {
        &self.dev_runs
    }
    pub fn env_files(&self) -> &FakeEnvFiles {
        &self.env_files
    }
    pub fn events(&self) -> &MemEvents {
        &self.events
    }
    pub fn lock(&self) -> &FakeLock {
        &self.lock
    }
    pub fn spawner(&self) -> &FakeSpawner {
        &self.spawner
    }
    pub fn processes(&self) -> &FakeProcesses {
        &self.processes
    }
    pub fn ports(&self) -> &FakePortProbe {
        &self.ports
    }
    pub fn readiness(&self) -> &FakeReadiness {
        &self.readiness
    }
    pub fn logs(&self) -> &FakeLogs {
        &self.logs
    }
    pub fn sessions(&self) -> &FakeSessions {
        &self.sessions
    }
    pub fn resources(&self) -> &FakeResourceProbe {
        &self.resources
    }

    /// The stored instance `id`; a test error when the store has none.
    #[track_caller]
    pub fn stored(&self, id: &InstanceId) -> TestResult<Instance> {
        use crate::ports::store::StateStore;
        Ok(self.store.instance(id)?.ok_or("no instance is stored")?)
    }

    /// The kinds of the events on `id`, oldest first.
    pub fn event_kinds(&self, id: &InstanceId) -> Vec<EventKind> {
        self.events
            .all()
            .into_iter()
            .filter(|event| &event.instance == id)
            .map(|event| event.kind)
            .collect()
    }

    /// Plays the supervisor of `inst` on a new thread: takes its request under the project
    /// lock, applies `events` to the stored instance and stores it. Sleeps are held until
    /// the thread ends.
    pub fn restart_on_request(
        &self,
        inst: &Instance,
        events: Vec<InstanceEvent>,
    ) -> PlayedSupervisor {
        self.clock.hold_sleeps();
        let deps = self.deps();
        let clock = Arc::clone(&self.clock);
        let project = inst.key.project.clone();
        let id = inst.id.clone();
        PlayedSupervisor(std::thread::spawn(move || {
            let taken = await_request(&deps, &project, &id, &events);
            clock.release_sleeps();
            taken
        }))
    }
}

/// The supervisor thread of [`World::restart_on_request`].
pub struct PlayedSupervisor(JoinHandle<TestResult<TakenRequest>>);

impl PlayedSupervisor {
    /// Waits for the thread; gives what it found, or why it failed.
    #[track_caller]
    pub fn join(self) -> TestResult<TakenRequest> {
        self.0
            .join()
            .map_err(|_| "the supervisor thread panicked")?
    }
}

/// What the supervisor of [`World::restart_on_request`] found.
#[derive(Debug)]
pub struct TakenRequest {
    pub request: SupervisorRequest,
    /// The state of the instance when the request was taken, before the events.
    pub state: InstanceState,
}

/// What the callbacks of a fake did. A callback returns `()`, so it runs its fallible work
/// through [`CallbackLog::record`] and the test ends with [`CallbackLog::check`].
#[derive(Clone, Default)]
pub struct CallbackLog(Arc<Mutex<Vec<TestError>>>);

impl CallbackLog {
    /// Runs `work` and keeps its error.
    pub fn record(&self, work: impl FnOnce() -> TestResult) {
        if let Err(error) = work() {
            lock_of(&self.0).push(error);
        }
    }

    /// The first error a callback recorded.
    pub fn check(&self) -> TestResult {
        let first = lock_of(&self.0).drain(..).next();
        first.map_or(Ok(()), Err)
    }
}

fn await_request(
    deps: &Deps,
    project: &ProjectId,
    id: &InstanceId,
    events: &[InstanceEvent],
) -> TestResult<TakenRequest> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() <= deadline {
        if let Some(taken) = take_and_apply(deps, project, id, events)? {
            return Ok(taken);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Err(format!("no supervisor request for {}", id.0).into())
}

fn take_and_apply(
    deps: &Deps,
    project: &ProjectId,
    id: &InstanceId,
    events: &[InstanceEvent],
) -> TestResult<Option<TakenRequest>> {
    let _lock = deps.lock.project(project)?;
    let Some(request) = deps.store.take_request(id)? else {
        return Ok(None);
    };
    let mut inst = deps
        .store
        .instance(id)?
        .ok_or("the instance of the request is not stored")?;
    let state = inst.state;
    let now = deps.clock.now();
    for event in events {
        inst.apply(event.clone(), now)?;
    }
    deps.store.put_instance(&inst)?;
    Ok(Some(TakenRequest { request, state }))
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}
