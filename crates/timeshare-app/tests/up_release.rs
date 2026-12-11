#![cfg(feature = "testing")]
//! A failed `up` removes its claim from the dependencies that it added only for the
//! services that did not come up.

mod common;

use common::{MAIN, hold, name, project, req, running, svc, world};
use std::collections::BTreeSet;
use timeshare_app::config::ServiceConfig;
use timeshare_app::error::{AppError, Released};
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{CallbackLog, FakeSessions, TestResult, World, expect_err};
use timeshare_app::usecases::up::{UpReport, up};
use timeshare_domain::claim::Claim;
use timeshare_domain::ids::{InstanceId, InstanceKey, ServiceName};
use timeshare_domain::instance::{Instance, InstanceEvent, InstanceState, ReadinessOutcome};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{HolderKind, SessionKey};

fn id_of(service: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), MAIN.into(), 0).id()
}

fn caller_key() -> SessionKey {
    FakeSessions::default_caller().key()
}

fn needs(service: &str, deps: &[&str]) -> ServiceConfig {
    ServiceConfig {
        depends_on: deps.iter().map(|d| name(d)).collect(),
        ..svc(service)
    }
}

/// Plays the supervisor of each spawned instance of `ready`: it reports the child
/// answering. The other instances never answer, so they time out.
#[must_use]
fn play(world: &World, ready: &[&str]) -> CallbackLog {
    let ready: BTreeSet<InstanceId> = ready.iter().map(|s| id_of(s)).collect();
    let deps = world.deps();
    let clock = world.clock().clone();
    let played = CallbackLog::default();
    let log = played.clone();
    world
        .spawner()
        .on_spawn_supervisor(Box::new(move |id: &InstanceId| {
            if !ready.contains(id) {
                return;
            }
            clock.hold_sleeps();
            let (deps, clock, id, log) = (deps.clone(), clock.clone(), id.clone(), log.clone());
            std::thread::spawn(move || {
                log.record(|| {
                    let _lock = deps.lock.project(&project())?;
                    let mut inst = deps
                        .store
                        .instance(&id)?
                        .ok_or("the spawned instance is not stored")?;
                    let event = InstanceEvent::Readiness(ReadinessOutcome::Answered);
                    inst.apply(event, deps.clock.now())?;
                    deps.store.put_instance(&inst)?;
                    Ok(())
                });
                clock.release_sleeps();
            });
        }));
    played
}

/// The service that failed and what the call released.
#[track_caller]
fn failure(result: Result<UpReport, AppError>) -> TestResult<(ServiceName, Vec<Released>)> {
    let err = expect_err(result)?;
    let AppError::Readiness {
        service, released, ..
    } = err
    else {
        return Err(format!("not a readiness error: {err:?}").into());
    };
    Ok((service, released))
}

#[track_caller]
fn holds(world: &World, service: &str, key: &SessionKey) -> TestResult<bool> {
    Ok(world.stored(&id_of(service))?.held_by(key))
}

fn api_web() -> World {
    world(&[svc("api"), needs("web", &["api"])], &[])
}

#[test]
fn a_dependency_added_for_a_failed_service_is_released() -> TestResult {
    let world = api_web();
    let played = play(&world, &["api"]);

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    let api = world.stored(&id_of("api"))?;
    let stops_at = world.deps().clock.now().plus(api.linger);
    assert!(!api.linger.is_zero());
    assert_eq!(
        released,
        vec![Released {
            service: name("api"),
            instance: id_of("api"),
            stops_at: Some(stops_at),
            failed: false,
        }]
    );
    assert!(!holds(&world, "api", &caller_key())?);
    assert!(holds(&world, "web", &caller_key())?);
    played.check()
}

#[test]
fn a_dependency_that_failed_itself_is_released() -> TestResult {
    let world = api_web();
    let played = play(&world, &[]);

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("api"));
    let released: Vec<ServiceName> = released.into_iter().map(|r| r.service).collect();
    assert_eq!(released, vec![name("api")]);
    assert!(!holds(&world, "api", &caller_key())?);
    played.check()
}

#[test]
fn a_dependency_that_a_ready_named_service_needs_is_kept() -> TestResult {
    let world = world(
        &[
            svc("api"),
            needs("web", &["api"]),
            needs("worker", &["api"]),
        ],
        &[],
    );
    let played = play(&world, &["api", "worker"]);

    let result = up(&world.deps(), &req(MAIN, &["web", "worker"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(released, Vec::new());
    assert!(holds(&world, "api", &caller_key())?);
    played.check()
}

#[test]
fn a_dependency_of_a_dependency_that_a_ready_named_service_needs_is_kept() -> TestResult {
    let world = world(
        &[
            svc("db"),
            needs("api", &["db"]),
            needs("web", &["api"]),
            needs("worker", &["api"]),
        ],
        &[],
    );
    let played = play(&world, &["db", "api", "worker"]);

    let result = up(&world.deps(), &req(MAIN, &["web", "worker"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(released, Vec::new());
    assert!(holds(&world, "api", &caller_key())?);
    assert!(holds(&world, "db", &caller_key())?);
    played.check()
}

#[test]
fn a_claim_from_before_this_up_is_kept() -> TestResult {
    let world = api_web();
    let mut api = running(&world, "api", MAIN, 100)?;
    api.holders.push(Claim {
        session: caller_key(),
        since: world.deps().clock.now(),
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&api)?;
    let played = play(&world, &[]);

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(released, Vec::new());
    assert!(holds(&world, "api", &caller_key())?);
    played.check()
}

#[test]
fn a_named_service_that_started_is_kept() -> TestResult {
    let world = api_web();
    let played = play(&world, &["api"]);

    let result = up(&world.deps(), &req(MAIN, &["api", "web"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(released, Vec::new());
    assert!(holds(&world, "api", &caller_key())?);
    played.check()
}

#[test]
fn another_holder_gives_no_stop_time() -> TestResult {
    let world = api_web();
    let mut api: Instance = running(&world, "api", MAIN, 100)?;
    hold(&world, &mut api, "session-b", HolderKind::Agent)?;
    let played = play(&world, &[]);

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(
        released,
        vec![Released {
            service: name("api"),
            instance: id_of("api"),
            stops_at: None,
            failed: false,
        }]
    );
    let stored = world.stored(&id_of("api"))?;
    assert!(!stored.held_by(&caller_key()));
    assert_eq!(stored.holders.len(), 1, "the other session keeps its claim");
    played.check()
}

#[test]
fn up_with_no_names_releases_nothing() -> TestResult {
    let world = api_web();
    let played = play(&world, &["api"]);

    let result = up(&world.deps(), &req(MAIN, &[], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(released, Vec::new());
    assert!(holds(&world, "api", &caller_key())?);
    played.check()
}

/// The supervisor of each spawned instance of `service` reports its child exiting with 1.
#[must_use]
fn crash(world: &World, service: &str) -> CallbackLog {
    let target = id_of(service);
    let deps = world.deps();
    let clock = world.clock().clone();
    let played = CallbackLog::default();
    let log = played.clone();
    world
        .spawner()
        .on_spawn_supervisor(Box::new(move |id: &InstanceId| {
            if *id != target {
                return;
            }
            clock.hold_sleeps();
            let (deps, clock, id, log) = (deps.clone(), clock.clone(), id.clone(), log.clone());
            std::thread::spawn(move || {
                log.record(|| {
                    let _lock = deps.lock.project(&project())?;
                    let mut inst = deps
                        .store
                        .instance(&id)?
                        .ok_or("the spawned instance is not stored")?;
                    let event = InstanceEvent::ChildExited { code: Some(1) };
                    inst.apply(event, deps.clock.now())?;
                    deps.store.put_instance(&inst)?;
                    Ok(())
                });
                clock.release_sleeps();
            });
        }));
    played
}

#[test]
fn a_dependency_that_crashed_is_released_and_does_not_stay_up() -> TestResult {
    let world = api_web();
    let played = crash(&world, "api");

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    let (_, released) = failure(result)?;
    assert_eq!(
        released,
        vec![Released {
            service: name("api"),
            instance: id_of("api"),
            stops_at: None,
            failed: true,
        }]
    );
    assert_eq!(released[0].line(), "api released");
    played.check()
}

#[test]
fn a_dependency_that_timed_out_with_a_live_child_stays_up() -> TestResult {
    let world = api_web();
    let api = Instance {
        state: InstanceState::Starting,
        readiness: Some(ReadinessOutcome::TimedOut),
        last_ready_at: None,
        ..running(&world, "api", MAIN, 100)?
    };
    world.store().put_instance(&api)?;

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    let (service, released) = failure(result)?;
    assert_eq!(service, name("web"));
    assert_eq!(released.len(), 1);
    assert!(!released[0].failed);
    assert!(released[0].stops_at.is_some());
    assert!(released[0].line().starts_with("api stays up until "));
    Ok(())
}
