#![cfg(feature = "testing")]
//! `leave` with `now`: the instances that the call left and that nobody holds stop at once;
//! without it, the report names the ones that linger.

mod common;

use common::{MAIN, hold, identity, name, project, running, running_variant, svc, world};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use timeshare_app::ports::process::SignalError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{CallbackLog, FakeSessions, TestResult, World};
use timeshare_app::usecases::leave::{Kept, LeaveReport, Lingering, Target, leave_report};
use timeshare_domain::claim::Claim;
use timeshare_domain::ids::{Generation, InstanceId, ProjectId, VariantName};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::session::{HolderKind, SessionKey};

fn hint() -> CallerHint {
    CallerHint::default()
}

fn services(names: &[&str], variant: Option<&str>) -> Target {
    Target::Services {
        names: names.iter().map(|n| name(n)).collect(),
        variant: variant.map(|v| VariantName(v.into())),
    }
}

fn run(world: &World, target: Target, now: bool) -> TestResult<LeaveReport> {
    Ok(leave_report(
        &world.deps(),
        MAIN.as_ref(),
        &hint(),
        target,
        now,
    )?)
}

/// A running `web` in MAIN that the default caller holds.
#[track_caller]
fn held(world: &World) -> TestResult<Instance> {
    let mut inst = running(world, "web", MAIN, 1000)?;
    hold(world, &mut inst, "sess-test", HolderKind::Agent)?;
    Ok(inst)
}

#[track_caller]
fn set_state(world: &World, inst: &Instance, state: InstanceState) -> TestResult {
    let mut inst = world.stored(&inst.id)?;
    inst.state = state;
    world.store().put_instance(&inst)?;
    Ok(())
}

fn stopping_requested() -> InstanceState {
    InstanceState::Stopping {
        reason: StopReason::Requested,
    }
}

#[test]
fn leave_now_stops_an_instance_without_other_holders() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    world.store().require_project_lock(world.lock());

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.left, vec![inst.id.clone()]);
    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert!(report.kept.is_empty() && report.lingering.is_empty());
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let after = world.stored(&inst.id)?;
    assert_eq!(after.state, stopping_requested());
    assert_eq!(after.holders, Vec::<Claim>::new());
    assert_eq!(
        world.store().pending_request(&inst.id),
        Some(SupervisorRequest::Stop {
            generation: Generation("gen-0".into()),
            reason: StopReason::Requested,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(1000)]);
    Ok(())
}

#[test]
fn leave_now_keeps_an_instance_that_another_session_holds() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = held(&world)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.left, vec![inst.id.clone()]);
    assert_eq!(report.stopped, Vec::<InstanceId>::new());
    assert_eq!(
        report.kept,
        vec![Kept {
            id: inst.id.clone(),
            holders: vec!["other".to_owned()],
            reason: None,
        }]
    );
    assert_eq!(report.lingering, vec![]);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    assert_eq!(world.store().pending_request(&inst.id), None);
    assert_eq!(world.processes().notified(), vec![]);
    Ok(())
}

#[test]
fn leave_now_after_a_join_in_between_keeps_it() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    // Another session joins right after the write that removes the claim of the caller.
    // The stop decision must read the instance again, not trust what it held before.
    let joined = AtomicBool::new(false);
    let store = world.store();
    let clock = world.deps().clock.now();
    let other = SessionKey::Id(timeshare_domain::ids::SessionId("late".into()));
    store.put_session(&timeshare_app::testing::session(other.clone(), clock))?;
    let hook_store = Arc::clone(&world.deps().store);
    let log = CallbackLog::default();
    let recorder = log.clone();
    store.on_put_instance(Box::new(move |i| {
        if joined.swap(true, Ordering::SeqCst) || !i.holders.is_empty() {
            return;
        }
        let mut now_held = i.clone();
        now_held.holders.push(Claim {
            session: other.clone(),
            since: clock,
            note: None,
            mismatch: None,
            event_cursor: 0,
            rss_at_join: None,
        });
        recorder.record(|| Ok(hook_store.put_instance(&now_held)?));
    }));

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, Vec::<InstanceId>::new());
    assert_eq!(
        report.kept,
        vec![Kept {
            id: inst.id.clone(),
            holders: vec!["late".to_owned()],
            reason: None,
        }]
    );
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    assert_eq!(world.store().pending_request(&inst.id), None);
    log.check()
}

#[test]
fn a_session_that_is_gone_is_no_holder_for_leave_now() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = held(&world)?;
    hold(&world, &mut inst, "gone", HolderKind::Human)?;
    // The human has been idle past the 12 hour expiry; the caller renews its own session.
    world.clock().advance(Duration::from_hours(13));

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, vec![inst.id]);
    assert_eq!(report.kept, vec![]);
    Ok(())
}

#[test]
fn leave_without_now_reports_lingering() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    let now = world.deps().clock.now();

    let report = run(&world, services(&["web"], None), false)?;

    assert_eq!(
        report.lingering,
        vec![Lingering {
            id: inst.id.clone(),
            port: inst.port,
            until: now.plus(inst.linger),
        }]
    );
    assert!(report.stopped.is_empty() && report.kept.is_empty());
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    assert_eq!(world.store().pending_request(&inst.id), None);
    Ok(())
}

#[test]
fn lingering_ends_at_the_stored_linger_since_plus_linger() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    let since = world.deps().clock.now();
    let mut with_since = world.stored(&inst.id)?;
    with_since.linger_since = Some(since);
    world.store().put_instance(&with_since)?;
    world.clock().advance(Duration::from_secs(30));

    let report = run(&world, services(&["web"], None), false)?;

    assert_eq!(
        report.lingering,
        vec![Lingering {
            id: inst.id,
            port: inst.port,
            until: since.plus(inst.linger),
        }]
    );
    Ok(())
}

#[test]
fn an_instance_that_others_hold_is_not_lingering_and_not_stopped_without_now() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = held(&world)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let report = run(&world, services(&["web"], None), false)?;

    assert_eq!(report.left, vec![inst.id]);
    assert!(report.lingering.is_empty() && report.stopped.is_empty() && report.kept.is_empty());
    Ok(())
}

#[test]
fn an_instance_with_no_linger_is_not_reported_as_lingering() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    let mut zero = world.stored(&inst.id)?;
    zero.linger = Duration::ZERO;
    world.store().put_instance(&zero)?;

    let report = run(&world, services(&["web"], None), false)?;

    assert_eq!(report.left, vec![inst.id]);
    assert_eq!(report.lingering, vec![]);
    Ok(())
}

#[test]
fn leave_now_does_not_touch_an_instance_the_caller_did_not_hold() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let mine = held(&world)?;
    // `api` lingers with nobody holding it; the caller never held it.
    let idle = running(&world, "api", MAIN, 2000)?;

    let report = run(&world, services(&["web", "api"], None), true)?;

    assert_eq!(report.left, vec![mine.id.clone()]);
    assert_eq!(report.stopped, vec![mine.id]);
    assert_eq!(world.stored(&idle.id)?.state, InstanceState::Ready);
    assert_eq!(world.store().pending_request(&idle.id), None);
    Ok(())
}

#[test]
fn leave_all_now_works_across_projects() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    let mut other = inst.clone();
    other.key.project = ProjectId("other-00000001".into());
    other.id = other.key.id();
    // A second supervisor and child for the other project's copy.
    world.processes().add_live(identity(3000));
    world.processes().add_live(identity(3001));
    world.processes().add_group(3001);
    other.supervisor = Some(identity(3000));
    other.child = Some(identity(3001));
    other.child_pgid = Some(3001);
    world.store().put_instance(&other)?;
    world.store().require_project_lock(world.lock());

    let report = leave_report(
        &world.deps(),
        "/nowhere".as_ref(),
        &hint(),
        Target::All,
        true,
    )?;

    let mut stopped = report.stopped;
    stopped.sort();
    let mut want = vec![inst.id.clone(), other.id.clone()];
    want.sort();
    assert_eq!(stopped, want);
    assert_eq!(world.stored(&inst.id)?.state, stopping_requested());
    assert_eq!(world.stored(&other.id)?.state, stopping_requested());
    assert_eq!(world.lock().project_count(&project()), 1);
    assert_eq!(world.lock().project_count(&other.key.project), 1);
    Ok(())
}

#[test]
fn leave_now_on_a_crashed_instance_stops_it_as_stop_does() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    set_state(&world, &inst, InstanceState::Crashed)?;

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(world.stored(&inst.id)?.state, stopping_requested());
    assert!(world.store().pending_request(&inst.id).is_some());
    Ok(())
}

#[test]
fn leave_now_on_a_starting_instance_stops_it() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    set_state(&world, &inst, InstanceState::Starting)?;

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(world.stored(&inst.id)?.state, stopping_requested());
    Ok(())
}

#[test]
fn leave_now_on_an_instance_that_is_already_stopping_asks_for_nothing_more() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    let state = InstanceState::Stopping {
        reason: StopReason::LingerEnded,
    };
    set_state(&world, &inst, state)?;

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(world.stored(&inst.id)?.state, state);
    assert_eq!(world.store().pending_request(&inst.id), None);
    assert_eq!(world.processes().notified(), vec![]);
    Ok(())
}

#[test]
fn leave_without_now_does_not_report_an_instance_that_is_stopping_as_lingering() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    set_state(&world, &inst, stopping_requested())?;

    let report = run(&world, services(&["web"], None), false)?;

    assert_eq!(report.left, vec![inst.id]);
    assert_eq!(report.lingering, vec![]);
    Ok(())
}

#[test]
fn leave_now_reaps_an_instance_whose_supervisor_is_dead() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    world.processes().empty_group(1001);

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(world.store().take_request(&inst.id)?, None);
    Ok(())
}

#[test]
fn leave_now_names_an_instance_that_cannot_stop_yet_and_does_not_fail() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let stuck = held(&world)?;
    let mut fine = running(&world, "api", MAIN, 2000)?;
    hold(&world, &mut fine, "sess-test", HolderKind::Agent)?;
    // The supervisor of `web` is dead and members of its group live on.
    world.processes().kill(1000);
    world.processes().kill(1001);
    world.processes().keep_group(1001);

    let report = run(&world, services(&["web", "api"], None), true)?;

    assert_eq!(report.left.len(), 2);
    assert_eq!(report.stopped, vec![fine.id]);
    assert_eq!(report.kept.len(), 1);
    assert_eq!(report.kept[0].id, stuck.id);
    assert_eq!(report.kept[0].holders, Vec::<String>::new());
    let reason = report.kept[0].reason.clone().ok_or("no reason")?;
    assert!(
        reason.contains(&stuck.id.0) && reason.contains("doctor"),
        "{reason}"
    );
    assert!(!reason.starts_with("not stopped"), "{reason}");
    assert!(
        report.warnings.iter().any(|w| w.starts_with(&stuck.id.0)),
        "{:?}",
        report.warnings
    );
    assert!(world.stored(&stuck.id).is_ok());
    Ok(())
}

#[test]
fn a_notify_failure_is_a_warning_and_the_instance_still_counts_as_stopped() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    world
        .processes()
        .fail_notify_next(SignalError::Io("boom".into()));

    let report = run(&world, services(&["web"], None), true)?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(
        report.warnings,
        vec![format!(
            "could not notify the supervisor of {}: boom",
            inst.id.0
        )]
    );
    assert_eq!(world.stored(&inst.id)?.state, stopping_requested());
    Ok(())
}

#[test]
fn leave_now_with_a_variant_stops_only_the_instances_in_it() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held(&world)?;
    let mut variant = running_variant(&world, "web", MAIN, 2000, "testdb")?;
    hold(&world, &mut variant, "sess-test", HolderKind::Agent)?;

    let report = run(&world, services(&["web"], Some("testdb")), true)?;

    assert_eq!(report.left, vec![variant.id.clone()]);
    assert_eq!(report.stopped, vec![variant.id]);
    assert_eq!(world.stored(&default.id)?.state, InstanceState::Ready);
    assert_eq!(world.stored(&default.id)?.holders.len(), 1);
    Ok(())
}

#[test]
fn leave_now_without_a_variant_stops_the_default_and_every_variant_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held(&world)?;
    let mut variant = running_variant(&world, "web", MAIN, 2000, "testdb")?;
    hold(&world, &mut variant, "sess-test", HolderKind::Agent)?;

    let report = run(&world, services(&["web"], None), true)?;

    let mut stopped = report.stopped;
    stopped.sort();
    let mut want = vec![default.id, variant.id];
    want.sort();
    assert_eq!(stopped, want);
    Ok(())
}

#[test]
fn leave_now_by_project_id_stops_what_nobody_holds() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;

    let report = run(&world, Target::ProjectId(project()), true)?;

    assert_eq!(report.stopped, vec![inst.id]);
    Ok(())
}

#[test]
fn the_caller_is_not_a_holder_for_the_stop_decision() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world)?;
    let key = FakeSessions::default_caller().key();

    let report = run(&world, services(&["web"], None), true)?;

    assert!(!world.stored(&inst.id)?.held_by(&key));
    assert_eq!(report.stopped, vec![inst.id]);
    Ok(())
}
