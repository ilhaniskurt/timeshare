#![cfg(feature = "testing")]
//! `up` resolves every service and plans every start before it changes anything.

mod common;

use common::{MAIN, WT, hold, project, req, running, svc, take, world};
use timeshare_app::error::AppError;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{FAKE_BOOT, TestResult, World, expect_err};
use timeshare_app::usecases::up::up;
use timeshare_domain::capability::{Grant, TakeRefusal};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{CapabilityName, ServiceName};
use timeshare_domain::instance::{Instance, InstanceState, ReadinessOutcome, StopReason};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;

#[track_caller]
fn assert_nothing_started(world: &World, before: &[Instance]) -> TestResult {
    assert_eq!(world.store().instances()?, before);
    assert_eq!(
        world.spawner().supervisors(),
        Vec::<timeshare_domain::ids::InstanceId>::new()
    );
    assert_eq!(
        world.spawner().launches(),
        Vec::<(
            timeshare_app::ports::process::ResolvedLaunch,
            std::path::PathBuf
        )>::new()
    );
    assert_eq!(
        world.events().all(),
        Vec::<timeshare_domain::event::Event>::new()
    );
    for inst in before {
        assert_eq!(world.store().pending_request(&inst.id), None);
    }
    Ok(())
}

#[test]
fn up_reaps_instance_with_dead_supervisor_first() -> TestResult {
    let world = world(&[svc("web")], &[("pay", 1)]);
    let mut proven = running(&world, "web", MAIN, 100)?;
    proven.capabilities.insert(
        CapabilityName("pay".into()),
        Grant {
            on: true,
            granted_at: Some(proven.started_at),
        },
    );
    world.store().put_instance(&proven)?;
    let gone = running(&world, "web", WT, 200)?;
    let reused = running(&world, "web", "/w/other", 300)?;
    world.processes().kill(100);
    world.processes().kill(200);
    world.processes().kill(201);
    world.processes().kill(300);
    // Pid 301 now belongs to another process (a later start time): probe gives Different.
    world.processes().add_live(ProcessIdentity {
        pid: 301,
        start_ticks: 2,
        boot_id: FAKE_BOOT.into(),
    });
    // Their groups are proven empty; a group with members would stay pending.
    world.processes().empty_group(201);
    world.processes().empty_group(301);
    world.store().require_project_lock(world.lock());

    let result = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto));

    // No supervisor answers in this test, so the new instance times out.
    let Err(AppError::Readiness { outcome, .. }) = result else {
        return Err(format!("{result:?}").into());
    };
    assert_eq!(outcome, ReadinessOutcome::TimedOut);
    assert_eq!(
        world.processes().killed(),
        vec![101],
        "only the proven child"
    );
    for inst in [&gone, &reused] {
        assert_eq!(world.store().instance(&inst.id)?, None);
    }
    // The reaped slot in the caller's checkout holds the new start.
    let restarted = world
        .store()
        .instance(&proven.id)?
        .ok_or("the instance is not stored")?;
    assert_eq!(restarted.generation.0, "gen-1");
    let swept = EventKind::Stopped {
        reason: StopReason::Swept,
    };
    let freed = EventKind::CapabilitySlotFreed {
        cap: CapabilityName("pay".into()),
    };
    assert_eq!(events_of(&world, &proven), vec![swept.clone(), freed]);
    assert_eq!(events_of(&world, &gone), vec![swept.clone()]);
    assert_eq!(events_of(&world, &reused), vec![swept]);
    Ok(())
}

fn events_of(world: &World, inst: &Instance) -> Vec<EventKind> {
    world
        .events()
        .all()
        .into_iter()
        .filter(|e| e.instance == inst.id)
        .filter(|e| e.kind != EventKind::Started)
        .map(|e| e.kind)
        .collect()
}

#[test]
fn own_slot_stopping_returns_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    world.store().put_instance(&inst)?;
    let before = world.store().instances()?;
    world.store().require_project_lock(world.lock());

    let err = expect_err(up(&world.deps(), &req(MAIN, &["web"], Mode::Auto)))?;

    assert_eq!(
        err,
        AppError::Busy(
            "web in this checkout is stopping; run the command again in a few seconds".into()
        )
    );
    assert_eq!(err.exit_code(), 18);
    assert_nothing_started(&world, &before)?;
    assert!(!world.lock().project_held(&project()));
    Ok(())
}

#[test]
fn up_on_dead_supervisor_with_live_group_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = running(&world, "web", MAIN, 100)?;
    world.processes().kill(100);
    world.processes().kill(101);
    // The leader is gone but other members of its group live on.
    world.processes().keep_group(101);
    let first = world.deps().clock.now();
    world.store().require_project_lock(world.lock());
    let mut expected = inst;
    expected.orphan_since = Some(first);

    // Even after 10 minutes, the record is never dropped.
    for wait in [60, 11 * 60, 60 * 60] {
        let err = expect_err(up(&world.deps(), &req(MAIN, &["web"], Mode::Auto)))?;

        assert_eq!(
            err,
            AppError::Busy(
                "web in this checkout is waiting for process group 101 to exit; see timeshare doctor"
                    .into()
            )
        );
        assert_eq!(err.exit_code(), 18);
        assert_nothing_started(&world, std::slice::from_ref(&expected))?;
        assert!(!world.lock().project_held(&project()));
        world.clock().advance(std::time::Duration::from_secs(wait));
    }
    Ok(())
}

#[test]
fn up_auto_mismatch_starts_nothing_and_lists_hints() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running(&world, "web", MAIN, 100)?;
    let before = world.store().instances()?;
    world.store().require_project_lock(world.lock());

    let err = expect_err(up(&world.deps(), &req(WT, &["web"], Mode::Auto)))?;

    assert_eq!(err.exit_code(), 10, "{err:?}");
    let hints = err.hint_commands();
    assert!(
        hints.contains(&"timeshare up web --shared".to_owned()),
        "{hints:?}"
    );
    assert!(
        hints.contains(&"timeshare up web --here".to_owned()),
        "{hints:?}"
    );
    assert_nothing_started(&world, &before)?;
    let sessions = world.store().sessions()?;
    assert_eq!(sessions.len(), 1, "only the caller's session is written");
    assert_eq!(sessions[0].label, "test");
    assert!(!world.lock().project_held(&project()));
    Ok(())
}

#[test]
fn up_dependency_mismatch_aborts_whole_up() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![ServiceName("api".into())];
    let world = world(&[svc("api"), web], &[]);
    running(&world, "api", MAIN, 100)?;
    let before = world.store().instances()?;
    world.store().require_project_lock(world.lock());

    let err = expect_err(up(&world.deps(), &req(WT, &["web"], Mode::Here)))?;

    let AppError::Unresolved {
        reports, requested, ..
    } = &err
    else {
        return Err(format!("{err:?}").into());
    };
    let unresolved: Vec<&str> = reports.iter().map(|r| r.service.0.as_str()).collect();
    assert_eq!(unresolved, vec!["api"]);
    assert_eq!(requested, &vec![ServiceName("web".into())]);
    let hints = err.hint_commands();
    assert!(
        hints.contains(&"timeshare up web --shared-deps".to_owned()),
        "{hints:?}"
    );
    assert!(
        hints.contains(&"timeshare up api --here".to_owned()),
        "{hints:?}"
    );
    assert_nothing_started(&world, &before)?;
    Ok(())
}

#[test]
fn up_capacity_refusal_aborts() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let world = world(&[web], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;
    let before = world.store().instances()?;
    world.store().require_project_lock(world.lock());

    let err = expect_err(up(&world.deps(), &req(WT, &["web"], Mode::Here)))?;

    let AppError::Capacity { service, refusal } = &err else {
        return Err(format!("{err:?}").into());
    };
    assert_eq!(service, &ServiceName("web".into()));
    assert_eq!(refusal.instances, vec![inst.id.clone()]);
    assert_eq!(err.exit_code(), 11);
    assert_nothing_started(&world, &before)?;
    Ok(())
}

#[test]
fn up_disabled_service_is_not_found() -> TestResult {
    let mut web = svc("web");
    web.enabled = false;
    let world = world(&[web], &[]);

    for name in ["web", "nope"] {
        let err = expect_err(up(&world.deps(), &req(MAIN, &[name], Mode::Auto)))?;
        assert_eq!(err, AppError::NotFound(format!("service '{name}'")));
        assert_eq!(err.exit_code(), 17);
    }
    Ok(())
}

#[test]
fn up_take_unknown_capability_is_usage() -> TestResult {
    let world = world(&[svc("web")], &[("pay", 1)]);
    let mut r = req(MAIN, &["web"], Mode::Auto);
    r.take = take(&["nope"]);

    let err = expect_err(up(&world.deps(), &r))?;

    assert_eq!(err.exit_code(), 2, "{err:?}");
    Ok(())
}

#[test]
fn up_take_refusal_aborts() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![CapabilityName("pay".into())];
    let world = world(&[web], &[("pay", 1)]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.capabilities.insert(
        CapabilityName("pay".into()),
        Grant {
            on: true,
            granted_at: Some(inst.started_at),
        },
    );
    hold(&world, &mut inst, "human", HolderKind::Human)?;
    let before = world.store().instances()?;
    world.store().require_project_lock(world.lock());
    let mut r = req(WT, &["web"], Mode::Here);
    r.take = take(&["all"]);
    r.take.from = Some(inst.id.clone());

    let err = expect_err(up(&world.deps(), &r))?;

    assert_eq!(
        err,
        AppError::TakeRefused {
            service: ServiceName("web".into()),
            cap: CapabilityName("pay".into()),
            refusal: TakeRefusal::HumanHeld {
                instance: inst.id.clone()
            },
        }
    );
    assert_nothing_started(&world, &before)?;
    Ok(())
}
