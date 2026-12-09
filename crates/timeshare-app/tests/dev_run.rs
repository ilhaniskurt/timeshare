#![cfg(feature = "testing")]
//! A detached `dev up`: begin, execute, follow, and cancel a dev run.

mod common;

use common::{
    MAIN, WT, answer, as_human, human_key, identity, name, project, running, svc,
    wait_for_lock_waiters, with_profile, world,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use timeshare_app::config::ServiceConfig;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::process::SpawnError;
use timeshare_app::ports::session::{
    CallerHint, CallerIdentity, IdSourceKind, IdentityError, SessionResolver,
};
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{
    self, CallbackLog, FakeClock, FakeLock, FakeSessions, TestResult, World, expect_err,
};
use timeshare_app::usecases::dev_run::{
    DevRun, ProfileView, begin_dev_run, cancel_dev_runs, execute_dev_run, follow_dev_run, profiles,
};
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_domain::dev_run::{
    DevRunEnd, DevRunFailure, DevRunId, DevRunLine, DevRunRecord, DevRunStep, DevRunVerb,
};
use timeshare_domain::ids::{InstanceId, InstanceKey, ProjectId, ServiceName, SessionId};
use timeshare_domain::instance::{InstanceEvent, InstanceState, ReadinessOutcome};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::time::Timestamp;

const STARTER_PID: u32 = 777;

/// A world whose caller is the human `you@pts/0`, and whose process is the starter.
fn human_world(services: &[ServiceConfig]) -> World {
    let world = world(services, &[]);
    as_human(&world);
    world.processes().set_own(identity(STARTER_PID));
    world.processes().add_live(identity(STARTER_PID));
    world
}

fn begin(world: &World, profile: Option<&str>) -> Result<DevRun, AppError> {
    begin_dev_run(
        &world.deps(),
        Path::new(MAIN),
        profile,
        &CallerHint::default(),
    )
}

fn failure_of(e: &AppError) -> DevRunFailure {
    DevRunFailure {
        code: e.code().into(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        text: format!("text of {e}"),
        hint_commands: e.hint_commands(),
    }
}

fn execute(world: &World, run: &DevRun) -> Result<(), AppError> {
    execute_dev_run(&world.deps(), &run.project, &run.id, &failure_of)
}

#[track_caller]
fn stored_run(world: &World, run: &DevRun) -> TestResult<DevRunRecord> {
    let found = world.deps().dev_runs.get(&run.project, &run.id)?;
    Ok(found.ok_or("the run has no record")?)
}

fn put_run(world: &World, id: &str, edit: impl FnOnce(&mut DevRunRecord)) -> TestResult<DevRunId> {
    let mut record = testing::dev_run(id, &project().0, world.deps().clock.now());
    record.checkout = PathBuf::from(MAIN);
    edit(&mut record);
    world.deps().dev_runs.put(&record)?;
    Ok(record.id)
}

fn step_words(record: &DevRunRecord) -> Vec<(String, &'static str)> {
    record
        .history
        .iter()
        .map(|line| {
            let word = match line.step {
                DevRunStep::Planned { .. } => "planned",
                DevRunStep::Waiting { .. } => "waiting",
                DevRunStep::Committed { .. } => "committed",
                DevRunStep::Ready { .. } => "ready",
            };
            (line.service.0.clone(), word)
        })
        .collect()
}

fn line(service: &str, step: DevRunStep) -> DevRunLine {
    DevRunLine {
        service: name(service),
        step,
    }
}

fn planned(service: &str) -> DevRunLine {
    line(service, DevRunStep::Planned { waits_for: vec![] })
}

fn committed(service: &str) -> DevRunLine {
    let step = DevRunStep::Committed {
        instance: InstanceId(format!("{service}-1")),
        url: "http://localhost:1".into(),
        branch: None,
        verb: DevRunVerb::Started,
        started_by: None,
    };
    line(service, step)
}

fn human_claim_count(world: &World) -> TestResult<usize> {
    let held = world
        .store()
        .instances()?
        .iter()
        .filter(|i| i.held_by(&human_key()))
        .count();
    Ok(held)
}

#[test]
fn begin_refused_in_agent_session_before_the_store() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    world.sessions().set_agent_session_detected(true);
    world.dev_runs().fail_next(StoreError::Io("boom".into()));

    assert_eq!(
        expect_err(begin(&world, None))?,
        AppError::AgentSession { instead: "up" }
    );

    // The failure is still queued: nothing read the store.
    assert!(world.deps().dev_runs.list_all().is_err());
    assert_eq!(world.spawner().dev_runs(), Vec::<DevRunId>::new());
    Ok(())
}

#[test]
fn begin_refused_for_an_agent_caller() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // The default caller is an agent whose environment the fake does not flag.
    assert_eq!(
        expect_err(begin(&world, None))?,
        AppError::AgentSession { instead: "up" }
    );
    assert_eq!(world.deps().dev_runs.list_all()?, Vec::new());
    Ok(())
}

/// Runs `execute` against a record that `edit` changed, as the caller `after_begin`
/// sets, and returns the error. The stored record must be what it was before.
#[track_caller]
fn refused_without_a_write(
    world: &World,
    run: &DevRun,
    edit: impl FnOnce(&mut DevRunRecord),
) -> TestResult<AppError> {
    writes_into(world, run, edit)?;
    let before = stored_run(world, run)?;

    let err = expect_err(execute(world, run))?;

    assert_eq!(stored_run(world, run)?, before, "the record was written");
    assert_eq!(world.store().instances()?, Vec::new());
    Ok(err)
}

#[test]
fn execute_refuses_an_agent_caller_without_a_write() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world
        .sessions()
        .set_caller(Ok(FakeSessions::default_caller()));

    let err = refused_without_a_write(&world, &run, |_| {})?;

    assert_eq!(err, AppError::AgentSession { instead: "up" });
    Ok(())
}

#[test]
fn execute_refuses_a_detected_agent_session_without_a_write() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.sessions().set_agent_session_detected(true);

    let err = refused_without_a_write(&world, &run, |_| {})?;

    assert_eq!(err, AppError::AgentSession { instead: "up" });
    Ok(())
}

#[test]
fn an_agent_cannot_overwrite_the_record_of_a_live_run() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world
        .sessions()
        .set_caller(Ok(FakeSessions::default_caller()));

    let err = refused_without_a_write(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web"), committed("web")];
    })?;

    assert_eq!(err, AppError::AgentSession { instead: "up" });
    Ok(())
}

#[test]
fn execute_returns_an_identity_error_without_a_write() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world
        .sessions()
        .set_caller(Err(IdentityError::NotFound("no session".into())));

    let err = refused_without_a_write(&world, &run, |_| {})?;

    assert!(matches!(err, AppError::NoIdentity(_)), "{err:?}");
    Ok(())
}

#[test]
fn execute_refuses_a_run_that_has_ended() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;

    let err = refused_without_a_write(&world, &run, |r| {
        r.end = Some((Timestamp(9), DevRunEnd::Succeeded));
    })?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    Ok(())
}

#[test]
fn execute_refuses_a_run_whose_starter_is_alive() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.processes().add_live(identity(1000));

    let err = refused_without_a_write(&world, &run, |r| {
        r.starter = Some(identity(1000));
    })?;

    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    Ok(())
}

#[test]
fn execute_refuses_a_run_whose_starter_cannot_be_read() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.processes().add_live(identity(1000));
    world.processes().set_unreadable(1000);

    let err = refused_without_a_write(&world, &run, |r| {
        r.starter = Some(identity(1000));
    })?;

    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    Ok(())
}

#[test]
fn execute_refuses_a_run_whose_starter_is_gone_too() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;

    let err = refused_without_a_write(&world, &run, |r| r.starter = Some(identity(2000)))?;

    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    Ok(())
}

#[test]
fn a_starter_that_appears_after_the_first_read_is_respected() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    // A second `__dev-up` records itself between the first read and the locked one.
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let wrote = CallbackLog::default();
    let log = wrote.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.starter = Some(identity(1000));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));

    let err = expect_err(execute(&world, &run))?;

    wrote.check()?;
    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, Some(identity(1000)));
    assert_eq!(record.history, Vec::new());
    assert_eq!(record.end, None);
    assert_eq!(world.store().instances()?, Vec::new());
    Ok(())
}

/// A dev run store that notes, at each `put`, whether this thread holds the project lock.
struct LockSpy {
    inner: Arc<dyn DevRunStore>,
    lock: FakeLock,
    held_at_put: Mutex<Vec<(bool, Option<ProcessIdentity>)>>,
}

impl DevRunStore for LockSpy {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        let held = self.lock.project_held_by_me(&r.project);
        self.held_at_put
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((held, r.starter.clone()));
        self.inner.put(r)
    }
    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        self.inner.get(p, id)
    }
    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list(p)
    }
    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list_all()
    }
    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.request_cancel(p, id)
    }
    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        self.inner.cancel_requested(p, id)
    }
    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.delete(p, id)
    }
}

#[test]
fn the_starter_is_recorded_under_the_project_lock() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    // The up fails at once: the checkout has no config.
    world
        .config()
        .set_error(MAIN, ConfigError::message("config gone".into()));
    let spy = Arc::new(LockSpy {
        inner: Arc::clone(&world.deps().dev_runs),
        lock: world.lock().clone(),
        held_at_put: Mutex::new(Vec::new()),
    });
    let mut deps = world.deps();
    deps.dev_runs = Arc::<LockSpy>::clone(&spy);

    let result = execute_dev_run(&deps, &run.project, &run.id, &failure_of);

    assert!(matches!(result, Err(AppError::Config(_))), "{result:?}");
    let puts = spy
        .held_at_put
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let (first, own) = puts.first().ok_or("the run wrote nothing")?;
    assert_eq!(*own, Some(identity(STARTER_PID)));
    assert!(first, "the starter was put without the project lock");
    assert!(
        !world.lock().project_held(&run.project),
        "the lock was kept"
    );
    Ok(())
}

#[test]
fn execute_refuses_an_ended_run_whose_starter_is_gone() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;

    let err = refused_without_a_write(&world, &run, |r| {
        r.starter = Some(identity(2000));
        r.end = Some((Timestamp(9), DevRunEnd::Cancelled));
    })?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    Ok(())
}

/// The hints that `resolve` got, then the answer of `inner`.
struct HintLog {
    inner: Arc<dyn SessionResolver>,
    seen: Mutex<Vec<CallerHint>>,
}

impl SessionResolver for HintLog {
    fn resolve(&self, hint: &CallerHint) -> Result<CallerIdentity, IdentityError> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(hint.clone());
        self.inner.resolve(hint)
    }
    fn agent_session_detected(&self) -> bool {
        self.inner.agent_session_detected()
    }
}

#[test]
fn begin_honors_the_label_of_the_hint_and_nothing_else_of_it() -> TestResult {
    let world = human_world(&[svc("web")]);
    let log = Arc::new(HintLog {
        inner: world.deps().sessions,
        seen: Mutex::default(),
    });
    let mut deps = world.deps();
    deps.sessions = Arc::<HintLog>::clone(&log);
    let hint = CallerHint {
        explicit_session: Some("s-9".into()),
        hook_session: Some("hook-1".into()),
        label: Some("bob".into()),
    };

    let run = begin_dev_run(&deps, Path::new(MAIN), None, &hint)?;

    assert_eq!(stored_run(&world, &run)?.label, "bob");
    let seen = log.seen.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(!seen.is_empty());
    for resolved in seen.iter() {
        assert_eq!(
            resolved,
            &CallerHint {
                label: Some("bob".into()),
                ..CallerHint::default()
            },
            "a session in the hint must not reach the resolver"
        );
    }
    Ok(())
}

#[test]
fn begin_writes_the_record_and_spawns_the_starter() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);

    let run = begin(&world, None)?;

    assert_eq!(run.id, DevRunId("run-1".into()));
    assert_eq!(run.project, project());
    assert_eq!(run.starter, identity(1000));
    assert_eq!(world.spawner().dev_runs(), vec![run.id.clone()]);
    let record = stored_run(&world, &run)?;
    assert_eq!(record.checkout, Path::new(MAIN));
    assert_eq!(record.cwd, Path::new(MAIN));
    assert_eq!(record.profile, "default");
    assert_eq!(record.requested, vec![name("api"), name("web")]);
    assert_eq!(record.label, "you@pts/0");
    assert_eq!(record.created_at, world.deps().clock.now());
    assert_eq!(record.starter, None);
    assert_eq!((record.history, record.end), (Vec::new(), None));
    Ok(())
}

#[test]
fn record_exists_before_the_spawn() -> TestResult {
    let world = human_world(&[svc("web")]);
    let deps = world.deps();
    let seen = CallbackLog::default();
    let log = seen.clone();
    world
        .spawner()
        .on_spawn_dev_run(Box::new(move |project, id| {
            log.record(|| {
                let record = deps
                    .dev_runs
                    .get(project, id)?
                    .ok_or("no record at the spawn")?;
                assert_eq!(record.end, None);
                Ok(())
            });
        }));

    begin(&world, None)?;

    assert_eq!(world.spawner().dev_runs().len(), 1);
    seen.check()
}

#[test]
fn spawn_failure_ends_the_record_as_failed() -> TestResult {
    let world = human_world(&[svc("web")]);
    world
        .spawner()
        .fail_dev_run_next(SpawnError::Io("no executable".into()));

    let err = expect_err(begin(&world, None))?;

    assert_eq!(err, AppError::Internal("no executable".into()));
    let records = world.deps().dev_runs.list(&project())?;
    assert_eq!(records.len(), 1);
    let (at, end) = records[0].end.clone().ok_or("the run did not end")?;
    assert_eq!(at, world.deps().clock.now());
    let DevRunEnd::Failed(failure) = end else {
        return Err(format!("{end:?}").into());
    };
    assert_eq!(failure.code, "internal");
    assert_eq!(failure.exit_code, 1);
    assert!(failure.message.contains("no executable"), "{failure:?}");
    Ok(())
}

#[test]
fn default_profile_here_creates_human_claim() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    let played = answer(&world);

    let run = begin(&world, None)?;
    execute(&world, &run)?;

    let record = stored_run(&world, &run)?;
    assert!(matches!(record.end, Some((_, DevRunEnd::Succeeded))));
    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 2);
    for inst in instances {
        assert_eq!(inst.key.checkout, Path::new(MAIN));
        let holders: Vec<_> = inst.holders.iter().map(|c| c.session.clone()).collect();
        assert_eq!(holders, vec![human_key()]);
    }
    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.kind, HolderKind::Human);
    played.check()
}

#[test]
fn an_instance_that_dev_up_started_lingers_the_human_default() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = human_world(&[svc("api"), web]);
    let played = answer(&world);

    let run = begin(&world, None)?;
    execute(&world, &run)?;

    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 2);
    for inst in instances {
        assert_eq!(inst.linger, Duration::from_mins(10), "{}", inst.id.0);
    }
    played.check()
}

#[test]
fn named_profile_starts_only_its_services() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    let played = answer(&world);

    let run = begin(&world, Some("front"))?;
    execute(&world, &run)?;

    let record = stored_run(&world, &run)?;
    assert_eq!(record.profile, "front");
    assert_eq!(record.requested, vec![name("web")]);
    assert_eq!(world.store().instances()?.len(), 1);
    played.check()
}

#[test]
fn reattach_reuses_the_claim() -> TestResult {
    let world = human_world(&[svc("web")]);
    let played = answer(&world);
    let first = begin(&world, None)?;
    execute(&world, &first)?;
    let later = world.deps().clock.now().plus(Duration::from_secs(3600));
    world.clock().set(later);

    let second = begin(&world, None)?;
    execute(&world, &second)?;

    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].holders.len(), 1);
    // The run renews the 12 hour expiry.
    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, later);
    let joined = stored_run(&world, &second)?;
    let verbs: Vec<DevRunVerb> = joined
        .history
        .iter()
        .filter_map(|l| match &l.step {
            DevRunStep::Committed {
                verb, started_by, ..
            } => {
                assert_eq!(started_by.as_deref(), Some("you@pts/0"));
                Some(*verb)
            }
            DevRunStep::Planned { .. } | DevRunStep::Waiting { .. } | DevRunStep::Ready { .. } => {
                None
            }
        })
        .collect();
    assert_eq!(verbs, vec![DevRunVerb::Joined]);
    played.check()
}

#[test]
fn missing_profile_is_not_found() -> TestResult {
    let world = human_world(&[svc("web")]);
    with_profile(&world, "front", &["web"], Mode::Here)?;

    let err = expect_err(begin(&world, Some("nope")))?;

    assert_eq!(err, AppError::NotFound("profile 'nope'".into()));
    assert_eq!(err.exit_code(), 17);
    // Once any profile is declared, "default" must be one of them.
    assert_eq!(
        expect_err(begin(&world, None))?,
        AppError::NotFound("profile 'default'".into())
    );
    assert_eq!(world.deps().dev_runs.list_all()?, Vec::new());
    assert_eq!(world.spawner().dev_runs(), Vec::<DevRunId>::new());
    Ok(())
}

#[test]
fn execute_writes_its_identity_first() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    // The up fails at once: the checkout has no config.
    world
        .config()
        .set_error(MAIN, ConfigError::message("config gone".into()));

    let err = expect_err(execute(&world, &run))?;

    assert!(matches!(err, AppError::Config(_)), "{err:?}");
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, Some(identity(STARTER_PID)));
    assert_eq!(record.history, Vec::new());
    assert!(matches!(record.end, Some((_, DevRunEnd::Failed(_)))));
    Ok(())
}

#[test]
fn execute_without_an_identity_does_nothing_else() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let run = begin(&world, None)?;

    let err = expect_err(execute(&world, &run))?;

    assert!(matches!(err, AppError::Internal(_)), "{err:?}");
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, None);
    assert_eq!(record.history, Vec::new());
    assert!(matches!(record.end, Some((_, DevRunEnd::Failed(_)))));
    assert_eq!(world.store().instances()?, Vec::new());
    Ok(())
}

/// A dev run store that plays the supervisor of `worker` once the run has recorded that the
/// worker waits: it launches the held instance, and its child answers. The run polls the
/// cancel mark between its waits, so this happens inside the run.
struct ReleaseWhenWaiting {
    inner: Arc<dyn DevRunStore>,
    deps: Deps,
    worker: InstanceId,
    log: CallbackLog,
}

impl ReleaseWhenWaiting {
    fn release(&self) -> TestResult {
        let _lock = self.deps.lock.project(&project())?;
        let mut inst = self
            .deps
            .store
            .instance(&self.worker)?
            .ok_or("the worker is not stored")?;
        if inst.hold.take().is_some() {
            inst.child = Some(identity(900));
            let now = self.deps.clock.now();
            inst.apply(InstanceEvent::Readiness(ReadinessOutcome::Answered), now)?;
            self.deps.store.put_instance(&inst)?;
        }
        Ok(())
    }
}

impl DevRunStore for ReleaseWhenWaiting {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        self.inner.put(r)
    }
    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        self.inner.get(p, id)
    }
    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list(p)
    }
    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list_all()
    }
    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.request_cancel(p, id)
    }
    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        let waiting = self.inner.get(p, id)?.is_some_and(|r| {
            r.history
                .iter()
                .any(|l| matches!(l.step, DevRunStep::Waiting { .. }))
        });
        if waiting {
            self.log.record(|| self.release());
        }
        self.inner.cancel_requested(p, id)
    }
    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.delete(p, id)
    }
}

#[test]
fn a_dev_run_records_the_waiting_step() -> TestResult {
    let ordered = |service: &str, order| ServiceConfig {
        start_order: Some(order),
        ..svc(service)
    };
    let world = human_world(&[ordered("api", 1), ordered("worker", 2)]);
    with_profile(&world, "late", &["worker"], Mode::Auto)?;
    let mut api = running(&world, "api", MAIN, 300)?;
    api.state = InstanceState::Starting;
    api.readiness = None;
    api.last_ready_at = None;
    world.store().put_instance(&api)?;
    let run = begin(&world, Some("late"))?;
    let log = CallbackLog::default();
    let mut deps = world.deps();
    deps.dev_runs = Arc::new(ReleaseWhenWaiting {
        inner: Arc::clone(&deps.dev_runs),
        deps: deps.clone(),
        worker: InstanceKey::new(project(), name("worker"), MAIN.into(), 0).id(),
        log: log.clone(),
    });

    execute_dev_run(&deps, &run.project, &run.id, &failure_of)?;

    log.check()?;
    let record = stored_run(&world, &run)?;
    let steps: Vec<DevRunStep> = record.history.iter().map(|l| l.step.clone()).collect();
    assert!(
        steps.contains(&DevRunStep::Waiting {
            waits_for: vec![name("api")]
        }),
        "{:?}",
        step_words(&record)
    );
    assert_eq!(record.end.map(|(_, end)| end), Some(DevRunEnd::Succeeded));
    Ok(())
}

#[test]
fn execute_records_every_step() -> TestResult {
    let mut api = svc("api");
    api.depends_on = vec![name("web")];
    let world = human_world(&[svc("web"), api]);
    let played = answer(&world);
    let run = begin(&world, None)?;

    execute(&world, &run)?;

    let record = stored_run(&world, &run)?;
    let words = step_words(&record);
    let expected = [
        ("web", "planned"),
        ("api", "planned"),
        ("web", "committed"),
        ("web", "ready"),
        ("api", "committed"),
        ("api", "ready"),
    ];
    let expected: Vec<(String, &str)> = expected.iter().map(|(s, w)| ((*s).into(), *w)).collect();
    assert_eq!(words, expected);
    assert_eq!(
        record.history[1].step,
        DevRunStep::Planned {
            waits_for: vec![name("web")]
        }
    );
    let web = world
        .store()
        .instances()?
        .into_iter()
        .find(|i| i.key.service == name("web"))
        .ok_or("no web instance")?;
    let DevRunStep::Committed {
        instance,
        url,
        verb,
        started_by,
        ..
    } = &record.history[2].step
    else {
        return Err("the third step is not a commit".into());
    };
    assert_eq!(
        (instance, url, *verb),
        (&web.id, &web.url, DevRunVerb::Started)
    );
    assert_eq!(started_by, &None);
    let DevRunStep::Ready {
        instance, outcome, ..
    } = &record.history[3].step
    else {
        return Err("the fourth step is not a ready".into());
    };
    assert_eq!((instance, *outcome), (&web.id, ReadinessOutcome::Answered));
    let (ended, end) = record.end.ok_or("the run did not end")?;
    assert_eq!(
        (ended, end),
        (world.deps().clock.now(), DevRunEnd::Succeeded)
    );
    played.check()
}

#[test]
fn execute_error_is_recorded_with_code_and_hints() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = human_world(&[svc("api"), web]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    running(&world, "api", MAIN, 100)?;
    let run = begin_dev_run(
        &world.deps(),
        Path::new(WT),
        Some("front"),
        &CallerHint::default(),
    )?;

    let err = expect_err(execute(&world, &run))?;

    assert!(matches!(err, AppError::Unresolved { .. }), "{err:?}");
    let record = stored_run(&world, &run)?;
    let (_, end) = record.end.ok_or("the run did not end")?;
    let DevRunEnd::Failed(failure) = end else {
        return Err(format!("{end:?}").into());
    };
    assert_eq!(failure.exit_code, 10);
    assert_eq!(failure.code, "mismatch");
    assert_eq!(failure.hint_commands, err.hint_commands());
    assert!(
        failure
            .hint_commands
            .contains(&"timeshare up api --here".to_owned())
    );
    assert_eq!(failure.text, format!("text of {err}"));
    Ok(())
}

#[test]
fn execute_returns_the_store_error_when_the_end_cannot_be_written() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world
        .config()
        .set_error(MAIN, ConfigError::message("config gone".into()));
    let fail_the_end = |e: &AppError| {
        world
            .dev_runs()
            .fail_next(StoreError::Io("disk full".into()));
        failure_of(e)
    };

    let err = expect_err(execute_dev_run(
        &world.deps(),
        &run.project,
        &run.id,
        &fail_the_end,
    ))?;

    assert_eq!(err, AppError::Internal("disk full".into()));
    assert_eq!(stored_run(&world, &run)?.end, None);
    Ok(())
}

#[test]
fn execute_keeps_the_label_of_the_caller() -> TestResult {
    let world = human_world(&[svc("web")]);
    let played = answer(&world);
    let at_pts_3 = CallerIdentity {
        session_id: SessionId("user:1000:pts/3".into()),
        label: "you@pts/3".into(),
        kind: HolderKind::Human,
        anchor: None,
        source: IdSourceKind::Human,
    };
    world.sessions().set_caller(Ok(at_pts_3));
    let run = begin(&world, None)?;
    assert_eq!(stored_run(&world, &run)?.label, "you@pts/3");
    // The starter does not run in the terminal of the caller.
    as_human(&world);

    execute(&world, &run)?;

    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.label, "you@pts/3");
    let inst = world.store().instances()?;
    assert_eq!(inst[0].starter_label.as_deref(), Some("you@pts/3"));
    played.check()
}

fn failed_run(world: &World, id: &str, checkout: &str) -> TestResult<DevRunId> {
    put_run(world, id, |r| {
        r.checkout = PathBuf::from(checkout);
        r.starter = Some(identity(1));
        r.end = Some((
            Timestamp(5),
            DevRunEnd::Failed(failure_of(&AppError::AgentSession { instead: "up" })),
        ));
    })
}

#[test]
fn a_new_run_deletes_failed_runs_of_the_same_checkout() -> TestResult {
    let world = human_world(&[svc("web")]);
    let failed = failed_run(&world, "failed", MAIN)?;
    let cancelled = put_run(&world, "cancelled", |r| {
        r.end = Some((Timestamp(5), DevRunEnd::Cancelled));
    })?;
    // Its starter is gone.
    let dead = put_run(&world, "dead", |r| r.starter = Some(identity(55)))?;
    world.processes().add_live(identity(56));
    let running_run = put_run(&world, "running", |r| r.starter = Some(identity(56)))?;
    // No starter identity, and old: the grace is no proof of death.
    let starterless = put_run(&world, "starterless", |_| {})?;
    let succeeded = put_run(&world, "succeeded", |r| {
        r.end = Some((Timestamp(5), DevRunEnd::Succeeded));
    })?;
    let elsewhere = failed_run(&world, "elsewhere", "/w/other")?;
    world.clock().advance(Duration::from_secs(60));

    let run = begin(&world, None)?;

    let left: BTreeSet<DevRunId> = world
        .deps()
        .dev_runs
        .list(&project())?
        .into_iter()
        .map(|r| r.id)
        .collect();
    let kept = BTreeSet::from([running_run, starterless, succeeded, elsewhere, run.id]);
    assert_eq!(left, kept);
    assert!(![failed, cancelled, dead].iter().any(|id| left.contains(id)));
    Ok(())
}

#[test]
fn a_new_run_keeps_a_run_that_ended_less_than_ten_seconds_ago() -> TestResult {
    let world = human_world(&[svc("web")]);
    world.clock().advance(Duration::from_secs(100));
    let now = world.deps().clock.now();
    let ended_ago = |secs: u64, id: &str| {
        put_run(&world, id, |r| {
            r.starter = Some(identity(1));
            r.end = Some((
                Timestamp(now.0 - secs * 1000),
                DevRunEnd::Failed(failure_of(&AppError::AgentSession { instead: "up" })),
            ));
        })
    };
    let fresh = ended_ago(3, "fresh")?;
    let old = ended_ago(11, "old")?;

    begin(&world, None)?;

    let left: BTreeSet<DevRunId> = world
        .deps()
        .dev_runs
        .list(&project())?
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert!(left.contains(&fresh), "a follower can still read its end");
    assert!(!left.contains(&old));
    Ok(())
}

fn writes_into(world: &World, run: &DevRun, edit: impl FnOnce(&mut DevRunRecord)) -> TestResult {
    let mut record = stored_run(world, run)?;
    edit(&mut record);
    world.deps().dev_runs.put(&record)?;
    Ok(())
}

#[test]
fn follow_reports_each_line_once() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web"), committed("web")];
    })?;
    // After the first read: one more step, and the end, in the same write.
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let wrote = CallbackLog::default();
    let log = wrote.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.history.push(line(
                "web",
                DevRunStep::Ready {
                    instance: InstanceId("web-1".into()),
                    outcome: ReadinessOutcome::Answered,
                    after_ms: 3,
                },
            ));
            record.end = Some((Timestamp(9), DevRunEnd::Succeeded));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));

    let mut seen = Vec::new();
    let record = follow_dev_run(&world.deps(), &run, &mut |l| seen.push(l.clone()))?;

    wrote.check()?;
    assert_eq!(seen, record.history);
    assert_eq!(seen.len(), 3);
    assert_eq!(record.end, Some((Timestamp(9), DevRunEnd::Succeeded)));
    Ok(())
}

#[test]
fn follow_of_a_run_that_ended_returns_it_at_once() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.history = vec![planned("web")];
        r.end = Some((Timestamp(9), DevRunEnd::Cancelled));
    })?;
    let before = world.deps().clock.now();

    let mut seen = Vec::new();
    let record = follow_dev_run(&world.deps(), &run, &mut |l| seen.push(l.clone()))?;

    assert_eq!(seen, vec![planned("web")]);
    assert_eq!(record.end, Some((Timestamp(9), DevRunEnd::Cancelled)));
    assert_eq!(world.deps().clock.now(), before);
    Ok(())
}

#[test]
fn dead_starter_ends_the_follow() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web"), committed("web")];
    })?;
    world.processes().kill(1000);

    let mut seen = Vec::new();
    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |l| {
        seen.push(l.clone());
    }))?;

    let AppError::Internal(message) = err else {
        return Err(format!("{err:?}").into());
    };
    for word in ["starter", "web", "committed"] {
        assert!(message.contains(word), "{message}");
    }
    assert_eq!(seen.len(), 2);
    Ok(())
}

#[test]
fn a_starter_gone_before_its_identity_is_dead_at_once() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.processes().kill(1000);
    let begun = world.deps().clock.now();

    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |_| {}))?;

    let AppError::Internal(message) = err else {
        return Err(format!("{err:?}").into());
    };
    assert!(message.contains("starter"), "{message}");
    // Not after the 10 second grace of a record without an identity.
    assert!(world.deps().clock.now().since(begun) < Duration::from_secs(10));
    Ok(())
}

#[test]
fn a_live_starter_that_has_not_written_yet_is_waited_for() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let wrote = CallbackLog::default();
    let log = wrote.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.end = Some((Timestamp(9), DevRunEnd::Succeeded));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));

    let record = follow_dev_run(&world.deps(), &run, &mut |_| {})?;

    wrote.check()?;
    assert!(record.end.is_some());
    Ok(())
}

#[test]
fn follow_reads_the_record_again_after_a_dead_probe() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web")];
    })?;
    // The starter ends the run and exits right after the follower read the record.
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let processes_dead = CallbackLog::default();
    let log = processes_dead.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.history.push(committed("web"));
            record.end = Some((Timestamp(9), DevRunEnd::Succeeded));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));
    world.processes().kill(1000);

    let mut seen = Vec::new();
    let record = follow_dev_run(&world.deps(), &run, &mut |l| seen.push(l.clone()))?;

    processes_dead.check()?;
    assert_eq!(record.end, Some((Timestamp(9), DevRunEnd::Succeeded)));
    assert_eq!(seen, vec![planned("web"), committed("web")]);
    Ok(())
}

#[test]
fn follow_goes_on_when_the_starter_wrote_its_identity_after_the_grace() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    // The first read has no identity and is older than the 10 s grace; the starter writes
    // its identity right after that read. Its process is already gone by the next read.
    world.clock().advance(Duration::from_secs(11));
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let wrote = CallbackLog::default();
    let log = wrote.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.starter = Some(identity(2000));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));

    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |_| {}))?;

    wrote.check()?;
    let AppError::Internal(message) = err else {
        return Err(format!("{err:?}").into());
    };
    assert!(message.contains("died"), "{message}");
    assert!(!message.contains("not started"), "{message}");
    Ok(())
}

#[test]
fn follow_of_a_vanished_record_is_an_internal_error() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.deps().dev_runs.delete(&run.project, &run.id)?;

    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |_| {}))?;

    assert!(matches!(err, AppError::Internal(_)), "{err:?}");
    Ok(())
}

#[test]
fn cancel_scope_matches_services() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    let only_web = put_run(&world, "only-web", |r| r.requested = vec![name("web")])?;
    let planned_api = put_run(&world, "planned-api", |r| {
        r.requested = vec![name("web")];
        r.history = vec![planned("api")];
    })?;
    let deps = world.deps();
    let ask = |services: Option<&[&str]>| -> TestResult<Vec<DevRunId>> {
        let set: Option<BTreeSet<ServiceName>> =
            services.map(|names| names.iter().map(|n| name(n)).collect());
        Ok(cancel_dev_runs(&deps, &project(), set.as_ref())?)
    };
    let marked = |id: &DevRunId| deps.dev_runs.cancel_requested(&project(), id);

    assert_eq!(ask(Some(&["docs"]))?, Vec::new());
    assert!(!marked(&only_web)? && !marked(&planned_api)?);

    assert_eq!(ask(Some(&["api"]))?, vec![planned_api.clone()]);
    assert!(!marked(&only_web)? && marked(&planned_api)?);

    assert_eq!(ask(None)?, vec![only_web.clone(), planned_api]);
    assert!(marked(&only_web)?);
    Ok(())
}

#[test]
fn cancel_skips_finished_and_dead_runs() -> TestResult {
    let world = human_world(&[svc("web")]);
    let done = put_run(&world, "done", |r| {
        r.end = Some((Timestamp(5), DevRunEnd::Succeeded));
    })?;
    let dead = put_run(&world, "dead", |r| r.starter = Some(identity(55)))?;
    world.processes().add_live(identity(56));
    let alive = put_run(&world, "alive", |r| r.starter = Some(identity(56)))?;

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(asked, vec![alive.clone()]);
    for id in [done, dead] {
        assert!(!world.deps().dev_runs.cancel_requested(&project(), &id)?);
    }
    assert!(world.deps().dev_runs.cancel_requested(&project(), &alive)?);
    Ok(())
}

#[test]
fn cancel_does_not_take_the_project_lock() -> TestResult {
    let world = human_world(&[svc("web")]);
    put_run(&world, "r", |_| {})?;
    let _held = world.deps().lock.project(&project())?;

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(asked.len(), 1);
    Ok(())
}

/// The supervisor of `id`: it reports the child answering and keeps the project lock until
/// `go` is set. It sets `holding` once it holds the lock with the instance ready.
fn play_and_hold(
    deps: &Deps,
    clock: &FakeClock,
    id: &InstanceId,
    holding: &AtomicBool,
    go: &AtomicBool,
) -> TestResult {
    let guard = deps.lock.project(&project())?;
    let mut inst = deps
        .store
        .instance(id)?
        .ok_or("the instance is not stored")?;
    inst.apply(
        InstanceEvent::Readiness(ReadinessOutcome::Answered),
        deps.clock.now(),
    )?;
    deps.store.put_instance(&inst)?;
    clock.release_sleeps();
    holding.store(true, Ordering::SeqCst);
    let held = wait_until(go);
    drop(guard);
    held
}

/// Plays the supervisor of the first spawned instance in a thread, as [`play_and_hold`]. A
/// later spawn is not played.
#[must_use]
fn answer_and_hold(world: &World, holding: &Arc<AtomicBool>, go: &Arc<AtomicBool>) -> CallbackLog {
    let (deps, clock) = (world.deps(), world.clock().clone());
    let (holding, go) = (Arc::clone(holding), Arc::clone(go));
    let spawned = Arc::new(AtomicUsize::new(0));
    let played = CallbackLog::default();
    let log = played.clone();
    world
        .spawner()
        .on_spawn_supervisor(Box::new(move |id: &InstanceId| {
            if spawned.fetch_add(1, Ordering::SeqCst) > 0 {
                return;
            }
            clock.hold_sleeps();
            let (deps, clock, id) = (deps.clone(), clock.clone(), id.clone());
            let (holding, go, log) = (Arc::clone(&holding), Arc::clone(&go), log.clone());
            std::thread::spawn(move || {
                log.record(|| play_and_hold(&deps, &clock, &id, &holding, &go));
            });
        }));
    played
}

fn wait_until(flag: &AtomicBool) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !flag.load(Ordering::SeqCst) {
        if Instant::now() > deadline {
            return Err("a flag was never set".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
fn cancel_then_leave_leaves_no_claim() -> TestResult {
    let mut api = svc("api");
    api.depends_on = vec![name("web")];
    let world = human_world(&[svc("web"), api]);
    let (holding, go) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let played = answer_and_hold(&world, &holding, &go);
    let run = begin(&world, None)?;
    let (deps, for_starter) = (world.deps(), run.clone());
    let starter = std::thread::spawn(move || {
        execute_dev_run(&deps, &for_starter.project, &for_starter.id, &failure_of)
    });
    // web is committed and ready; the starter waits for the lock of the second layer.
    wait_until(&holding)?;
    wait_for_lock_waiters(&world, 1)?;

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;
    let deps = world.deps();
    let leaver = std::thread::spawn(move || {
        leave(&deps, Path::new(MAIN), &CallerHint::default(), Target::All)
    });
    wait_for_lock_waiters(&world, 2)?;
    go.store(true, Ordering::SeqCst);
    let result = starter.join().map_err(|_| "the starter panicked")?;
    let left = leaver.join().map_err(|_| "leave panicked")??;

    played.check()?;
    assert_eq!(asked, vec![run.id.clone()]);
    assert_eq!(result, Err(AppError::Cancelled));
    let instances = world.store().instances()?;
    let services: Vec<&ServiceName> = instances.iter().map(|i| &i.key.service).collect();
    assert_eq!(services, vec![&name("web")]);
    assert_eq!(left, vec![instances[0].id.clone()]);
    assert_eq!(human_claim_count(&world)?, 0);
    assert_eq!(world.spawner().supervisors(), vec![instances[0].id.clone()]);
    let record = stored_run(&world, &run)?;
    assert!(matches!(record.end, Some((_, DevRunEnd::Cancelled))));
    let committed: Vec<&str> = step_words(&record)
        .into_iter()
        .filter(|(_, word)| *word == "committed")
        .map(|(service, _)| if service == "web" { "web" } else { "other" })
        .collect();
    assert_eq!(committed, vec!["web"]);
    Ok(())
}

#[test]
fn a_cancel_mark_before_the_run_starts_stops_it_before_any_claim() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(expect_err(execute(&world, &run))?, AppError::Cancelled);

    assert_eq!(human_claim_count(&world)?, 0);
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, Some(identity(STARTER_PID)));
    assert!(matches!(record.end, Some((_, DevRunEnd::Cancelled))));
    Ok(())
}

#[test]
fn profiles_list_default_first_then_by_name() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    with_profile(&world, "zeta", &["web"], Mode::Shared)?;
    with_profile(&world, "default", &[], Mode::Here)?;
    with_profile(&world, "alpha", &["api", "web"], Mode::Here)?;
    let deps = world.deps();
    let loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config")?;

    let views = profiles(&loaded);

    let view = |n: &str, s: &[&str], mode| ProfileView {
        name: n.into(),
        services: s.iter().map(|x| name(x)).collect(),
        mode,
    };
    assert_eq!(
        views,
        vec![
            view("default", &["api", "web"], Mode::Here),
            view("alpha", &["api", "web"], Mode::Here),
            view("zeta", &["web"], Mode::Shared),
        ]
    );
    Ok(())
}

#[test]
fn profiles_of_a_config_without_any_has_the_implicit_default() -> TestResult {
    let mut off = svc("off");
    off.enabled = false;
    let world = human_world(&[svc("web"), off]);
    let deps = world.deps();
    let loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config")?;

    assert_eq!(
        profiles(&loaded),
        vec![ProfileView {
            name: "default".into(),
            services: vec![name("web")],
            mode: Mode::Here,
        }]
    );
    Ok(())
}

#[test]
fn profiles_without_a_default_do_not_invent_one() -> TestResult {
    let world = human_world(&[svc("web")]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    let deps = world.deps();
    let loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config")?;

    let names: Vec<String> = profiles(&loaded).into_iter().map(|p| p.name).collect();

    assert_eq!(names, vec!["front".to_owned()]);
    Ok(())
}

#[test]
fn cancel_marks_a_starterless_run_whatever_its_age() -> TestResult {
    let world = human_world(&[svc("web")]);
    let id = put_run(&world, "old", |_| {})?;
    world.clock().advance(Duration::from_secs(60));

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(asked, vec![id.clone()]);
    assert!(world.deps().dev_runs.cancel_requested(&project(), &id)?);
    Ok(())
}

#[test]
fn cancel_marks_a_run_whose_starter_cannot_be_read() -> TestResult {
    let world = human_world(&[svc("web")]);
    world.processes().add_live(identity(56));
    world.processes().set_unreadable(56);
    let id = put_run(&world, "unreadable", |r| r.starter = Some(identity(56)))?;

    assert_eq!(cancel_dev_runs(&world.deps(), &project(), None)?, vec![id]);
    Ok(())
}

/// Declares `front` = web (which needs api) and `back` = api.
fn front_and_back(world: &World) -> TestResult {
    with_profile(world, "front", &["web"], Mode::Here)?;
    with_profile(world, "back", &["api"], Mode::Here)
}

fn web_needs_api() -> World {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    human_world(&[svc("api"), web])
}

#[test]
fn begin_records_the_dependency_closure_of_the_profile() -> TestResult {
    let world = web_needs_api();
    front_and_back(&world)?;

    let run = begin(&world, Some("front"))?;

    let record = stored_run(&world, &run)?;
    assert_eq!(record.requested, vec![name("api"), name("web")]);
    assert_eq!(record.profile, "front");
    Ok(())
}

#[test]
fn cancel_reaches_a_dependency_that_is_not_planned_yet() -> TestResult {
    let world = web_needs_api();
    front_and_back(&world)?;
    let run = begin(&world, Some("front"))?;
    assert_eq!(stored_run(&world, &run)?.history, Vec::new());

    let only_api = BTreeSet::from([name("api")]);
    let asked = cancel_dev_runs(&world.deps(), &project(), Some(&only_api))?;

    assert_eq!(asked, vec![run.id]);
    Ok(())
}

#[test]
fn a_starter_that_cannot_be_probed_and_never_writes_ends_the_follow_after_the_grace() -> TestResult
{
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.processes().set_unreadable(1000);
    let begun = world.deps().clock.now();

    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |_| {}))?;

    let AppError::Internal(message) = err else {
        return Err(format!("{err:?}").into());
    };
    assert!(message.contains("starter"), "{message}");
    assert!(message.contains("has not started within 10 s"), "{message}");
    assert!(!message.contains("died"), "{message}");
    assert!(world.deps().clock.now().since(begun) >= Duration::from_secs(10));
    Ok(())
}

#[test]
fn a_starter_that_is_alive_is_followed_past_the_grace_while_it_waits_for_the_lock() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    let begun = world.deps().clock.now();
    let (deps, for_follower) = (world.deps(), run.clone());
    let follower = std::thread::spawn(move || follow_dev_run(&deps, &for_follower, &mut |_| {}));
    // The starter is alive and has written nothing for more than the grace.
    let deadline = Instant::now() + Duration::from_secs(10);
    while world.deps().clock.now().since(begun) < Duration::from_secs(12) && !follower.is_finished()
    {
        if Instant::now() > deadline {
            return Err("the fake clock never passed the grace".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut record = stored_run(&world, &run)?;
    record.starter = Some(identity(1000));
    record.end = Some((Timestamp(99), DevRunEnd::Succeeded));
    world.deps().dev_runs.put(&record)?;

    let finished = follower.join().map_err(|_| "the follower panicked")??;

    assert_eq!(finished.end, Some((Timestamp(99), DevRunEnd::Succeeded)));
    Ok(())
}

#[test]
fn a_spawn_failure_is_returned_even_when_its_end_cannot_be_written() -> TestResult {
    let world = human_world(&[svc("web")]);
    world
        .spawner()
        .fail_dev_run_next(SpawnError::Io("no executable".into()));
    world
        .dev_runs()
        .fail_get_of(&DevRunId("run-1".into()), StoreError::Io("disk".into()));

    let err = expect_err(begin(&world, None))?;

    assert_eq!(err, AppError::Internal("no executable".into()));
    Ok(())
}

#[test]
fn a_run_cancelled_before_it_starts_ends_cancelled_even_without_a_config() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    cancel_dev_runs(&world.deps(), &project(), None)?;
    world
        .config()
        .set_error(MAIN, ConfigError::message("config gone".into()));

    assert_eq!(expect_err(execute(&world, &run))?, AppError::Cancelled);

    let end = stored_run(&world, &run)?
        .end
        .ok_or("the run did not end")?
        .1;
    assert_eq!(end, DevRunEnd::Cancelled);
    Ok(())
}
