#![cfg(feature = "testing")]
//! `up` and `start_order`: a new instance that must wait for a building one stores a hold.

mod common;

use common::{
    MAIN, WT, answer, hold, identity, name, project, req, running, running_variant, svc, world,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use timeshare_app::config::{ReadyOverride, ServiceConfig};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{CallbackLog, FakeClock, TestResult, World, expect_err};
use timeshare_app::usecases::up::{UpAction, UpReport, UpRequest, up, up_with};
use timeshare_app::usecases::up_observer::{CommittedStep, UpObserver, UpOptions};
use timeshare_domain::ids::{InstanceId, InstanceKey, ServiceName};
use timeshare_domain::instance::{
    Blocker, Hold, Instance, InstanceEvent, InstanceState, ReadinessOutcome,
};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;

fn ordered(service: &str, order: u16) -> ServiceConfig {
    ServiceConfig {
        start_order: Some(order),
        ..svc(service)
    }
}

/// api = 1 with a readiness timeout of `secs`.
fn api_ready_in(secs: u64) -> ServiceConfig {
    ServiceConfig {
        ready: Some(ReadyOverride {
            http: None,
            tcp: false,
            timeout_s: Some(secs),
            insecure_tls: None,
        }),
        ..ordered("api", 1)
    }
}

/// api = 1, worker = 2, web = 2 depending on api, docs with no order.
fn project_world() -> World {
    let web = ServiceConfig {
        depends_on: vec![name("api")],
        ..ordered("web", 2)
    };
    world(
        &[ordered("api", 1), ordered("worker", 2), web, svc("docs")],
        &[],
    )
}

fn id_in(service: &str, checkout: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), checkout.into(), 0).id()
}

fn id_of(service: &str) -> InstanceId {
    id_in(service, MAIN)
}

#[track_caller]
fn hold_of(world: &World, service: &str) -> TestResult<Option<Hold>> {
    Ok(world.stored(&id_of(service))?.hold)
}

/// `inst` as an instance that is still starting, stored.
#[track_caller]
fn starting(world: &World, inst: Instance) -> TestResult<Instance> {
    let inst = Instance {
        state: InstanceState::Starting,
        readiness: None,
        last_ready_at: None,
        ..inst
    };
    world.store().put_instance(&inst)?;
    Ok(inst)
}

fn blocker_of(inst: &Instance) -> Blocker {
    Blocker {
        instance: inst.id.clone(),
        generation: inst.generation.clone(),
        service: inst.key.service.clone(),
    }
}

#[test]
fn the_later_number_of_one_up_is_held_for_the_earlier() -> TestResult {
    let world = project_world();
    let played = answer(&world);

    up(
        &world.deps(),
        &req(MAIN, &["api", "worker", "docs"], Mode::Auto),
    )?;

    let api = world.stored(&id_of("api"))?;
    let worker = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(worker.waits_for, vec![blocker_of(&api)]);
    assert_eq!(api.hold, None);
    assert_eq!(hold_of(&world, "docs")?, None);
    played.check()
}

#[test]
fn a_ready_instance_holds_nobody() -> TestResult {
    let world = project_world();
    running(&world, "api", MAIN, 100)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "worker")?, None);
    played.check()
}

#[test]
fn a_second_up_is_held_for_a_starting_instance_of_another_session() -> TestResult {
    let world = project_world();
    let mut api = starting(&world, running(&world, "api", MAIN, 100)?)?;
    hold(&world, &mut api, "session-a", HolderKind::Agent)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&api)]);
    played.check()
}

#[test]
fn the_earlier_number_is_held_for_a_later_one_that_builds() -> TestResult {
    let world = project_world();
    let worker = starting(&world, running(&world, "worker", MAIN, 100)?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["api"], Mode::Auto))?;

    let held = hold_of(&world, "api")?.ok_or("api has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&worker)]);
    played.check()
}

#[test]
fn equal_numbers_do_not_hold_each_other() -> TestResult {
    let world = project_world();
    starting(&world, running(&world, "worker", MAIN, 100)?)?;
    running(&world, "api", MAIN, 200)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "web")?, None);
    played.check()
}

#[test]
fn another_checkout_holds_nobody() -> TestResult {
    let world = project_world();
    starting(&world, running(&world, "api", WT, 100)?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "worker")?, None);
    played.check()
}

#[test]
fn a_variant_instance_of_the_checkout_holds() -> TestResult {
    let world = project_world();
    let api = starting(&world, running_variant(&world, "api", MAIN, 100, "test")?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&api)]);
    played.check()
}

#[test]
fn an_instance_of_a_service_that_left_the_config_holds_nobody() -> TestResult {
    let world = project_world();
    starting(&world, running(&world, "gone", MAIN, 100)?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "worker")?, None);
    played.check()
}

#[test]
fn hold_until_is_the_blockers_timeout_plus_grace() -> TestResult {
    let world = world(&[api_ready_in(60), ordered("worker", 2)], &[]);
    starting(&world, running(&world, "api", MAIN, 100)?)?;
    let played = answer(&world);
    let now = world.deps().clock.now();

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.until, now.plus(Duration::from_secs(65)));
    played.check()
}

#[test]
fn a_blocker_that_is_held_itself_extends_the_wait_from_its_own_until() -> TestResult {
    let world = world(&[api_ready_in(60), ordered("worker", 2)], &[]);
    let own_until = world.deps().clock.now().plus(Duration::from_secs(100));
    let api = Instance {
        hold: Some(Hold {
            waits_for: Vec::new(),
            until: own_until,
        }),
        ..starting(&world, running(&world, "api", MAIN, 100)?)?
    };
    world.store().put_instance(&api)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.until, own_until.plus(Duration::from_secs(65)));
    played.check()
}

#[test]
fn start_order_flag_replaces_the_config_for_one_up() -> TestResult {
    let world = project_world();
    let played = answer(&world);
    let request = UpRequest {
        start_order: [(name("worker"), 0)].into(),
        ..req(MAIN, &["api", "worker"], Mode::Auto)
    };

    up(&world.deps(), &request)?;

    let worker = world.stored(&id_of("worker"))?;
    let held = hold_of(&world, "api")?.ok_or("api has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&worker)]);
    assert_eq!(worker.hold, None);
    played.check()
}

#[test]
fn the_report_keeps_the_order_of_the_plan_whatever_the_commit_order() -> TestResult {
    let services =
        |report: UpReport| -> Vec<_> { report.services.into_iter().map(|s| s.service).collect() };
    let plain = project_world();
    let played = answer(&plain);
    let before = services(up(
        &plain.deps(),
        &req(MAIN, &["api", "worker"], Mode::Auto),
    )?);
    played.check()?;
    let flagged = project_world();
    let played = answer(&flagged);
    let request = UpRequest {
        start_order: [(name("worker"), 0)].into(),
        ..req(MAIN, &["api", "worker"], Mode::Auto)
    };

    let after = services(up(&flagged.deps(), &request)?);

    assert_eq!(after, before);
    played.check()
}

#[test]
fn services_commit_by_number_and_those_with_no_number_commit_first() -> TestResult {
    let world = project_world();
    let played = answer(&world);
    up(
        &world.deps(),
        &req(MAIN, &["worker", "api", "docs"], Mode::Auto),
    )?;
    assert_eq!(
        world.spawner().supervisors(),
        vec![id_of("docs"), id_of("api"), id_of("worker")]
    );
    played.check()?;

    let flagged = project_world();
    let played = answer(&flagged);
    let request = UpRequest {
        start_order: [(name("worker"), 0)].into(),
        ..req(MAIN, &["api", "worker", "docs"], Mode::Auto)
    };
    up(&flagged.deps(), &request)?;
    assert_eq!(
        flagged.spawner().supervisors(),
        vec![id_of("docs"), id_of("worker"), id_of("api")]
    );
    played.check()
}

#[test]
fn start_order_flag_errors() -> TestResult {
    let world = project_world();
    let outside = UpRequest {
        start_order: [(name("worker"), 3)].into(),
        ..req(MAIN, &["api"], Mode::Auto)
    };
    let backwards = UpRequest {
        start_order: [(name("web"), 0)].into(),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    for request in [outside, backwards] {
        let err = expect_err(up(&world.deps(), &request))?;
        let AppError::Usage(text) = &err else {
            return Err(format!("not a usage error: {err:?}").into());
        };
        assert!(text.contains("--start-order"), "{text}");
    }
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn the_conflict_error_names_both_services() -> TestResult {
    let world = project_world();
    let request = UpRequest {
        start_order: [(name("web"), 0)].into(),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    let err = expect_err(up(&world.deps(), &request))?;

    let AppError::Usage(text) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(text.contains("web") && text.contains("api"), "{text}");
    Ok(())
}

/// `service` with a readiness timeout of `secs`.
fn ready_in(service: ServiceConfig, secs: u64) -> ServiceConfig {
    ServiceConfig {
        ready: Some(ReadyOverride {
            http: None,
            tcp: false,
            timeout_s: Some(secs),
            insecure_tls: None,
        }),
        ..service
    }
}

type Act<'a> = Box<dyn Fn() -> TestResult + 'a>;

/// Plays the supervisors during the readiness wait: the `n`th action runs at the `n`th
/// check for a cancel after `commits` services were committed. It never cancels.
struct Script<'a> {
    commits: usize,
    committed: AtomicUsize,
    polls: AtomicUsize,
    acts: Vec<Act<'a>>,
    waiting: Mutex<Vec<(ServiceName, Vec<ServiceName>)>>,
    log: CallbackLog,
}

impl<'a> Script<'a> {
    fn new(commits: usize, acts: Vec<Act<'a>>) -> Self {
        Self {
            commits,
            committed: AtomicUsize::new(0),
            polls: AtomicUsize::new(0),
            acts,
            waiting: Mutex::default(),
            log: CallbackLog::default(),
        }
    }

    fn waiting(&self) -> Vec<(ServiceName, Vec<ServiceName>)> {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl UpObserver for Script<'_> {
    fn planned(&self, _: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        Ok(())
    }
    fn committed(&self, _: &CommittedStep) -> Result<(), AppError> {
        self.committed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn ready(&self, _: &ServiceName, _: ReadinessOutcome) -> Result<(), AppError> {
        Ok(())
    }
    fn waiting(&self, service: &ServiceName, waits_for: &[ServiceName]) -> Result<(), AppError> {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((service.clone(), waits_for.to_vec()));
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        if self.committed.load(Ordering::SeqCst) >= self.commits {
            let poll = self.polls.fetch_add(1, Ordering::SeqCst);
            if let Some(act) = self.acts.get(poll) {
                self.log.record(act);
            }
        }
        Ok(false)
    }
}

fn options<'a>(script: &'a Script<'a>, wait_on_join: bool) -> UpOptions<'a> {
    UpOptions {
        observer: script,
        wait_on_join,
    }
}

/// The supervisor of `id` reports `event`.
fn reports(deps: &Deps, id: &InstanceId, event: InstanceEvent) -> TestResult {
    let _lock = deps.lock.project(&project())?;
    let mut inst = deps
        .store
        .instance(id)?
        .ok_or("the instance is not stored")?;
    inst.apply(event, deps.clock.now())?;
    deps.store.put_instance(&inst)?;
    Ok(())
}

/// The supervisor of `id` launches the held instance: no hold, a child, no outcome yet.
fn launches(deps: &Deps, id: &InstanceId) -> TestResult {
    let _lock = deps.lock.project(&project())?;
    let mut inst = deps
        .store
        .instance(id)?
        .ok_or("the instance is not stored")?;
    inst.hold = None;
    inst.child = Some(identity(900));
    deps.store.put_instance(&inst)?;
    Ok(())
}

/// The supervisor of `id` launches the held instance, and its child answers.
fn releases(deps: &Deps, id: &InstanceId) -> TestResult {
    launches(deps, id)?;
    reports(
        deps,
        id,
        InstanceEvent::Readiness(ReadinessOutcome::Answered),
    )
}

/// api = 1 and worker = 2 with readiness timeouts in seconds. The hold of the worker lasts
/// `api_timeout` + 5 s.
fn api_and_worker(api_timeout: u64, worker_timeout: u64) -> World {
    world(
        &[
            ready_in(ordered("api", 1), api_timeout),
            ready_in(ordered("worker", 2), worker_timeout),
        ],
        &[],
    )
}

#[test]
fn up_does_not_time_out_a_held_instance() -> TestResult {
    let world = api_and_worker(300, 30);
    let (deps, clock) = (world.deps(), world.clock().clone());
    let (api, worker) = (id_of("api"), id_of("worker"));
    let script = Script::new(
        2,
        vec![
            Box::new(|| {
                reports(
                    &deps,
                    &api,
                    InstanceEvent::Readiness(ReadinessOutcome::Answered),
                )
            }),
            Box::new(|| {
                clock.advance(Duration::from_secs(200));
                Ok(())
            }),
            Box::new(|| releases(&deps, &worker)),
        ],
    );

    let report = up_with(
        &deps,
        &req(MAIN, &["api", "worker"], Mode::Auto),
        &options(&script, false),
    )?;

    script.log.check()?;
    let services: Vec<_> = report.services.iter().map(|s| s.service.clone()).collect();
    assert_eq!(services, vec![name("api"), name("worker")]);
    assert_eq!(report.services[0].waited_for, vec![]);
    assert_eq!(report.services[1].waited_for, vec![name("api")]);
    assert_eq!(
        report.services[1].readiness,
        Some(ReadinessOutcome::Answered)
    );
    assert_eq!(hold_of(&world, "worker")?, None);
    Ok(())
}

#[test]
fn the_observer_hears_waiting_once() -> TestResult {
    let world = world(
        &[
            ordered("api", 1),
            ordered("zed", 1),
            ready_in(ordered("worker", 2), 30),
        ],
        &[],
    );
    let deps = world.deps();
    starting(&world, running(&world, "zed", MAIN, 300)?)?;
    starting(&world, running(&world, "api", MAIN, 100)?)?;
    starting(&world, running_variant(&world, "api", MAIN, 200, "test")?)?;
    let worker = id_of("worker");
    let script = Script::new(
        1,
        vec![
            Box::new(|| Ok(())),
            Box::new(|| Ok(())),
            Box::new(|| releases(&deps, &worker)),
        ],
    );

    up_with(
        &deps,
        &req(MAIN, &["worker"], Mode::Auto),
        &options(&script, false),
    )?;

    script.log.check()?;
    assert_eq!(script.polls.load(Ordering::SeqCst), 3);
    assert_eq!(
        script.waiting(),
        vec![(name("worker"), vec![name("api"), name("zed")])]
    );
    Ok(())
}

#[test]
fn a_later_service_starts_after_the_earlier_one_failed() -> TestResult {
    let world = api_and_worker(300, 30);
    let (deps, clock) = (world.deps(), world.clock().clone());
    let (api, worker) = (id_of("api"), id_of("worker"));
    let script = Script::new(
        2,
        vec![
            Box::new(|| {
                reports(
                    &deps,
                    &api,
                    InstanceEvent::Readiness(ReadinessOutcome::TimedOut),
                )
            }),
            Box::new(|| {
                clock.advance(Duration::from_secs(200));
                Ok(())
            }),
            Box::new(|| releases(&deps, &worker)),
        ],
    );

    let err = expect_err(up_with(
        &deps,
        &req(MAIN, &["api", "worker"], Mode::Auto),
        &options(&script, false),
    ))?;

    script.log.check()?;
    let AppError::Readiness {
        service, outcome, ..
    } = &err
    else {
        return Err(format!("not a readiness error: {err:?}").into());
    };
    assert_eq!(*service, name("api"));
    assert_eq!(*outcome, ReadinessOutcome::TimedOut);
    assert_eq!(
        script.waiting(),
        vec![(name("worker"), vec![name("api")])],
        "the worker was held for the api that failed"
    );
    assert_eq!(
        script.polls.load(Ordering::SeqCst),
        3,
        "the wait went on until the worker was launched"
    );
    let stored = world.stored(&worker)?;
    assert_eq!(stored.hold, None);
    assert!(stored.child.is_some());
    Ok(())
}

/// Checks that `result` is the timeout of the worker, and that the acts did not fail.
fn worker_timed_out(script: &Script<'_>, result: Result<UpReport, AppError>) -> TestResult {
    let err = expect_err(result)?;
    let AppError::Readiness {
        service, outcome, ..
    } = &err
    else {
        return Err(format!("not a readiness error: {err:?}").into());
    };
    assert_eq!(*service, name("worker"));
    assert_eq!(*outcome, ReadinessOutcome::TimedOut);
    script.log.check()
}

fn advances(clock: &FakeClock, secs: u64) -> Act<'_> {
    Box::new(move || {
        clock.advance(Duration::from_secs(secs));
        Ok(())
    })
}

#[test]
fn a_hold_that_outlives_its_limit_times_out_from_the_limit() -> TestResult {
    // The hold lasts 30 + 5 s and nobody launches the worker (its supervisor died). Its
    // deadline is `until` + 30 s + 5 s = 70 s after the start.
    let world = api_and_worker(30, 30);
    let (deps, clock) = (world.deps(), world.clock().clone());
    let api = id_of("api");
    let script = Script::new(
        2,
        vec![
            Box::new(|| {
                reports(
                    &deps,
                    &api,
                    InstanceEvent::Readiness(ReadinessOutcome::Answered),
                )
            }),
            advances(&clock, 69),
            Box::new(|| Ok(())),
            advances(&clock, 2),
        ],
    );

    let result = up_with(
        &deps,
        &req(MAIN, &["api", "worker"], Mode::Auto),
        &options(&script, false),
    );

    worker_timed_out(&script, result)?;
    assert_eq!(
        script.polls.load(Ordering::SeqCst),
        4,
        "no timeout before the deadline, one after it"
    );
    Ok(())
}

#[test]
fn the_deadline_of_a_released_instance_counts_from_the_release() -> TestResult {
    // Launched at the third poll with no answer yet: 35 s from then, not from the start.
    let world = api_and_worker(300, 30);
    let (deps, clock) = (world.deps(), world.clock().clone());
    let (api, worker) = (id_of("api"), id_of("worker"));
    let script = Script::new(
        2,
        vec![
            Box::new(|| {
                reports(
                    &deps,
                    &api,
                    InstanceEvent::Readiness(ReadinessOutcome::Answered),
                )
            }),
            advances(&clock, 200),
            Box::new(|| launches(&deps, &worker)),
            advances(&clock, 30),
            Box::new(|| Ok(())),
            advances(&clock, 6),
        ],
    );

    let result = up_with(
        &deps,
        &req(MAIN, &["api", "worker"], Mode::Auto),
        &options(&script, false),
    );

    worker_timed_out(&script, result)?;
    assert_eq!(
        script.polls.load(Ordering::SeqCst),
        6,
        "no timeout 30 s after the release, one 36 s after it"
    );
    Ok(())
}

#[test]
fn a_joined_held_instance_is_waited_for_with_wait_on_join() -> TestResult {
    let world = api_and_worker(300, 30);
    let deps = world.deps();
    let clock = world.clock().clone();
    let api = starting(&world, running(&world, "api", MAIN, 100)?)?;
    let mut held = starting(&world, running(&world, "worker", MAIN, 200)?)?;
    held.child = None;
    held.child_pgid = None;
    held.hold = Some(Hold {
        waits_for: vec![blocker_of(&api)],
        until: deps.clock.now().plus(Duration::from_secs(1000)),
    });
    hold(&world, &mut held, "session-a", HolderKind::Agent)?;
    let script = Script::new(
        1,
        vec![
            Box::new(|| Ok(())),
            Box::new(|| {
                clock.advance(Duration::from_secs(200));
                Ok(())
            }),
            Box::new(|| releases(&deps, &held.id)),
        ],
    );

    let report = up_with(
        &deps,
        &req(MAIN, &["worker"], Mode::Auto),
        &options(&script, true),
    )?;

    script.log.check()?;
    assert_eq!(report.services[0].action, UpAction::Joined);
    assert_eq!(report.services[0].waited_for, vec![name("api")]);
    assert_eq!(script.waiting(), vec![(name("worker"), vec![name("api")])]);
    Ok(())
}

/// `service` as it is after its child exited: Crashed, with an outcome.
#[track_caller]
fn crashed(world: &World, service: &str, pid: u32) -> TestResult<Instance> {
    let mut inst = running(world, service, MAIN, pid)?;
    inst.state = InstanceState::Crashed;
    inst.readiness = Some(ReadinessOutcome::Exited { code: Some(1) });
    world.store().put_instance(&inst)?;
    Ok(inst)
}

#[test]
fn two_crashed_instances_that_up_restarts_are_ordered() -> TestResult {
    let world = api_and_worker(30, 30);
    let (api, worker) = (
        crashed(&world, "api", 100)?,
        crashed(&world, "worker", 200)?,
    );
    let deps = world.deps();
    let script = Script::new(
        2,
        vec![
            Box::new(|| {
                let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
                assert_eq!(held.waits_for, vec![blocker_of(&api)]);
                assert_eq!(hold_of(&world, "api")?, None);
                assert_eq!(world.stored(&api.id)?.state, InstanceState::Restarting);
                reports(
                    &deps,
                    &api.id,
                    InstanceEvent::Readiness(ReadinessOutcome::Answered),
                )
            }),
            Box::new(|| releases(&deps, &worker.id)),
        ],
    );

    let report = up_with(
        &deps,
        &req(MAIN, &["api", "worker"], Mode::Auto),
        &options(&script, false),
    )?;

    script.log.check()?;
    assert_eq!(report.services[0].action, UpAction::RestartedCrashed);
    assert_eq!(report.services[1].action, UpAction::RestartedCrashed);
    assert_eq!(report.services[1].waited_for, vec![name("api")]);
    Ok(())
}

#[test]
fn a_new_instance_is_held_for_a_crashed_one_that_up_restarts() -> TestResult {
    let world = api_and_worker(30, 30);
    let api = crashed(&world, "api", 100)?;
    let deps = world.deps();
    let worker = id_of("worker");
    let script = Script::new(
        2,
        vec![
            Box::new(|| {
                let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
                assert_eq!(held.waits_for, vec![blocker_of(&api)]);
                reports(
                    &deps,
                    &api.id,
                    InstanceEvent::Readiness(ReadinessOutcome::Answered),
                )
            }),
            Box::new(|| releases(&deps, &worker)),
        ],
    );

    up_with(
        &deps,
        &req(MAIN, &["api", "worker"], Mode::Auto),
        &options(&script, false),
    )?;

    script.log.check()
}

#[test]
fn a_joined_held_instance_is_waited_for_without_wait_on_join() -> TestResult {
    let world = api_and_worker(300, 30);
    let deps = world.deps();
    let api = starting(&world, running(&world, "api", MAIN, 100)?)?;
    let mut held = starting(&world, running(&world, "worker", MAIN, 200)?)?;
    held.child = None;
    held.child_pgid = None;
    held.hold = Some(Hold {
        waits_for: vec![blocker_of(&api)],
        until: deps.clock.now().plus(Duration::from_secs(1000)),
    });
    hold(&world, &mut held, "session-a", HolderKind::Agent)?;
    let script = Script::new(1, Vec::new());

    let report = up_with(
        &deps,
        &req(MAIN, &["worker"], Mode::Auto),
        &options(&script, false),
    )?;

    script.log.check()?;
    assert_eq!(report.services[0].action, UpAction::Joined);
    assert_eq!(report.services[0].waited_for, vec![name("api")]);
    assert_eq!(report.services[0].readiness, None);
    assert_eq!(script.waiting(), vec![(name("worker"), vec![name("api")])]);
    assert_eq!(script.polls.load(Ordering::SeqCst), 1, "one turn, no wait");
    Ok(())
}
