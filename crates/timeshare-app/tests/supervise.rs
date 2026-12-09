#![cfg(feature = "testing")]
//! The supervisor step API, driven one step at a time against the fakes.

mod common;

use common::{
    MAIN, grant, hold, identity, pay, running, running_variant, svc, with_variant, world,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use timeshare_app::config::{ServiceConfig, Toggle, VariantService};
use timeshare_app::ports::logs::LogSink;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::ports::process::{ExitInfo, SignalError};
use timeshare_app::ports::readiness::ProbeOnce;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::runtime::StopSignal;
use timeshare_app::testing::{self, CallbackLog, FAKE_BOOT, TestResult, World};
use timeshare_app::usecases::supervise::{Next, Supervisor};
use timeshare_domain::claim::Claim;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{CapabilityName, Generation, ServiceName, SessionId};
use timeshare_domain::instance::{
    Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason, VariantOrigin,
};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;

const TICK: Duration = Duration::from_secs(15);
const LINGER: Duration = Duration::from_secs(600);

/// A Starting instance of `service` in MAIN on port 20000, with no child yet.
#[track_caller]
fn starting(world: &World, service: &str) -> TestResult<Instance> {
    starting_in(world, service, None)
}

/// Like [`starting`], in the variant `variant` when it is given.
#[track_caller]
fn starting_in(world: &World, service: &str, variant: Option<&str>) -> TestResult<Instance> {
    let mut inst = match variant {
        Some(v) => running_variant(world, service, MAIN, 500, v)?,
        None => running(world, service, MAIN, 500)?,
    };
    world.exit_child(501, exited());
    inst.state = InstanceState::Starting;
    inst.child = None;
    inst.child_pgid = None;
    inst.last_ready_at = None;
    inst.url = "http://localhost:20000".into();
    inst.log_path = world.logs().path(&inst.id);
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

fn argv_port(world: &World, launch: usize) -> String {
    world.spawner().launches()[launch].0.argv[2].clone()
}

fn checked(world: &World) {
    world.store().require_project_lock(world.lock());
}

fn stop(inst: &Instance, reason: StopReason) -> SupervisorRequest {
    SupervisorRequest::Stop {
        generation: inst.generation.clone(),
        reason,
    }
}

fn restart(inst: &Instance, caps_off: &[&str]) -> SupervisorRequest {
    SupervisorRequest::Restart {
        generation: inst.generation.clone(),
        caps_off: caps_off
            .iter()
            .map(|c| CapabilityName((*c).into()))
            .collect(),
        by: None,
        note: None,
    }
}

/// Answers the next probe and moves the instance to Ready.
fn make_ready(world: &World, sup: &mut Supervisor<'_>) {
    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    assert_eq!(sup.poll_readiness(), Next::Continue);
}

fn tick(world: &World, sup: &mut Supervisor<'_>) -> Next {
    world.clock().advance(TICK);
    sup.on_tick()
}

#[test]
fn boot_launches_rendered_child_and_records_identity() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let sup = Supervisor::boot(&deps, &inst.id)?;

    let launches = world.spawner().launches();
    assert_eq!(launches.len(), 1);
    let (launch, log) = &launches[0];
    assert_eq!(launch.argv, ["fake-server", "--port", "20000"]);
    assert_eq!(launch.cwd, std::path::PathBuf::from(MAIN));
    assert_eq!(log, &world.logs().path(&inst.id));

    let child = sup.child().ok_or("child launched")?.clone();
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Starting);
    assert_eq!(now.child, Some(child.identity.clone()));
    assert_eq!(now.child_pgid, Some(child.pgid));
    assert_eq!(now.generation, inst.generation);
    assert!(sup.next_deadline() <= Duration::from_millis(250));
    Ok(())
}

#[test]
fn readiness_answered_marks_ready_and_records_fingerprint() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world
        .readiness()
        .script(20000, vec![ProbeOnce::Nothing, ProbeOnce::Answered]);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Starting);
    assert_eq!(world.stored(&inst.id)?.readiness, None);

    world.clock().advance(Duration::from_millis(250));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Ready);
    assert_eq!(now.readiness, Some(ReadinessOutcome::Answered));
    assert_eq!(now.last_ready_at, Some(deps.clock.now()));
    assert_eq!(
        now.fingerprint_at_ready.map(|f| f.full),
        Some(format!("fp-{MAIN}"))
    );
    assert_eq!(
        world.event_kinds(&inst.id),
        [EventKind::Ready {
            outcome: ReadinessOutcome::Answered
        }]
    );
    assert_eq!(
        sup.next_deadline(),
        TICK.checked_sub(Duration::from_millis(250))
            .ok_or("duration underflow")?
    );
    Ok(())
}

#[test]
fn readiness_deadline_listening_vs_timed_out() -> TestResult {
    // The runtime's readiness timeout is 5 s.
    for (last, outcome, state) in [
        (
            ProbeOnce::Listening,
            ReadinessOutcome::Listening,
            InstanceState::Ready,
        ),
        (
            ProbeOnce::Nothing,
            ReadinessOutcome::TimedOut,
            InstanceState::Starting,
        ),
    ] {
        let world = world(&[svc("web")], &[]);
        let inst = starting(&world, "web")?;
        checked(&world);
        // Something listens on the port, so a timeout is not a WSL port problem.
        world.ports().set_listener(
            20000,
            Some(ListenerInfo {
                pid: None,
                cmd: None,
            }),
        );
        world.readiness().script(20000, vec![last]);
        let deps = world.deps();
        let mut sup = Supervisor::boot(&deps, &inst.id)?;

        assert_eq!(sup.poll_readiness(), Next::Continue);
        assert_eq!(world.stored(&inst.id)?.readiness, None, "{last:?}");
        world.clock().advance(Duration::from_secs(5));
        assert_eq!(sup.poll_readiness(), Next::Continue);
        let now = world.stored(&inst.id)?;
        assert_eq!(now.state, state, "{last:?}");
        assert_eq!(now.readiness, Some(outcome), "{last:?}");
        assert_eq!(
            world.event_kinds(&inst.id),
            [EventKind::Ready { outcome }],
            "{last:?}"
        );
        assert_eq!(world.spawner().launches().len(), 1, "no retry");
    }
    Ok(())
}

#[test]
fn late_answer_after_timeout_marks_ready() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world.ports().set_listener(
        20000,
        Some(ListenerInfo {
            pid: None,
            cmd: None,
        }),
    );
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    world.clock().advance(Duration::from_secs(5));
    sup.poll_readiness();
    assert_eq!(
        world.stored(&inst.id)?.readiness,
        Some(ReadinessOutcome::TimedOut)
    );
    assert_eq!(sup.next_deadline(), Duration::from_secs(5));

    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(
        world.stored(&inst.id)?.state,
        InstanceState::Starting,
        "the next probe is 5 s after the timeout"
    );

    world.clock().advance(Duration::from_secs(5));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Ready);
    assert_eq!(now.readiness, Some(ReadinessOutcome::Answered));
    assert!(now.fingerprint_at_ready.is_some());
    Ok(())
}

#[test]
fn child_exit_marks_crashed_supervisor_continues() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pid = sup.child().ok_or("no child")?.identity.pid;
    world.logs().append(&inst.id, "boom: unhandled exception");
    let info = ExitInfo {
        code: Some(3),
        signal: None,
        usage: None,
    };
    world.exit_child(pid, info);

    assert_eq!(sup.on_child_exit(info), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Crashed);
    assert_eq!(now.exit_code, Some(3));
    assert_eq!(
        now.readiness,
        Some(ReadinessOutcome::Exited { code: Some(3) })
    );
    assert_eq!(
        world.event_kinds(&inst.id),
        [EventKind::Crashed { code: Some(3) }]
    );
    assert_eq!(world.spawner().launches().len(), 1, "not restarted");

    // Holder checks go on: no holder, so the linger starts.
    assert_eq!(tick(&world, &mut sup), Next::Continue);
    assert!(world.stored(&inst.id)?.linger_since.is_some());
    Ok(())
}

#[test]
fn every_tick_checks_whether_the_log_needs_rotating() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let before = world.logs().rotation_checks(&inst.id);

    sup.on_tick();
    sup.on_tick();

    assert_eq!(world.logs().rotation_checks(&inst.id), before + 2);
    Ok(())
}

#[test]
fn stop_uses_the_plan_stop_signal() -> TestResult {
    // The fake runtime plans SIGINT when the entry says so, as the dotnet adapter does.
    let mut web = svc("web");
    web.entry.insert("stop_signal".into(), "int".into());
    let world = world(&[web], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let pgid = sup.child().ok_or("no child")?.pgid;

    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }
    assert_eq!(sup.on_request(), Next::Exit);
    assert_eq!(world.processes().stop_signals(), [(pgid, StopSignal::Int)]);
    assert_eq!(world.processes().killed(), Vec::<u32>::new());
    Ok(())
}

#[test]
fn no_live_holders_starts_linger_then_stops() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let pgid = sup.child().ok_or("no child")?.pgid;

    assert_eq!(sup.on_tick(), Next::Continue, "not due yet");
    assert_eq!(world.stored(&inst.id)?.linger_since, None);

    assert_eq!(tick(&world, &mut sup), Next::Continue);
    let since = deps.clock.now();
    assert_eq!(world.stored(&inst.id)?.linger_since, Some(since));
    assert!(world.event_kinds(&inst.id).contains(&EventKind::Lingering {
        until: since.plus(LINGER)
    }));
    assert_eq!(sup.next_deadline(), TICK);

    world.clock().set(Timestamp(since.plus(LINGER).0 - 1));
    assert_eq!(sup.on_tick(), Next::Continue);
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    world.clock().set(since.plus(LINGER));
    assert_eq!(sup.on_tick(), Next::Exit);
    assert_eq!(world.processes().terminated(), [pgid]);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::LingerEnded
        })
    );
    Ok(())
}

#[test]
fn new_holder_cancels_linger() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    assert_eq!(tick(&world, &mut sup), Next::Continue);
    assert!(world.stored(&inst.id)?.linger_since.is_some());

    let mut now = world.stored(&inst.id)?;
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let _sessions = deps.lock.sessions()?;
        hold(&world, &mut now, "s2", HolderKind::Agent)?;
    }
    assert_eq!(tick(&world, &mut sup), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.linger_since, None);
    assert_eq!(now.holders.len(), 1);

    world.clock().advance(LINGER);
    assert_eq!(sup.on_tick(), Next::Continue);
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    Ok(())
}

#[test]
fn parked_holder_does_not_keep_alive() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = starting(&world, "web")?;
    let now = world.deps().clock.now();
    let long_ago = Timestamp(now.0 - 31 * 60 * 1000);
    let anchor = identity(77);
    world.processes().add_live(anchor.clone());
    let parked = SessionKey::Anchor {
        pid: anchor.pid,
        start_ticks: anchor.start_ticks,
        boot_id: anchor.boot_id.clone(),
    };
    let released = SessionKey::Id(SessionId("gone".into()));
    for (key, anchor) in [(parked.clone(), Some(anchor)), (released, None)] {
        world.store().put_session(&Session {
            session_id: SessionId("x".into()),
            label: "x".into(),
            anchor,
            activity: Activity::Idle { since: long_ago },
            ..testing::session(key.clone(), long_ago)
        })?;
        inst.holders.push(Claim {
            session: key,
            since: long_ago,
            note: None,
            mismatch: None,
            event_cursor: 0,
            rss_at_join: None,
        });
    }
    world.store().put_instance(&inst)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(tick(&world, &mut sup), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert!(now.linger_since.is_some(), "a parked holder does not count");
    let holders: Vec<_> = now.holders.iter().map(|c| c.session.clone()).collect();
    assert_eq!(holders, [parked], "the released claim is removed");
    let evs = world.event_kinds(&inst.id);
    assert_eq!(evs[0], EventKind::HolderLeft);
    assert!(matches!(evs[1], EventKind::Lingering { .. }));
    Ok(())
}

#[test]
fn stop_request_with_wrong_generation_ignored() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let before = world.stored(&inst.id)?;
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let old = SupervisorRequest::Stop {
            generation: Generation("gen-old".into()),
            reason: StopReason::Requested,
        };
        world.store().put_request(&inst.id, &old)?;
    }

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.stored(&inst.id)?, before);
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    Ok(())
}

#[test]
fn stop_sequence_term_then_kill_then_verify() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let pgid = sup.child().ok_or("no child")?.pgid;
    world.processes().set_stubborn(pgid);
    world.logs().append(&inst.id, "serving");
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }
    let begin = deps.clock.now();

    assert_eq!(sup.on_request(), Next::Exit);
    assert_eq!(world.processes().terminated(), [pgid]);
    assert_eq!(world.processes().killed(), [pgid]);
    assert_eq!(world.processes().adopted_kills(), 1);
    assert!(deps.clock.now().since(begin) >= deps.settings.stop_grace);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert!(world.logs().lines(&inst.id).contains(&"serving".to_owned()));
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Requested
        })
    );
    Ok(())
}

#[test]
fn restart_keeps_port_and_holders_applies_caps_off() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![pay()];
    web.without.insert(
        pay(),
        Toggle {
            env: BTreeMap::from([("PAY".into(), "off".into())]),
            args: Vec::new(),
        },
    );
    let world = world(&[web], &[("pay", 2)]);
    let mut inst = starting(&world, "web")?;
    grant(&world, &mut inst, "pay")?;
    hold(&world, &mut inst, "s1", HolderKind::Agent)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let old = sup.child().ok_or("no child")?.clone();
    assert!(!world.spawner().launches()[0].0.env.contains_key("PAY"));
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        // `gone` is a capability the service no longer lists.
        let req = restart(&inst, &["pay", "gone"]);
        world.store().put_request(&inst.id, &req)?;
    }

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.processes().terminated(), [old.pgid]);
    let launches = world.spawner().launches();
    assert_eq!(launches.len(), 2);
    assert_eq!(argv_port(&world, 1), "20000");
    assert_eq!(launches[1].0.env.get("PAY"), Some(&"off".to_owned()));
    let new = sup.child().ok_or("no child")?.clone();
    assert_ne!(new, old);

    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Restarting);
    assert_eq!(now.port, 20000);
    assert_eq!(now.holders, inst.holders);
    assert_eq!(now.child, Some(new.identity));
    assert!(!now.capabilities[&pay()].on);
    let caps: BTreeSet<_> = now.capabilities.keys().cloned().collect();
    assert_eq!(caps, BTreeSet::from([pay()]), "unlisted caps_off ignored");

    world.clock().advance(Duration::from_millis(250));
    make_ready(&world, &mut sup);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn each_launch_records_the_config_hash_of_the_checkout_now() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let first = svc("web").launch_hash();
    assert_eq!(world.stored(&inst.id)?.config_hash, Some(first.clone()));
    make_ready(&world, &mut sup);

    // The checkout's config changes while the instance runs, then a restart relaunches it.
    let mut loaded = deps
        .config
        .load(MAIN.as_ref(), &deps.runtimes)?
        .ok_or("no config for the checkout")?;
    let web = loaded
        .config
        .services
        .get_mut(&ServiceName("web".into()))
        .ok_or("no service web")?;
    web.env.insert("MODE".into(), "edited".into());
    let second = web.launch_hash();
    world.config().set(MAIN, loaded);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        world.store().put_request(&inst.id, &restart(&inst, &[]))?;
    }
    assert_eq!(sup.on_request(), Next::Continue);

    assert_ne!(first, second);
    assert_eq!(world.stored(&inst.id)?.config_hash, Some(second));
    let launches = world.spawner().launches();
    assert_eq!(launches[1].0.env.get("MODE"), Some(&"edited".to_owned()));
    Ok(())
}

#[test]
fn restart_uses_the_plan_stop_signal() -> TestResult {
    let mut web = svc("web");
    web.entry.insert("stop_signal".into(), "int".into());
    let world = world(&[web], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let old = sup.child().ok_or("no child")?.pgid;
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = restart(&inst, &[]);
        world.store().put_request(&inst.id, &req)?;
    }

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.processes().stop_signals(), [(old, StopSignal::Int)]);
    assert_eq!(world.spawner().launches().len(), 2, "relaunched");
    Ok(())
}

#[test]
fn relaunch_with_a_log_failure_crashes_instead_of_waiting() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = restart(&inst, &[]);
        world.store().put_request(&inst.id, &req)?;
    }
    world
        .logs()
        .fail_next_rotation(timeshare_app::ports::store::StoreError::Io("disk".into()));

    assert_eq!(sup.on_request(), Next::Continue);

    assert_eq!(world.spawner().launches().len(), 1, "not relaunched");
    let after = world.stored(&inst.id)?;
    assert_eq!(after.state, InstanceState::Crashed, "not left Restarting");
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Crashed { code: None })
    );
    Ok(())
}

#[test]
fn conflict_pattern_exit_retries_once_on_new_port_and_records_bad_port() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    world
        .logs()
        .append(&inst.id, "listen EADDRINUSE before this launch");
    checked(&world);
    // Bad-port writes panic without the ports lock.
    world.store().require_project_lock(world.lock());
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pid = sup.child().ok_or("no child")?.identity.pid;
    world.logs().append(
        &inst.id,
        "Error: listen EADDRINUSE: address already in use :::20000",
    );
    let info = ExitInfo {
        code: Some(1),
        signal: None,
        usage: None,
    };
    world.exit_child(pid, info);

    assert_eq!(sup.on_child_exit(info), Next::Continue);
    let now = deps.clock.now();
    assert_eq!(world.store().bad_ports(now)?, BTreeSet::from([20000]));
    assert!(
        world
            .store()
            .bad_ports(now.plus(Duration::from_secs(3600)))?
            .is_empty(),
        "marked bad for one hour"
    );
    let stored_now = world.stored(&inst.id)?;
    assert_eq!(stored_now.port, 20001);
    assert_eq!(stored_now.url, "http://localhost:20001");
    assert_eq!(stored_now.state, InstanceState::Starting);
    assert_eq!(stored_now.readiness, None);
    assert_eq!(world.spawner().launches().len(), 2);
    assert_eq!(argv_port(&world, 1), "20001");
    assert_eq!(
        stored_now.child,
        Some(sup.child().ok_or("no child")?.identity.clone())
    );
    assert!(world.logs().lines(&inst.id).contains(
        &"[timeshare] port 20000 unusable (held outside WSL?), retrying on 20001".to_owned()
    ));
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    Ok(())
}

#[test]
fn second_conflict_does_not_retry() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let info = ExitInfo {
        code: Some(1),
        signal: None,
        usage: None,
    };
    for _ in 0..2 {
        let pid = sup.child().ok_or("no child")?.identity.pid;
        world.logs().append(&inst.id, "Error: listen EADDRINUSE");
        world.exit_child(pid, info);
        assert_eq!(sup.on_child_exit(info), Next::Continue);
    }

    assert_eq!(world.spawner().launches().len(), 2);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Crashed);
    assert_eq!(now.port, 20001);
    assert_eq!(
        world.event_kinds(&inst.id),
        [EventKind::Crashed { code: Some(1) }]
    );
    Ok(())
}

#[test]
fn timed_out_without_listener_retries_on_new_port() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let old = sup.child().ok_or("no child")?.pgid;
    world.clock().advance(Duration::from_secs(5));

    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.processes().terminated(), [old]);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.port, 20001);
    assert_eq!(now.readiness, None);
    assert_eq!(argv_port(&world, 1), "20001");
    assert!(world.store().bad_ports(deps.clock.now())?.contains(&20000));
    Ok(())
}

#[test]
fn stopped_instance_frees_slots_with_event() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![pay(), CapabilityName("dbg".into())];
    let world = world(&[web], &[("pay", 1), ("dbg", 1)]);
    let mut inst = starting(&world, "web")?;
    grant(&world, &mut inst, "pay")?;
    inst.capabilities.insert(
        CapabilityName("dbg".into()),
        timeshare_domain::capability::Grant {
            on: false,
            granted_at: None,
        },
    );
    world.store().put_instance(&inst)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }

    assert_eq!(sup.on_request(), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    let evs = world.event_kinds(&inst.id);
    assert_eq!(
        evs[evs.len() - 2..],
        [
            EventKind::Stopped {
                reason: StopReason::Requested
            },
            EventKind::CapabilitySlotFreed { cap: pay() },
        ]
    );
    Ok(())
}

#[test]
fn foreign_generation_exits_without_touching_processes() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    // Our child is gone; a new generation of the instance runs its own child.
    world.exit_child(sup.child().ok_or("no child")?.identity.pid, exited());
    world.processes().add_live(identity(700));
    world.processes().add_group(700);
    let mut foreign = world.stored(&inst.id)?;
    foreign.generation = Generation("gen-other".into());
    foreign.child = Some(identity(700));
    foreign.child_pgid = Some(700);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        world.store().put_instance(&foreign)?;
        world
            .store()
            .put_request(&inst.id, &stop(&foreign, StopReason::Requested))?;
    }

    assert_eq!(sup.on_request(), Next::Exit);
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    assert_eq!(world.processes().killed(), Vec::<u32>::new());
    // Adopted processes are ours by parentage.
    assert_eq!(world.processes().adopted_kills(), 1);
    assert_eq!(world.stored(&inst.id)?, foreign);
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    Ok(())
}

#[test]
fn missing_instance_file_stops_own_proven_child_then_exits() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pgid = sup.child().ok_or("no child")?.pgid;
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        world.store().delete_instance(&inst.id)?;
    }

    assert_eq!(tick(&world, &mut sup), Next::Exit);
    assert_eq!(world.processes().terminated(), [pgid]);
    assert!(deps.signaller.group_empty(pgid));
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    Ok(())
}

#[test]
fn escaped_descendant_is_killed_when_the_group_dies_late() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pgid = sup.child().ok_or("no child")?.pgid;
    world.processes().set_stubborn(pgid);
    // The leader is still alive at the first look after SIGKILL, so its escaped
    // descendant is not adopted yet.
    world.processes().die_slowly(pgid, 1);
    world.processes().add_escaped(pgid, 9001);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }

    assert_eq!(sup.on_request(), Next::Exit);
    assert_eq!(world.processes().killed(), [pgid]);
    assert_eq!(
        world.processes().escaped(),
        [0u32; 0],
        "no descendant outlives the stop"
    );
    assert!(world.store().instance(&inst.id)?.is_none());
    Ok(())
}

#[test]
fn failed_adopted_kill_is_ignored_and_not_retried() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pgid = sup.child().ok_or("no child")?.pgid;
    world.processes().add_escaped(pgid, 9001);
    world
        .processes()
        .fail_adopted_next(SignalError::Io("adopted processes still alive".into()));
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }

    // Today the supervisor ignores the error: the stop completes, with no retry, and
    // the escaped descendant stays alive.
    assert_eq!(sup.on_request(), Next::Exit);
    assert_eq!(world.processes().terminated(), [pgid]);
    assert_eq!(world.processes().adopted_kills(), 1);
    assert_eq!(world.processes().escaped(), [9001]);
    assert!(world.store().instance(&inst.id)?.is_none());
    Ok(())
}

#[test]
fn group_not_empty_after_kill_stays_stopping() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pgid = sup.child().ok_or("no child")?.pgid;
    world.processes().set_stubborn(pgid);
    world.processes().keep_group(pgid);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.processes().killed(), [pgid]);
    assert_eq!(
        world.stored(&inst.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Requested
        }
    );
    assert!(
        world
            .logs()
            .lines(&inst.id)
            .contains(&format!("[timeshare] group {pgid} did not empty"))
    );
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());

    // The rest of the group ends; the next tick finishes the stop.
    world.processes().empty_group(pgid);
    assert_eq!(tick(&world, &mut sup), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id),
        [EventKind::Stopped {
            reason: StopReason::Requested
        }]
    );
    Ok(())
}

#[test]
fn restart_request_while_restarting_is_accepted() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        // As `restart` does: the state is Restarting before the request is written.
        let _lock = deps.lock.project(&inst.key.project)?;
        let mut now = world.stored(&inst.id)?;
        now.state = InstanceState::Restarting;
        now.readiness = None;
        world.store().put_instance(&now)?;
        world.store().put_request(&inst.id, &restart(&inst, &[]))?;
    }

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 2);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Restarting);
    make_ready(&world, &mut sup);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn stop_request_while_stopping_is_accepted() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        // As `up` does for a victim: Stopping is stored before the request.
        let _lock = deps.lock.project(&inst.key.project)?;
        let mut now = world.stored(&inst.id)?;
        now.state = InstanceState::Stopping {
            reason: StopReason::Evicted,
        };
        world.store().put_instance(&now)?;
        world
            .store()
            .put_request(&inst.id, &stop(&inst, StopReason::Requested))?;
    }

    assert_eq!(sup.on_request(), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Evicted
        })
    );
    Ok(())
}

#[test]
fn global_eviction_request_is_dropped_when_a_live_holder_joined() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        // Another project's `up` planned this unheld instance as a victim and sent only
        // the request; a session in this project joined before the supervisor took it.
        let _lock = deps.lock.project(&inst.key.project)?;
        world
            .store()
            .put_request(&inst.id, &stop(&inst, StopReason::Evicted))?;
        let mut now = world.stored(&inst.id)?;
        let _sessions = deps.lock.sessions()?;
        hold(&world, &mut now, "s2", HolderKind::Agent)?;
    }

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    assert!(
        !world
            .event_kinds(&inst.id)
            .iter()
            .any(|e| matches!(e, EventKind::Stopped { .. }))
    );
    assert_eq!(world.store().pending_request(&inst.id), None);
    Ok(())
}

#[test]
fn global_eviction_request_stops_an_unheld_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        world
            .store()
            .put_request(&inst.id, &stop(&inst, StopReason::Evicted))?;
    }

    assert_eq!(sup.on_request(), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Evicted
        })
    );
    Ok(())
}

fn web_needing_api() -> ServiceConfig {
    let mut web = svc("web");
    web.depends_on = vec![ServiceName("api".into())];
    web.args = vec!["--api".into(), "{services.api.url}".into()];
    web
}

#[test]
fn template_error_marks_crashed_and_continues() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(
        world.spawner().launches(),
        Vec::<(
            timeshare_app::ports::process::ResolvedLaunch,
            std::path::PathBuf
        )>::new()
    );
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Crashed);
    assert_eq!(now.readiness, Some(ReadinessOutcome::Exited { code: None }));
    assert!(
        world
            .logs()
            .lines(&inst.id)
            .iter()
            .any(|l| l.starts_with("[timeshare] cannot render launch: ")),
        "{:?}",
        world.logs().lines(&inst.id)
    );
    assert_eq!(
        world.event_kinds(&inst.id),
        [EventKind::Crashed { code: None }]
    );
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(tick(&world, &mut sup), Next::Continue);
    assert!(world.stored(&inst.id)?.linger_since.is_some());
    Ok(())
}

#[test]
fn dependency_url_comes_from_same_checkout_instance() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    let mut api = running(&world, "api", MAIN, 600)?;
    api.port = 20500;
    api.url = "http://localhost:20500".into();
    world.store().put_instance(&api)?;
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    let launch = &world.spawner().launches()[0].0;
    assert_eq!(
        launch.argv,
        [
            "fake-server",
            "--port",
            "20000",
            "--api",
            "http://localhost:20500"
        ]
    );
    Ok(())
}

#[test]
fn relaunched_child_exit_goes_through_domain() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    request_restart(&world, &inst)?;
    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Restarting);
    let info = ExitInfo {
        code: Some(4),
        signal: None,
        usage: None,
    };
    world.exit_child(sup.child().ok_or("no child")?.identity.pid, info);

    assert_eq!(sup.on_child_exit(info), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Crashed);
    assert_eq!(now.exit_code, Some(4));
    assert_eq!(
        now.readiness,
        Some(ReadinessOutcome::Exited { code: Some(4) })
    );
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Crashed { code: Some(4) })
    );
    Ok(())
}

#[test]
fn restart_timeout_records_readiness_and_stays_restarting() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world.ports().set_listener(
        20000,
        Some(ListenerInfo {
            pid: None,
            cmd: None,
        }),
    );
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    request_restart(&world, &inst)?;
    assert_eq!(sup.on_request(), Next::Continue);
    world.readiness().script(20000, vec![ProbeOnce::Nothing]);
    world.clock().advance(Duration::from_secs(5));

    assert_eq!(sup.poll_readiness(), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Restarting);
    assert_eq!(now.readiness, Some(ReadinessOutcome::TimedOut));
    Ok(())
}

#[track_caller]
fn request_restart(world: &World, inst: &Instance) -> TestResult {
    let _lock = world.deps().lock.project(&inst.key.project)?;
    world.store().put_request(&inst.id, &restart(inst, &[]))?;
    Ok(())
}

const TERMINATED: ExitInfo = ExitInfo {
    code: None,
    signal: Some(15),
    usage: None,
};

#[test]
fn restart_with_slow_group_stays_restarting_then_relaunches() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let old = sup.child().ok_or("no child")?.clone();
    world.processes().keep_group(old.pgid);
    request_restart(&world, &inst)?;

    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Restarting);

    // The driver reports the exit of the old leader.
    assert_eq!(sup.on_child_exit(TERMINATED), Next::Continue);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Restarting);
    assert!(
        !world
            .event_kinds(&inst.id)
            .contains(&EventKind::Crashed { code: None })
    );

    world.processes().empty_group(old.pgid);
    assert_eq!(tick(&world, &mut sup), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 2);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Restarting);
    assert_ne!(now.child, Some(old.identity));
    Ok(())
}

#[test]
fn second_restart_clears_stale_pending() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let old = sup.child().ok_or("no child")?.pgid;
    world.processes().keep_group(old);
    request_restart(&world, &inst)?;
    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 1, "relaunch pending");

    world.processes().empty_group(old);
    request_restart(&world, &inst)?;
    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 2);

    assert_eq!(tick(&world, &mut sup), Next::Continue);
    assert_eq!(world.spawner().launches().len(), 2, "no second relaunch");
    assert_eq!(world.processes().terminated(), [old]);
    Ok(())
}

#[test]
fn stop_during_port_retry_spawns_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    world
        .processes()
        .set_stubborn(sup.child().ok_or("no child")?.pgid);
    // The readiness deadline passes with nothing listening: the port retry starts.
    world.clock().advance(Duration::from_secs(5));
    world.clock().hold_sleeps();
    std::thread::scope(|s| -> TestResult {
        let retry = s.spawn(|| sup.poll_readiness());
        let limit = std::time::Instant::now() + Duration::from_secs(5);
        while world.processes().terminated().is_empty() {
            assert!(std::time::Instant::now() < limit, "no SIGTERM sent");
            std::thread::sleep(Duration::from_millis(1));
        }
        // A stop arrives while the old child is stopping.
        {
            let _lock = deps.lock.project(&inst.key.project)?;
            let mut now = world.stored(&inst.id)?;
            now.state = InstanceState::Stopping {
                reason: StopReason::Requested,
            };
            world.store().put_instance(&now)?;
            let req = stop(&inst, StopReason::Requested);
            world.store().put_request(&inst.id, &req)?;
        }
        world.clock().release_sleeps();
        assert_eq!(
            retry.join().map_err(|_| "worker thread panicked")?,
            Next::Continue
        );
        Ok(())
    })?;

    assert_eq!(world.spawner().launches().len(), 1, "nothing spawned");
    assert_eq!(world.stored(&inst.id)?.port, 20000);
    assert!(world.store().bad_ports(deps.clock.now())?.is_empty());
    assert_eq!(sup.on_request(), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    Ok(())
}

#[test]
fn write_failure_after_spawn_stops_the_child() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world
        .store()
        .fail_next_put_instance(timeshare_app::ports::store::StoreError::Io("disk".into()));
    let deps = world.deps();

    Supervisor::boot(&deps, &inst.id)?;
    assert_eq!(world.spawner().launches().len(), 1);
    let terminated = world.processes().terminated();
    assert_eq!(terminated.len(), 1, "the unrecorded child is stopped");
    assert!(deps.signaller.group_empty(terminated[0]));
    let after = world.stored(&inst.id)?;
    assert_eq!(after.child, None);
    assert_eq!(after.state, InstanceState::Crashed, "not left waiting");
    Ok(())
}

#[test]
fn boot_records_its_own_identity_before_the_spawn() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = starting(&world, "web")?;
    inst.supervisor = None;
    world.store().put_instance(&inst)?;
    checked(&world);
    let me = ProcessIdentity {
        pid: 777,
        start_ticks: 1,
        boot_id: FAKE_BOOT.into(),
    };
    world.processes().add_live(me.clone());
    world.processes().set_own(me.clone());
    let deps = world.deps();
    let seen = Arc::new(Mutex::new(None));
    let (store, id, at_spawn) = (Arc::clone(&deps.store), inst.id.clone(), Arc::clone(&seen));
    let callbacks = CallbackLog::default();
    let log = callbacks.clone();
    world.spawner().on_spawn_child(Box::new(move || {
        log.record(|| {
            let stored = store.instance(&id)?.ok_or("the instance is not stored")?;
            *at_spawn.lock()? = Some(stored.supervisor);
            Ok(())
        });
    }));

    Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(
        *seen.lock()?,
        Some(Some(me.clone())),
        "recorded before the spawn"
    );
    assert_eq!(world.stored(&inst.id)?.supervisor, Some(me));
    callbacks.check()
}

#[test]
fn log_failure_before_spawn_crashes_without_a_child() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world
        .logs()
        .fail_next_rotation(timeshare_app::ports::store::StoreError::Io("disk".into()));
    world
        .logs()
        .fail_next_mark(timeshare_app::ports::store::StoreError::Io("disk".into()));
    let deps = world.deps();

    Supervisor::boot(&deps, &inst.id)?;

    assert!(world.spawner().launches().is_empty(), "nothing spawned");
    let after = world.stored(&inst.id)?;
    assert_eq!(after.state, InstanceState::Crashed);
    assert_eq!(after.child, None);
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Crashed { code: None })
    );
    Ok(())
}

#[test]
fn dependency_peers_skip_stopping_instances() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    let mut stopping = running(&world, "api", MAIN, 600)?;
    stopping.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    stopping.port = 20500;
    world.store().put_instance(&stopping)?;
    let mut other = running(&world, "api", common::WT, 610)?;
    other.port = 20600;
    other.url = "http://localhost:20600".into();
    world.store().put_instance(&other)?;
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    let launch = &world.spawner().launches()[0].0;
    assert_eq!(launch.argv[4], "http://localhost:20600");
    Ok(())
}

#[test]
fn tick_takes_request_whose_notify_was_lost() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let req = stop(&inst, StopReason::Requested);
        world.store().put_request(&inst.id, &req)?;
    }

    // No on_request: the SIGUSR1 was lost. The next holder check takes the request.
    assert_eq!(tick(&world, &mut sup), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Requested
        })
    );
    Ok(())
}

#[test]
fn request_stop_finishes_on_tick_when_the_request_is_lost() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);

    assert_eq!(sup.request_stop(), Next::Continue);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        assert!(world.store().take_request(&inst.id)?.is_some());
    }

    assert_eq!(tick(&world, &mut sup), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Requested
        })
    );
    Ok(())
}

#[test]
fn failed_ready_write_probes_again() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;

    world
        .store()
        .fail_next_put_instance(timeshare_app::ports::store::StoreError::Io("disk".into()));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    assert_eq!(world.stored(&inst.id)?.readiness, None);
    assert!(sup.next_deadline() <= Duration::from_millis(250));

    world.clock().advance(Duration::from_millis(250));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Ready);
    assert_eq!(now.readiness, Some(ReadinessOutcome::Answered));
    Ok(())
}

#[test]
fn probe_result_dropped_when_state_changed_during_probe() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;

    // A `restart` stores Restarting (same port) while the old child is being probed.
    let (store, lock) = (Arc::clone(&deps.store), Arc::clone(&deps.lock));
    let (project, id, now) = (inst.key.project.clone(), inst.id.clone(), deps.clock.now());
    let done = AtomicBool::new(false);
    let callbacks = CallbackLog::default();
    let log = callbacks.clone();
    world.readiness().on_probe(Box::new(move |_| {
        if done.swap(true, Ordering::SeqCst) {
            return;
        }
        log.record(|| {
            let _guard = lock.project(&project)?;
            let mut i = store.instance(&id)?.ok_or("the instance is not stored")?;
            i.apply(InstanceEvent::RestartRequested, now)?;
            store.put_instance(&i)?;
            Ok(())
        });
    }));
    assert_eq!(sup.poll_readiness(), Next::Continue);

    let after = world.stored(&inst.id)?;
    assert_eq!(after.state, InstanceState::Restarting);
    assert_eq!(after.readiness, None);
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    callbacks.check()
}

#[test]
fn request_stop_stores_stopping_then_on_request_stops() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);

    assert_eq!(sup.request_stop(), Next::Continue);
    assert_eq!(
        world.stored(&inst.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Requested
        }
    );
    assert_eq!(sup.on_request(), Next::Exit);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(
        world.event_kinds(&inst.id).last(),
        Some(&EventKind::Stopped {
            reason: StopReason::Requested
        })
    );
    Ok(())
}

/// `api` running on `port` in the variant `variant` (none: the default).
#[track_caller]
fn api_on(world: &World, pid: u32, port: u16, variant: Option<&str>) -> TestResult {
    let mut api = match variant {
        Some(v) => running_variant(world, "api", MAIN, pid, v)?,
        None => running(world, "api", MAIN, pid)?,
    };
    api.port = port;
    api.url = format!("http://localhost:{port}");
    world.store().put_instance(&api)?;
    Ok(())
}

#[test]
fn a_variant_instance_takes_the_dependency_of_its_own_variant() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    api_on(&world, 600, 20500, None)?;
    api_on(&world, 610, 20700, Some("testdb"))?;
    let inst = starting_in(&world, "web", Some("testdb"))?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(
        world.spawner().launches()[0].0.argv[4],
        "http://localhost:20700"
    );

    let default = starting(&world, "web")?;
    let _sup = Supervisor::boot(&deps, &default.id)?;
    assert_eq!(
        world.spawner().launches()[1].0.argv[4],
        "http://localhost:20500",
        "the default instance keeps the default dependency"
    );
    Ok(())
}

#[test]
fn an_instance_never_takes_a_dependency_of_another_variant() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    api_on(&world, 600, 20500, None)?;
    let inst = starting_in(&world, "web", Some("testdb"))?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Crashed);
    assert!(
        world
            .logs()
            .lines(&inst.id)
            .iter()
            .any(|l| l.contains("dependency 'api' is not running")),
        "{:?}",
        world.logs().lines(&inst.id)
    );

    let world = world_with_testdb_api()?;
    let default = starting(&world, "web")?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &default.id)?;
    assert_eq!(world.stored(&default.id)?.state, InstanceState::Crashed);
    Ok(())
}

fn world_with_testdb_api() -> TestResult<World> {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    api_on(&world, 700, 20700, Some("testdb"))?;
    Ok(world)
}

fn env_file_settings() -> VariantService {
    VariantService {
        env_file: Some("/f.env".into()),
        ..VariantService::default()
    }
}

#[test]
fn a_relaunch_reads_the_env_file_again() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[("web", env_file_settings())])?;
    world.env_files().set("/f.env", "TOKEN=first\n");
    let inst = starting_in(&world, "web", Some("testdb"))?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    world.env_files().set("/f.env", "TOKEN=second\n");
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        world.store().put_request(&inst.id, &restart(&inst, &[]))?;
    }

    assert_eq!(sup.on_request(), Next::Continue);

    let launches = world.spawner().launches();
    assert_eq!(launches[0].0.env.get("TOKEN"), Some(&"first".to_owned()));
    assert_eq!(launches[1].0.env.get("TOKEN"), Some(&"second".to_owned()));
    Ok(())
}

/// Boots `web` in variant `load` with the pair `LoadTest__Enabled=true`, restarts it, and
/// checks that both launches have the pair.
fn pairs_reach_every_launch(world: &World, adhoc: bool) -> TestResult {
    let mut inst = starting_in(world, "web", Some("load"))?;
    inst.variant_origin = VariantOrigin::of(adhoc);
    inst.env_overrides = BTreeMap::from([("LoadTest__Enabled".into(), "true".into())]);
    world.store().put_instance(&inst)?;
    checked(world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(world, &mut sup);
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        world.store().put_request(&inst.id, &restart(&inst, &[]))?;
    }

    assert_eq!(sup.on_request(), Next::Continue);

    let launches = world.spawner().launches();
    assert_eq!(launches.len(), 2);
    for (launch, _) in &launches {
        assert_eq!(
            launch.env.get("LoadTest__Enabled"),
            Some(&"true".to_owned()),
            "{:?}",
            launch.env
        );
    }
    Ok(())
}

#[test]
fn pairs_survive_a_restart() -> TestResult {
    pairs_reach_every_launch(&world(&[svc("web")], &[]), true)
}

#[test]
fn pairs_of_a_variant_of_the_config_survive_a_restart() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "load", None, &[])?;
    pairs_reach_every_launch(&world, false)
}

#[test]
fn a_missing_env_file_at_launch_is_a_failed_render() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[("web", env_file_settings())])?;
    let inst = starting_in(&world, "web", Some("testdb"))?;
    checked(&world);
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(world.spawner().launches().len(), 0);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Crashed);
    let lines = world.logs().lines(&inst.id);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("[timeshare] cannot render launch: ") && l.contains("/f.env")),
        "{lines:?}"
    );
    Ok(())
}

#[test]
fn a_variant_dropped_from_the_config_fails_the_relaunch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting_in(&world, "web", Some("gone"))?;
    checked(&world);
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(world.spawner().launches().len(), 0);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Crashed);
    let lines = world.logs().lines(&inst.id);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("[timeshare] cannot render launch: ") && l.contains("'gone'")),
        "{lines:?}"
    );
    Ok(())
}

#[test]
fn a_variant_instance_stores_the_hash_of_its_variant_launch_at_each_launch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let changes = VariantService {
        args: vec!["--vflag".into()],
        ..VariantService::default()
    };
    with_variant(&world, "testdb", None, &[("web", changes.clone())])?;
    let inst = starting_in(&world, "web", Some("testdb"))?;
    checked(&world);
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(
        world.stored(&inst.id)?.config_hash,
        Some(svc("web").in_variant(Some(&changes)).launch_hash())
    );
    assert_eq!(
        world.spawner().launches()[0].0.argv,
        ["fake-server", "--port", "20000", "--vflag"]
    );
    Ok(())
}

fn web_with_api_env(api_scheme: Option<&str>) -> Vec<ServiceConfig> {
    let mut web = svc("web");
    web.depends_on = vec![ServiceName("api".into())];
    web.env.insert("API".into(), "{services.api.url}".into());
    let mut api = svc("api");
    api.scheme = api_scheme.map(str::to_owned);
    vec![web, api]
}

/// A `no_deps` instance of web that has not launched yet.
#[track_caller]
fn starting_no_deps(world: &World) -> TestResult<Instance> {
    let mut inst = starting(world, "web")?;
    inst.no_deps = true;
    world.store().put_instance(&inst)?;
    Ok(inst)
}

#[test]
fn a_missing_dependency_gets_the_null_address() -> TestResult {
    let world = world(&web_with_api_env(None), &[]);
    let inst = starting_no_deps(&world)?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    let launch = &world.spawner().launches()[0].0;
    assert_eq!(
        launch.env.get("API"),
        Some(&"http://localhost:1".to_owned())
    );
    let now = world.stored(&inst.id)?;
    assert_eq!(now.missing_deps, [ServiceName("api".into())]);
    assert_eq!(now.state, InstanceState::Starting);
    let lines = world.logs().lines(&inst.id);
    let notes: Vec<_> = lines
        .iter()
        .filter(|l| l.contains("api is not running; web runs without it"))
        .collect();
    assert_eq!(
        notes,
        ["[timeshare] api is not running; web runs without it"]
    );
    Ok(())
}

#[test]
fn the_null_address_has_the_scheme_of_the_dependency() -> TestResult {
    let world = world(&web_with_api_env(Some("https")), &[]);
    let inst = starting_no_deps(&world)?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    let launch = &world.spawner().launches()[0].0;
    assert_eq!(
        launch.env.get("API"),
        Some(&"https://localhost:1".to_owned())
    );
    Ok(())
}

#[test]
fn a_running_dependency_is_used_with_no_deps() -> TestResult {
    let world = world(&web_with_api_env(None), &[]);
    let mut api = running(&world, "api", MAIN, 600)?;
    api.port = 5000;
    api.url = "http://localhost:5000".into();
    world.store().put_instance(&api)?;
    let inst = starting_no_deps(&world)?;
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    let launch = &world.spawner().launches()[0].0;
    assert_eq!(
        launch.env.get("API"),
        Some(&"http://localhost:5000".to_owned())
    );
    let now = world.stored(&inst.id)?;
    assert_eq!(now.missing_deps, Vec::<ServiceName>::new());
    assert!(
        !world
            .logs()
            .lines(&inst.id)
            .iter()
            .any(|l| l.contains("runs without it"))
    );
    Ok(())
}

#[test]
fn without_no_deps_a_missing_dependency_still_fails() -> TestResult {
    let world = world(&web_with_api_env(None), &[]);
    let mut inst = starting(&world, "web")?;
    // Left by an earlier launch that ran without api.
    inst.missing_deps = vec![ServiceName("api".into())];
    world.store().put_instance(&inst)?;
    checked(&world);
    let deps = world.deps();
    let _sup = Supervisor::boot(&deps, &inst.id)?;

    assert_eq!(world.spawner().launches().len(), 0);
    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Crashed);
    assert_eq!(now.missing_deps, Vec::<ServiceName>::new());
    assert!(
        world
            .logs()
            .lines(&inst.id)
            .iter()
            .any(|l| l.starts_with("[timeshare] cannot render launch: ")),
        "{:?}",
        world.logs().lines(&inst.id)
    );
    Ok(())
}

#[test]
fn restart_looks_again() -> TestResult {
    let world = world(&web_with_api_env(None), &[]);
    let inst = starting_no_deps(&world)?;
    checked(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    assert_eq!(
        world.stored(&inst.id)?.missing_deps,
        [ServiceName("api".into())]
    );
    {
        let _lock = deps.lock.project(&inst.key.project)?;
        let mut api = running(&world, "api", MAIN, 600)?;
        api.port = 5000;
        api.url = "http://localhost:5000".into();
        world.store().put_instance(&api)?;
        world.store().put_request(&inst.id, &restart(&inst, &[]))?;
    }
    assert_eq!(sup.on_request(), Next::Continue);

    let launches = world.spawner().launches();
    assert_eq!(launches.len(), 2);
    assert_eq!(
        launches[1].0.env.get("API"),
        Some(&"http://localhost:5000".to_owned())
    );
    let now = world.stored(&inst.id)?;
    assert_eq!(now.missing_deps, Vec::<ServiceName>::new());
    assert!(now.no_deps);
    Ok(())
}
