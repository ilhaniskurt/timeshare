#![cfg(feature = "testing")]
//! The supervisor of a held instance: no child until the blockers are done or the time
//! limit of the hold is over.

mod common;

use common::{MAIN, running, svc, world};
use std::collections::BTreeSet;
use std::time::Duration;
use timeshare_app::config::{ReadyOverride, ServiceConfig};
use timeshare_app::ports::logs::LogSink;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::ports::process::ExitInfo;
use timeshare_app::ports::readiness::ProbeOnce;
use timeshare_app::ports::store::{StateStore, StoreError, SupervisorRequest};
use timeshare_app::testing::{TestResult, World};
use timeshare_app::usecases::supervise::{Next, Supervisor};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::Generation;
use timeshare_domain::instance::{
    Blocker, Hold, Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason,
};
use timeshare_domain::time::Timestamp;

const TICK: Duration = Duration::from_secs(15);
const LINGER: Duration = Duration::from_secs(600);

/// A building (Starting, no readiness) instance of `service`, with live processes.
#[track_caller]
fn building(world: &World, service: &str, pid: u32) -> TestResult<Instance> {
    let inst = Instance {
        state: InstanceState::Starting,
        readiness: None,
        last_ready_at: None,
        ..running(world, service, MAIN, pid)?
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

/// A Starting instance of `service` with no child that waits for `blockers` for `wait`.
#[track_caller]
fn held(
    world: &World,
    service: &str,
    blockers: &[&Instance],
    wait: Duration,
) -> TestResult<Instance> {
    let mut inst = running(world, service, MAIN, 500)?;
    world.exit_child(501, exited());
    let now = world.deps().clock.now();
    inst.state = InstanceState::Starting;
    inst.child = None;
    inst.child_pgid = None;
    inst.last_ready_at = None;
    inst.log_path = world.logs().path(&inst.id);
    inst.hold = Some(Hold {
        waits_for: blockers.iter().map(|b| blocker_of(b)).collect(),
        until: now.plus(wait),
    });
    world.store().put_instance(&inst)?;
    Ok(inst)
}

fn exited() -> ExitInfo {
    ExitInfo {
        code: Some(0),
        signal: None,
        usage: None,
    }
}

fn checked(world: &World) {
    world.store().require_project_lock(world.lock());
}

/// Stores a new state and readiness of `inst`, as its own supervisor would.
#[track_caller]
fn settle_blocker(
    world: &World,
    inst: &Instance,
    state: InstanceState,
    readiness: Option<ReadinessOutcome>,
) -> TestResult {
    let _lock = world.deps().lock.project(&inst.key.project)?;
    let mut now = world.stored(&inst.id)?;
    now.state = state;
    now.readiness = readiness;
    world.store().put_instance(&now)?;
    Ok(())
}

fn ready(world: &World, inst: &Instance) -> TestResult {
    settle_blocker(
        world,
        inst,
        InstanceState::Ready,
        Some(ReadinessOutcome::Answered),
    )
}

fn started_after_lines(world: &World, inst: &Instance) -> Vec<String> {
    world
        .logs()
        .lines(&inst.id)
        .into_iter()
        .filter(|l| l.contains("started after"))
        .collect()
}

fn no_signal(world: &World) {
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    assert_eq!(world.processes().killed(), Vec::<u32>::new());
    assert_eq!(world.processes().adopted_kills(), 0);
}

fn two_services() -> World {
    world(&[svc("api"), svc("worker")], &[])
}

#[test]
fn a_held_instance_has_no_child_after_boot() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();

    let sup = Supervisor::boot(&deps, &worker.id)?;

    assert_eq!(world.spawner().launches().len(), 0);
    assert!(sup.child().is_none());
    let now = world.stored(&worker.id)?;
    assert_eq!(now.state, InstanceState::Starting);
    assert_eq!(now.hold, worker.hold);
    assert!(
        sup.next_deadline() <= Duration::from_millis(250),
        "a held instance polls its blockers"
    );
    Ok(())
}

#[test]
fn it_launches_when_the_blocker_is_ready() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 0, "api is still building");

    ready(&world, &api)?;
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    assert!(sup.child().is_some());
    let now = world.stored(&worker.id)?;
    assert_eq!(now.hold, None);
    assert!(now.child.is_some());
    assert_eq!(started_after_lines(&world, &worker).len(), 0);

    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1, "launched once");
    Ok(())
}

#[test]
fn it_launches_when_the_blocker_failed_and_says_so() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    settle_blocker(
        &world,
        &api,
        InstanceState::Starting,
        Some(ReadinessOutcome::TimedOut),
    )?;
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&worker.id)?.hold, None);
    assert_eq!(
        started_after_lines(&world, &worker),
        ["[timeshare] started after api failed to become ready"]
    );
    Ok(())
}

#[test]
fn it_launches_when_the_blocker_exited_or_crashed_and_says_so() -> TestResult {
    for (state, readiness) in [
        (
            InstanceState::Starting,
            Some(ReadinessOutcome::Exited { code: Some(1) }),
        ),
        (InstanceState::Crashed, None),
    ] {
        let world = two_services();
        let api = building(&world, "api", 600)?;
        let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
        checked(&world);
        let deps = world.deps();
        let mut sup = Supervisor::boot(&deps, &worker.id)?;

        settle_blocker(&world, &api, state, readiness)?;
        assert_eq!(sup.poll_readiness(), Next::Continue);

        assert_eq!(world.spawner().launches().len(), 1, "{state:?}");
        assert_eq!(
            started_after_lines(&world, &worker),
            ["[timeshare] started after api failed to become ready"],
            "{state:?}"
        );
    }
    Ok(())
}

#[test]
fn it_launches_at_the_time_limit() -> TestResult {
    // A blocker whose supervisor died stays Starting for ever (Review Focus 1).
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    let until = world.stored(&worker.id)?.hold.ok_or("no hold")?.until;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    world.clock().set(Timestamp(until.0 - 1));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 0, "before the limit");

    world.clock().set(until);
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&worker.id)?.hold, None);
    assert_eq!(
        started_after_lines(&world, &worker),
        ["[timeshare] started after waiting 60 s for api"]
    );
    Ok(())
}

#[test]
fn the_limit_line_names_each_blocker_that_is_not_done_in_hold_order() -> TestResult {
    let world = world(&[svc("api"), svc("db"), svc("cache"), svc("worker")], &[]);
    let api = building(&world, "api", 600)?;
    let db = building(&world, "db", 700)?;
    let cache = building(&world, "cache", 800)?;
    let worker = held(
        &world,
        "worker",
        &[&db, &cache, &api],
        Duration::from_secs(90),
    )?;
    let until = world.stored(&worker.id)?.hold.ok_or("no hold")?.until;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;
    ready(&world, &cache)?;

    world.clock().set(until);
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(
        started_after_lines(&world, &worker),
        ["[timeshare] started after waiting 90 s for db, api"]
    );
    Ok(())
}

#[test]
fn the_failed_line_names_each_failed_blocker_in_hold_order() -> TestResult {
    let world = world(&[svc("api"), svc("db"), svc("worker")], &[]);
    let api = building(&world, "api", 600)?;
    let db = building(&world, "db", 700)?;
    let worker = held(&world, "worker", &[&db, &api], Duration::from_secs(90))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;
    for blocker in [&api, &db] {
        settle_blocker(
            &world,
            blocker,
            InstanceState::Starting,
            Some(ReadinessOutcome::TimedOut),
        )?;
    }

    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(
        started_after_lines(&world, &worker),
        ["[timeshare] started after db, api failed to become ready"]
    );
    Ok(())
}

#[test]
fn a_replaced_blocker_is_done() -> TestResult {
    // Review Focus 5: the id is taken by a new instance of another generation.
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    let replacement = Instance {
        generation: Generation("gen-1".into()),
        ..api.clone()
    };
    assert!(replacement.is_building());
    {
        let _lock = deps.lock.project(&api.key.project)?;
        world.store().delete_instance(&api.id)?;
        world.store().put_instance(&replacement)?;
    }
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&worker.id)?.hold, None);
    assert_eq!(started_after_lines(&world, &worker).len(), 0);
    Ok(())
}

#[test]
fn a_gone_blocker_is_done() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    {
        let _lock = deps.lock.project(&api.key.project)?;
        world.store().delete_instance(&api.id)?;
    }
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&worker.id)?.hold, None);
    Ok(())
}

#[test]
fn the_ready_timeout_counts_from_the_launch() -> TestResult {
    let worker_svc = ServiceConfig {
        ready: Some(ReadyOverride {
            http: None,
            tcp: false,
            timeout_s: Some(30),
            insecure_tls: None,
        }),
        ..svc("worker")
    };
    let world = world(&[svc("api"), worker_svc], &[]);
    // Something listens, so a missed deadline is `TimedOut` and no port retry.
    world.ports().set_listener(
        20000,
        Some(ListenerInfo {
            pid: None,
            cmd: None,
        }),
    );
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(100))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    world.clock().advance(Duration::from_secs(100));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1);
    let launched_at = deps.clock.now();

    world.readiness().script(20000, vec![ProbeOnce::Nothing]);
    world.clock().set(launched_at.plus(Duration::from_secs(29)));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.stored(&worker.id)?.readiness, None);

    world.clock().set(launched_at.plus(Duration::from_secs(30)));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(
        world.stored(&worker.id)?.readiness,
        Some(ReadinessOutcome::TimedOut)
    );
    Ok(())
}

#[test]
fn a_released_instance_counts_its_cold_start_from_the_launch() -> TestResult {
    let world = two_services().with_telemetry();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(100))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    world.clock().advance(Duration::from_secs(100));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    world.clock().advance(Duration::from_secs(2));
    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    assert_eq!(sup.poll_readiness(), Next::Continue);

    let now = world.stored(&worker.id)?;
    assert_eq!(now.state, InstanceState::Ready);
    assert_eq!(now.cold_ms, Some(2000));
    Ok(())
}

#[test]
fn stop_while_held_ends_stopped_with_no_signal() -> TestResult {
    // Review Focus 2.
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    {
        let _lock = deps.lock.project(&worker.key.project)?;
        world.store().put_request(
            &worker.id,
            &SupervisorRequest::Stop {
                generation: worker.generation.clone(),
                reason: StopReason::Requested,
            },
        )?;
    }
    assert_eq!(sup.on_request(), Next::Exit);

    assert!(world.store().instance(&worker.id)?.is_none());
    assert_eq!(
        world.event_kinds(&worker.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Requested
        })
    );
    assert_eq!(world.spawner().launches().len(), 0);
    no_signal(&world);
    Ok(())
}

#[test]
fn a_stop_signal_to_the_supervisor_while_held_ends_it() -> TestResult {
    // What the run loop does on SIGTERM: `request_stop`, then `on_request`.
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    assert_eq!(sup.request_stop(), Next::Continue);
    assert_eq!(sup.on_request(), Next::Exit);

    assert!(world.store().instance(&worker.id)?.is_none());
    assert_eq!(
        world.event_kinds(&worker.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Requested
        })
    );
    assert_eq!(world.spawner().launches().len(), 0);
    no_signal(&world);
    Ok(())
}

#[test]
fn linger_end_while_held_stops_it() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_hours(2))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    world.clock().advance(TICK);
    assert_eq!(sup.on_tick(), Next::Continue);
    let since = deps.clock.now();
    assert_eq!(world.stored(&worker.id)?.linger_since, Some(since));
    assert!(world.stored(&worker.id)?.hold.is_some());

    world.clock().set(since.plus(LINGER));
    assert_eq!(sup.on_tick(), Next::Exit);

    assert!(world.store().instance(&worker.id)?.is_none());
    assert_eq!(
        world.event_kinds(&worker.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::LingerEnded
        })
    );
    assert_eq!(world.spawner().launches().len(), 0);
    no_signal(&world);
    Ok(())
}

#[test]
fn restart_while_held_keeps_the_hold() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    {
        let _lock = deps.lock.project(&worker.key.project)?;
        world.store().put_request(
            &worker.id,
            &SupervisorRequest::Restart {
                generation: worker.generation.clone(),
                caps_off: BTreeSet::new(),
                by: None,
                note: None,
            },
        )?;
    }
    assert_eq!(sup.on_request(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 0);
    assert!(sup.child().is_none());
    assert_eq!(world.stored(&worker.id)?.hold, worker.hold);
    {
        let _lock = deps.lock.project(&worker.key.project)?;
        assert_eq!(
            world.store().take_request(&worker.id)?,
            None,
            "the request is consumed"
        );
    }

    ready(&world, &api)?;
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&worker.id)?.hold, None);

    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1, "launched once");
    Ok(())
}

#[test]
fn a_held_instance_in_restarting_launches_from_restarting() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    let mut restarting = world.stored(&worker.id)?;
    restarting.apply(InstanceEvent::RestartRequested, world.deps().clock.now())?;
    world.store().put_instance(&restarting)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;
    assert_eq!(world.spawner().launches().len(), 0);

    ready(&world, &api)?;
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    let now = world.stored(&worker.id)?;
    assert_eq!(now.hold, None);
    assert_eq!(now.state, InstanceState::Restarting);
    assert!(now.child.is_some());
    Ok(())
}

#[test]
fn a_child_exit_while_held_changes_nothing() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    assert_eq!(sup.on_child_exit(exited()), Next::Continue);

    let now = world.stored(&worker.id)?;
    assert_eq!(now.state, InstanceState::Starting);
    assert_eq!(now.hold, worker.hold);
    assert_eq!(world.event_kinds(&worker.id).len(), 0);
    Ok(())
}

#[test]
fn a_failed_and_an_open_blocker_at_the_limit_are_both_named() -> TestResult {
    let world = world(&[svc("api"), svc("db"), svc("worker")], &[]);
    let api = building(&world, "api", 600)?;
    let db = building(&world, "db", 700)?;
    let worker = held(&world, "worker", &[&api, &db], Duration::from_secs(60))?;
    let until = world.stored(&worker.id)?.hold.ok_or("no hold")?.until;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;
    settle_blocker(
        &world,
        &db,
        InstanceState::Starting,
        Some(ReadinessOutcome::TimedOut),
    )?;

    world.clock().set(until);
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(
        started_after_lines(&world, &worker),
        [
            "[timeshare] started after db failed to become ready",
            "[timeshare] started after waiting 60 s for api",
        ]
    );
    Ok(())
}

#[test]
fn linger_end_while_held_and_restarting_stops_it() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_hours(2))?;
    let mut restarting = world.stored(&worker.id)?;
    restarting.apply(InstanceEvent::RestartRequested, world.deps().clock.now())?;
    world.store().put_instance(&restarting)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;

    world.clock().advance(TICK);
    assert_eq!(sup.on_tick(), Next::Continue);
    let since = deps.clock.now();
    let lingering = world.stored(&worker.id)?;
    assert_eq!(lingering.linger_since, Some(since));
    assert_eq!(lingering.state, InstanceState::Restarting);

    world.clock().set(since.plus(LINGER));
    assert_eq!(sup.on_tick(), Next::Exit);

    assert!(world.store().instance(&worker.id)?.is_none());
    assert_eq!(
        world.event_kinds(&worker.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::LingerEnded
        })
    );
    assert_eq!(world.spawner().launches().len(), 0);
    no_signal(&world);
    Ok(())
}

#[test]
fn a_launch_failure_at_the_release_crashes_once() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = held(&world, "worker", &[&api], Duration::from_secs(60))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;
    world
        .logs()
        .fail_next_rotation(StoreError::Io("disk".into()));
    ready(&world, &api)?;

    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 0);
    let now = world.stored(&worker.id)?;
    assert_eq!(now.state, InstanceState::Crashed);
    assert_eq!(now.hold, None);
    assert_eq!(
        world.event_kinds(&worker.id).last(),
        Some(&EventKind::Crashed { code: None })
    );

    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 0, "no second attempt");
    assert_eq!(world.stored(&worker.id)?.state, InstanceState::Crashed);
    assert_eq!(
        world
            .event_kinds(&worker.id)
            .iter()
            .filter(|k| matches!(k, EventKind::Crashed { .. }))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn a_running_supervisor_holds_back_the_child_of_a_restart_with_a_hold() -> TestResult {
    let world = two_services();
    let api = building(&world, "api", 600)?;
    let worker = building(&world, "worker", 500)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &worker.id)?;
    assert_eq!(
        world.spawner().launches().len(),
        1,
        "no hold yet: it launched"
    );
    {
        // As `up` commits a restart of it: Restarting, a hold, then the request.
        let _lock = deps.lock.project(&worker.key.project)?;
        let mut now = world.stored(&worker.id)?;
        now.state = InstanceState::Restarting;
        now.readiness = None;
        now.hold = Some(Hold {
            waits_for: vec![blocker_of(&api)],
            until: deps.clock.now().plus(Duration::from_secs(60)),
        });
        world.store().put_instance(&now)?;
        world.store().put_request(
            &worker.id,
            &SupervisorRequest::Restart {
                generation: worker.generation.clone(),
                caps_off: BTreeSet::new(),
                by: None,
                note: None,
            },
        )?;
    }

    assert_eq!(sup.on_request(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1, "the child stays back");
    assert!(world.stored(&worker.id)?.hold.is_some());
    assert_eq!(
        world.processes().terminated().len(),
        1,
        "the old child ended"
    );
    assert!(
        sup.next_deadline() <= Duration::from_millis(250),
        "the hold is polled again"
    );
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1, "api is still building");

    ready(&world, &api)?;
    assert_eq!(sup.poll_readiness(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 2);
    assert_eq!(world.stored(&worker.id)?.hold, None);
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 2, "launched once");
    Ok(())
}
