#![cfg(feature = "testing")]
//! An instance that an older timeshare started (an instance record of schema 1): the store
//! refuses every write to it, so `stop` ends it by SIGTERM to its proven supervisor.

mod common;

use common::{MAIN, as_human, hold, identity, running, svc, world};
use std::path::Path;
use timeshare_app::error::AppError;
use timeshare_app::ports::process::SignalError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{TestResult, World, expect_err};
use timeshare_app::usecases::stop::{StopRequest, stop};
use timeshare_app::usecases::stop_many::{Pick, StopMany, stop_many};
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::HolderKind;

const OLDER: AppError = AppError::StateSchema { found: 1, ours: 2 };

fn stop_req(force: bool) -> StopRequest {
    StopRequest {
        cwd: MAIN.into(),
        hint: CallerHint::default(),
        service: timeshare_domain::ids::ServiceName("web".into()),
        variant: None,
        force,
    }
}

/// A running `web` that the default caller holds, with a record of schema 1.
#[track_caller]
fn older_held(world: &World) -> TestResult<Instance> {
    let mut inst = running(world, "web", MAIN, 1000)?;
    hold(world, &mut inst, "sess-test", HolderKind::Agent)?;
    world.store().mark_older_schema_record(&inst.id);
    Ok(inst)
}

#[track_caller]
fn assert_untouched(world: &World, before: &Instance) -> TestResult {
    assert_eq!(
        &world.stored(&before.id)?,
        before,
        "the old record is as it was"
    );
    assert_eq!(world.store().pending_request(&before.id), None);
    assert_eq!(world.processes().notified(), Vec::<ProcessIdentity>::new());
    Ok(())
}

#[test]
fn stop_sends_one_terminate_to_the_proven_supervisor_and_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = older_held(&world)?;

    let report = stop(&world.deps(), &stop_req(false))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(report.warnings, Vec::<String>::new());
    assert_eq!(
        world.processes().supervisors_terminated(),
        vec![identity(1000)]
    );
    assert_untouched(&world, &inst)?;
    Ok(())
}

#[test]
fn stop_with_another_live_holder_leaves_the_record_and_the_process_alone() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "sess-test", HolderKind::Agent)?;
    hold(&world, &mut inst, "s-other", HolderKind::Agent)?;
    world.store().mark_older_schema_record(&inst.id);

    let result = stop(&world.deps(), &stop_req(false));

    assert_eq!(expect_err(result)?, OLDER);
    assert_eq!(world.processes().supervisors_terminated(), vec![]);
    assert_untouched(&world, &inst)?;
    Ok(())
}

#[test]
fn force_stop_terminates_although_another_agent_holds() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "sess-test", HolderKind::Agent)?;
    hold(&world, &mut inst, "s-other", HolderKind::Agent)?;
    world.store().mark_older_schema_record(&inst.id);

    let report = stop(&world.deps(), &stop_req(true))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(
        world.processes().supervisors_terminated(),
        vec![identity(1000)]
    );
    assert_untouched(&world, &inst)?;
    Ok(())
}

#[test]
fn a_supervisor_that_is_not_proven_gets_no_signal_and_the_schema_error() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = older_held(&world)?;
    // The supervisor ends between the reap check and the signal.
    world
        .processes()
        .fail_terminate_supervisor_next(SignalError::Unproven);

    let result = stop(&world.deps(), &stop_req(false));

    assert_eq!(expect_err(result)?, OLDER);
    assert_eq!(world.processes().supervisors_terminated(), vec![]);
    assert_untouched(&world, &inst)?;
    Ok(())
}

#[test]
fn a_dead_supervisor_is_reaped_and_gets_no_signal() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = older_held(&world)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    world.processes().empty_group(1001);

    let report = stop(&world.deps(), &stop_req(false))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert!(
        world.store().instance(&inst.id)?.is_none(),
        "a delete is allowed"
    );
    assert_eq!(world.processes().supervisors_terminated(), vec![]);
    Ok(())
}

#[test]
fn a_signal_error_other_than_unproven_fails_the_stop() -> TestResult {
    let world = world(&[svc("web")], &[]);
    older_held(&world)?;
    world
        .processes()
        .fail_terminate_supervisor_next(SignalError::Io("boom".into()));

    let result = stop(&world.deps(), &stop_req(false));

    assert_ne!(expect_err(result)?, OLDER);
    Ok(())
}

#[test]
fn stop_every_and_stop_linger_share_the_step_and_end_the_older_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let inst = running(&world, "web", MAIN, 1000)?;
    world.store().mark_older_schema_record(&inst.id);
    let req = StopMany {
        pick: Pick::Lingering,
        owned: false,
        only: None,
    };

    let report = stop_many(&world.deps(), Path::new(MAIN), None, &req)?;

    assert_eq!(report.stopped.len(), 1, "{report:?}");
    assert_eq!(
        world.processes().supervisors_terminated(),
        vec![identity(1000)]
    );
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn the_store_error_of_an_older_record_names_stop_and_sweep_and_no_kill() {
    let text = StoreError::Schema { found: 1, ours: 2 }.to_string();

    assert!(text.contains("`timeshare stop <service>`"), "{text}");
    assert!(
        text.contains("`timeshare sweep` removes the record once the instance has ended"),
        "{text}"
    );
    assert!(!text.contains("kill"), "{text}");
}
