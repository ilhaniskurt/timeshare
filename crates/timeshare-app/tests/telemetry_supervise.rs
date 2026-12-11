#![cfg(feature = "testing")]
//! The supervisor, `leave` and `sweep` record readiness, crashes, restarts, stops,
//! leaves and reaps as telemetry facts.

mod common;

use common::{MAIN, hold, project, running, svc, world};
use std::collections::BTreeSet;
use std::time::Duration;
use timeshare_app::ports::logs::LogSink;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::ports::process::{ExitInfo, ExitUsage};
use timeshare_app::ports::readiness::ProbeOnce;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::ports::telemetry::Usage;
use timeshare_app::testing::{self, FakeSessions, TestResult, World};
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_app::usecases::supervise::{Next, Supervisor};
use timeshare_app::usecases::sweep::sweep;
use timeshare_domain::claim::Claim;
use timeshare_domain::ids::{InstanceId, ServiceName, SessionId};
use timeshare_domain::instance::{Blocker, Hold, Instance, InstanceState, StopReason};
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::telemetry::{Tallies, Tally};
use timeshare_domain::time::Timestamp;

const MIB: u64 = 1_048_576;
const TICK: Duration = Duration::from_secs(15);

/// A Starting instance of `service` in MAIN on port 20000, with no child yet.
#[track_caller]
fn starting(world: &World, service: &str) -> TestResult<Instance> {
    let mut inst = running(world, service, MAIN, 500)?;
    world.exit_child(501, exited(None));
    inst.state = InstanceState::Starting;
    inst.child = None;
    inst.child_pgid = None;
    inst.last_ready_at = None;
    inst.url = "http://localhost:20000".into();
    inst.log_path = world.logs().path(&inst.id);
    world.store().put_instance(&inst)?;
    Ok(inst)
}

fn exited(usage: Option<ExitUsage>) -> ExitInfo {
    ExitInfo {
        code: Some(1),
        signal: None,
        usage,
    }
}

/// The tally of project `demo`; empty when nothing was recorded for it.
fn demo(world: &World) -> Tally {
    world
        .telemetry()
        .projects
        .get(&project())
        .cloned()
        .unwrap_or_default()
}

fn hist_count(t: &Tally, name: &str) -> u64 {
    t.histograms.get(name).map_or(0, |h| h.count)
}

fn hist_sum(t: &Tally, name: &str) -> u64 {
    t.histograms.get(name).map_or(0, |h| h.sum)
}

fn make_ready(world: &World, sup: &mut Supervisor<'_>) {
    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    assert_eq!(sup.poll_readiness(), Next::Continue);
}

#[track_caller]
fn request(world: &World, inst: &Instance, req: &SupervisorRequest) -> TestResult {
    let _lock = world.deps().lock.project(&inst.key.project)?;
    world.store().put_request(&inst.id, req)?;
    Ok(())
}

fn stop_req(inst: &Instance) -> SupervisorRequest {
    SupervisorRequest::Stop {
        generation: inst.generation.clone(),
        reason: StopReason::Requested,
    }
}

fn restart_req(inst: &Instance) -> SupervisorRequest {
    SupervisorRequest::Restart {
        generation: inst.generation.clone(),
        caps_off: BTreeSet::default(),
        by: None,
        note: None,
    }
}

fn listening(world: &World) {
    world.ports().set_listener(
        20000,
        Some(ListenerInfo {
            pid: None,
            cmd: None,
        }),
    );
}

#[test]
fn ready_records_cold_start_and_stores_it() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pgid = sup.child().ok_or("no child")?.pgid;
    world.resources().set(
        pgid,
        Usage {
            rss_bytes: 10 * MIB,
            cpu_ms: 700,
        },
    );
    world.clock().advance(Duration::from_millis(2000));

    make_ready(&world, &mut sup);

    let now = world.stored(&inst.id)?;
    assert_eq!(now.state, InstanceState::Ready);
    assert_eq!(now.cold_ms, Some(2000));
    assert_eq!(now.cold_cpu_ms, Some(700));
    let t = demo(&world);
    assert_eq!(t.get("ready.count"), 1);
    assert_eq!(hist_sum(&t, "ready.cold_ms"), 2000);
    assert_eq!(hist_sum(&t, "ready.cpu_ms"), 700);
    assert_eq!(world.resources().calls(), 1);

    // Later polls record nothing more.
    world.clock().advance(TICK);
    sup.poll_readiness();
    assert_eq!(demo(&world).get("ready.count"), 1);
    Ok(())
}

#[test]
fn readiness_timeout_records_failure() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    listening(&world);
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    world.clock().advance(Duration::from_secs(5));

    sup.poll_readiness();

    let t = demo(&world);
    assert_eq!(t.get("ready.fail.timed_out"), 1);
    assert_eq!(t.get("ready.count"), 0);
    assert_eq!(world.stored(&inst.id)?.cold_ms, None);

    // Another failed probe after the timeout records nothing more.
    world.clock().advance(Duration::from_secs(5));
    sup.poll_readiness();
    assert_eq!(demo(&world).get("ready.fail.timed_out"), 1);

    // A late answer records the cold start once.
    world.readiness().script(20000, vec![ProbeOnce::Answered]);
    world.clock().advance(Duration::from_secs(5));
    sup.poll_readiness();
    let t = demo(&world);
    assert_eq!(t.get("ready.fail.timed_out"), 1);
    assert_eq!(t.get("ready.count"), 1);
    assert_eq!(hist_sum(&t, "ready.cold_ms"), 15_000);
    assert_eq!(world.stored(&inst.id)?.cold_ms, Some(15_000));
    Ok(())
}

#[test]
fn crash_and_restart_are_recorded() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    assert_eq!(
        demo(&world).get("restart"),
        0,
        "the first launch is no restart"
    );

    request(&world, &inst, &restart_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Continue);
    assert_eq!(demo(&world).get("restart"), 1);

    // The cold start of a relaunch counts from the relaunch.
    world.clock().advance(Duration::from_millis(300));
    make_ready(&world, &mut sup);
    let t = demo(&world);
    assert_eq!(t.get("ready.count"), 2);
    assert_eq!(world.stored(&inst.id)?.cold_ms, Some(300));

    let pid = sup.child().ok_or("no child")?.identity.pid;
    world.exit_child(pid, exited(None));
    assert_eq!(sup.on_child_exit(exited(None)), Next::Continue);
    let t = demo(&world);
    assert_eq!(t.get("crash"), 1);
    assert_eq!(
        t.get("ready.fail.exited"),
        0,
        "a crash is not also a failure"
    );
    Ok(())
}

fn usage_500() -> ExitUsage {
    ExitUsage {
        cpu_ms: 500,
        max_rss_bytes: 300 * MIB,
    }
}

fn assert_usage_500(t: &Tally) {
    assert_eq!(t.get("cpu.total_ms"), 500);
    assert_eq!(hist_count(t, "stop.peak_rss_mb"), 1);
    assert_eq!(hist_sum(t, "stop.peak_rss_mb"), 300);
}

#[test]
fn stop_records_uptime_and_usage() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    world.clock().advance(Duration::from_secs(10));

    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);
    assert!(sup.awaits_exit());
    assert_eq!(demo(&world).get("stop.requested"), 0, "waits for the exit");

    // The driver reaps the stopped child and reports its exit.
    world.clock().advance(Duration::from_millis(50));
    sup.finish(Some(exited(Some(usage_500()))));

    assert!(!sup.awaits_exit());
    let t = demo(&world);
    assert_eq!(t.get("stop.requested"), 1);
    assert_usage_500(&t);
    assert_eq!(hist_sum(&t, "stop.uptime_ms"), 10_000);

    sup.finish(Some(exited(Some(usage_500()))));
    drop(sup);
    assert_eq!(demo(&world).get("stop.requested"), 1, "recorded once");
    Ok(())
}

/// A Starting instance of `service` that waits for an api instance until `wait` is over.
#[track_caller]
fn held(world: &World, service: &str, wait: Duration) -> TestResult<Instance> {
    let mut inst = starting(world, service)?;
    inst.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: inst.generation.clone(),
            service: ServiceName("api".into()),
        }],
        until: world.deps().clock.now().plus(wait),
    });
    world.store().put_instance(&inst)?;
    Ok(inst)
}

#[test]
fn a_stop_before_the_first_launch_records_no_uptime() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = held(&world, "web", Duration::from_secs(600))?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    world.clock().advance(Duration::from_secs(40));

    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);
    drop(sup);

    assert_eq!(hist_count(&demo(&world), "stop.uptime_ms"), 1);
    assert_eq!(hist_sum(&demo(&world), "stop.uptime_ms"), 0);
    Ok(())
}

#[test]
fn the_uptime_of_a_released_instance_counts_from_the_launch() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = held(&world, "web", Duration::from_secs(30))?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    world.clock().advance(Duration::from_secs(30));
    assert_eq!(sup.poll_readiness(), Next::Continue);
    world.clock().advance(Duration::from_secs(10));

    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);
    drop(sup);

    assert_eq!(hist_sum(&demo(&world), "stop.uptime_ms"), 10_000);
    Ok(())
}

#[test]
fn signal_and_linger_stops_record_usage() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    // SIGTERM to the supervisor.
    assert_eq!(sup.request_stop(), Next::Continue);
    assert_eq!(sup.on_request(), Next::Exit);
    sup.finish(Some(exited(Some(usage_500()))));
    let t = demo(&world);
    assert_eq!(t.get("stop.requested"), 1);
    assert_usage_500(&t);

    let world = common::world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    world.clock().advance(TICK);
    assert_eq!(sup.on_tick(), Next::Continue, "the linger starts");
    world.clock().advance(Duration::from_secs(600));
    assert_eq!(sup.on_tick(), Next::Exit);
    sup.finish(Some(exited(Some(usage_500()))));
    let t = demo(&world);
    assert_eq!(t.get("stop.linger_ended"), 1);
    assert_usage_500(&t);
    Ok(())
}

#[test]
fn stop_without_a_reaped_exit_records_no_usage() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);

    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);
    // The driver's bounded wait for the exit ran out.
    sup.finish(None);

    let t = demo(&world);
    assert_eq!(t.get("stop.requested"), 1);
    assert_eq!(hist_count(&t, "stop.uptime_ms"), 1);
    assert!(!t.counters.contains_key("cpu.total_ms"));
    assert_eq!(hist_count(&t, "stop.peak_rss_mb"), 0);
    Ok(())
}

#[test]
fn stop_after_a_crash_uses_the_crash_usage() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    let pid = sup.child().ok_or("no child")?.identity.pid;
    world.exit_child(pid, exited(Some(usage_500())));
    assert_eq!(sup.on_child_exit(exited(Some(usage_500()))), Next::Continue);

    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);
    // The crashed child's exit was taken already: no wait is open.
    sup.finish(None);

    assert_usage_500(&demo(&world));
    Ok(())
}

#[test]
fn dropping_the_supervisor_records_a_waiting_stop() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);

    drop(sup);

    let t = demo(&world);
    assert_eq!(t.get("stop.requested"), 1);
    assert_eq!(hist_count(&t, "stop.peak_rss_mb"), 0);
    Ok(())
}

/// `web` started by `starter`, held by the default caller since now with `rss`.
#[track_caller]
fn joined_web(world: &World, starter: SessionKey, rss: Option<u64>) -> TestResult<Instance> {
    let mut inst = running(world, "web", MAIN, 1000)?;
    hold(world, &mut inst, "sess-test", HolderKind::Agent)?;
    inst.starter = Some(starter);
    inst.holders[0].rss_at_join = rss;
    world.store().put_instance(&inst)?;
    Ok(inst)
}

#[track_caller]
fn leave_web(world: &World) -> TestResult {
    leave(
        &world.deps(),
        MAIN.as_ref(),
        &CallerHint::default(),
        Target::Services {
            names: vec![ServiceName("web".into())],
            variant: None,
        },
    )?;
    Ok(())
}

#[test]
fn leave_by_joiner_records_memory_saved() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let starter = SessionKey::Id(SessionId("starter".into()));
    joined_web(&world, starter, Some(200 * MIB))?;
    world.clock().advance(Duration::from_secs(10));

    leave_web(&world)?;

    assert_eq!(demo(&world).get("saved.mem_mb_s"), 2000);
    Ok(())
}

#[test]
fn leave_by_starter_records_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let me = FakeSessions::default_caller().key();
    joined_web(&world, me, Some(200 * MIB))?;
    world.clock().advance(Duration::from_secs(10));

    leave_web(&world)?;

    assert_eq!(demo(&world).get("saved.mem_mb_s"), 0);
    assert!(!demo(&world).counters.contains_key("saved.mem_mb_s"));
    Ok(())
}

#[test]
fn leave_without_a_starter_records_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let mut inst = joined_web(&world, SessionKey::Id(SessionId("x".into())), Some(MIB))?;
    inst.starter = None;
    world.store().put_instance(&inst)?;
    world.clock().advance(Duration::from_secs(10));

    leave_web(&world)?;

    assert!(!demo(&world).counters.contains_key("saved.mem_mb_s"));
    Ok(())
}

#[test]
fn supervisor_removal_of_released_holder_records_left() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let mut inst = starting(&world, "web")?;
    let now = world.deps().clock.now();
    let long_ago = Timestamp(now.0 - 31 * 60 * 1000);
    let gone = SessionKey::Id(SessionId("gone".into()));
    world.store().put_session(&Session {
        activity: Activity::Idle { since: long_ago },
        ..testing::session(gone.clone(), long_ago)
    })?;
    inst.holders.push(Claim {
        session: gone,
        since: long_ago,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: Some(100 * MIB),
    });
    inst.starter = Some(SessionKey::Id(SessionId("starter".into())));
    world.store().put_instance(&inst)?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;

    world.clock().advance(TICK);
    assert_eq!(sup.on_tick(), Next::Continue);

    assert_eq!(world.stored(&inst.id)?.holders, Vec::<Claim>::new());
    // 100 MiB held for 31 min + one tick.
    assert_eq!(demo(&world).get("saved.mem_mb_s"), 100 * (31 * 60 + 15));
    Ok(())
}

#[test]
fn forced_stop_records_memory_saved_for_a_joiner_still_holding() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let mut inst = starting(&world, "web")?;
    inst.starter = Some(SessionKey::Id(SessionId("starter".into())));
    hold(&world, &mut inst, "joiner", HolderKind::Agent)?;
    inst.holders[0].rss_at_join = Some(100 * MIB);
    world.store().put_instance(&inst)?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    make_ready(&world, &mut sup);
    world.clock().advance(Duration::from_secs(10));
    let held_ms = world.deps().clock.now().0 - inst.holders[0].since.0;
    let forced = SupervisorRequest::Stop {
        generation: inst.generation.clone(),
        reason: StopReason::Forced,
    };
    request(&world, &inst, &forced)?;

    assert_eq!(sup.on_request(), Next::Exit);
    sup.finish(Some(exited(None)));
    drop(sup);

    // Recorded once, at the stop.
    assert_eq!(demo(&world).get("saved.mem_mb_s"), 100 * held_ms / 1000);
    assert!(held_ms >= 10_000);
    Ok(())
}

#[test]
fn sweep_records_reaps() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    running(&world, "web", MAIN, 100)?;
    world.processes().kill(100);

    let report = sweep(&world.deps())?;

    assert_eq!(report.reaped.len(), 1);
    assert_eq!(report.killed_orphans.len(), 1);
    let t = demo(&world);
    assert_eq!(t.get("reap.dead"), 1);
    assert_eq!(t.get("reap.orphan"), 1);
    Ok(())
}

#[test]
fn sweep_drop_of_a_gone_holder_records_left() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let starter = SessionKey::Id(SessionId("starter".into()));
    joined_web(&world, starter, Some(10 * MIB))?;
    world
        .store()
        .delete_session(&FakeSessions::default_caller().key())?;
    world.clock().advance(Duration::from_secs(3));

    sweep(&world.deps())?;

    assert_eq!(demo(&world).get("saved.mem_mb_s"), 30);
    Ok(())
}

#[test]
fn supervisor_off_samples_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = starting(&world, "web")?;
    let deps = world.deps();
    let mut sup = Supervisor::boot(&deps, &inst.id)?;
    let pgid = sup.child().ok_or("no child")?.pgid;
    world.resources().set(
        pgid,
        Usage {
            rss_bytes: MIB,
            cpu_ms: 1,
        },
    );
    world.clock().advance(Duration::from_secs(1));
    make_ready(&world, &mut sup);
    let now = world.stored(&inst.id)?;
    assert_eq!((now.cold_ms, now.cold_cpu_ms), (None, None));

    request(&world, &inst, &stop_req(&inst))?;
    assert_eq!(sup.on_request(), Next::Exit);
    assert!(!sup.awaits_exit(), "no wait with telemetry off");
    sup.finish(Some(exited(Some(usage_500()))));

    assert_eq!(world.resources().calls(), 0);
    assert_eq!(world.telemetry(), Tallies::default());
    Ok(())
}
