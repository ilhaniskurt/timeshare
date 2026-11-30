#![cfg(feature = "testing")]
//! `restart` relaunches an instance in place, with capability takes and no give-back.

mod common;

use common::{MAIN, WT, grant, hold, identity, name, pay, project, running, svc, world};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{
    CallbackLog, FakeSessions, PlayedSupervisor, TestResult, World, expect_err,
};
use timeshare_app::usecases::restart::{RestartRequest, restart};
use timeshare_app::usecases::up::{ServiceReport, UpAction};
use timeshare_domain::capability::TakeRefusal;
use timeshare_domain::claim::Note;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{CapabilityName, InstanceId, ServiceName};
use timeshare_domain::instance::{
    Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason,
};
use timeshare_domain::session::{HolderKind, SessionKey};

const CALLER: &str = "sess-test";

fn caller_key() -> SessionKey {
    FakeSessions::default_caller().key()
}

fn with_pay(name: &str) -> timeshare_app::config::ServiceConfig {
    let mut s = svc(name);
    s.capabilities = vec![pay()];
    s
}

/// A restart request by the default caller, with `--take` words.
fn request(cwd: &str, service: &str, take: &[&str]) -> RestartRequest {
    RestartRequest {
        cwd: cwd.into(),
        hint: CallerHint::default(),
        service: name(service),
        take: common::take(take),
    }
}

fn run(
    world: &World,
    cwd: &str,
    service: &str,
    take: &[&str],
    force: bool,
) -> Result<ServiceReport, AppError> {
    let mut req = request(cwd, service, take);
    req.take.force = force;
    restart(&world.deps(), &req)
}

fn run_from(
    world: &World,
    cwd: &str,
    take: &[&str],
    from: &InstanceId,
    force: bool,
) -> Result<ServiceReport, AppError> {
    let mut req = request(cwd, "web", take);
    req.take.from = Some(from.clone());
    req.take.force = force;
    restart(&world.deps(), &req)
}

/// Plays the supervisor of `inst`: takes its request under the project lock and reports
/// the relaunched child ready. Sleeps are held until then.
fn restart_on_request(world: &World, inst: &Instance) -> PlayedSupervisor {
    let ready = InstanceEvent::Readiness(ReadinessOutcome::Answered);
    world.restart_on_request(inst, vec![ready])
}

/// The request that `supervisor` took. It must have found the instance Restarting.
#[track_caller]
fn taken(supervisor: PlayedSupervisor) -> TestResult<SupervisorRequest> {
    let taken = supervisor.join()?;
    if taken.state != InstanceState::Restarting {
        return Err(format!("the request was taken in state {:?}", taken.state).into());
    }
    Ok(taken.request)
}

#[test]
fn non_holder_refused() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let err = expect_err(run(&world, MAIN, "web", &[], false))?;

    assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    assert_eq!(err.exit_code(), 13);
    assert_eq!(world.store().take_request(&inst.id)?, None);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    assert_eq!(
        world.events().all(),
        Vec::<timeshare_domain::event::Event>::new()
    );

    // With --force a non-holder may restart it.
    let supervisor = restart_on_request(&world, &inst);
    let report = run(&world, MAIN, "web", &[], true)?;
    let SupervisorRequest::Restart { by, note, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert_eq!(report.action, UpAction::Restarted);
    assert_eq!(by, Some(caller_key()));
    assert_eq!(note, None);
    assert_eq!(
        world.event_kinds(&inst.id),
        vec![EventKind::Restarted { note: None }]
    );
    Ok(())
}

#[test]
fn holder_restart_keeps_port_and_holders() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    hold(&world, &mut inst, "human-1", HolderKind::Human)?;
    world.store().require_project_lock(world.lock());
    let supervisor = restart_on_request(&world, &inst);

    let report = run(&world, MAIN, "web", &[], false)?;

    assert_eq!(
        taken(supervisor)?,
        SupervisorRequest::Restart {
            generation: inst.generation.clone(),
            caps_off: BTreeSet::new(),
            by: Some(caller_key()),
            note: None,
        }
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    assert_eq!(report.service, name("web"));
    assert_eq!(report.instance, inst.id);
    assert_eq!(report.port, 20000);
    assert_eq!(report.url, inst.url);
    assert_eq!(report.action, UpAction::Restarted);
    assert_eq!(report.readiness, Some(ReadinessOutcome::Answered));
    assert_eq!(report.holders.len(), 2);
    let after = world.stored(&inst.id)?;
    assert_eq!(after.port, inst.port);
    assert_eq!(after.generation, inst.generation);
    assert_eq!(after.holders, inst.holders);
    assert_eq!(after.state, InstanceState::Ready);
    assert!(!world.lock().project_held(&project()));
    Ok(())
}

#[test]
fn restart_take_grants_free_slot() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    // The primary is not running, so the reserved slot is free.
    let mut wt = running(&world, "web", WT, 100)?;
    hold(&world, &mut wt, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &wt);

    let report = run(&world, WT, "web", &["pay"], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert!(caps_off.is_empty());
    assert_eq!(report.capabilities, BTreeMap::from([(pay(), true)]));
    let grant = &world.stored(&wt.id)?.capabilities[&pay()];
    assert!(grant.on);
    assert!(grant.granted_at.is_some());
    let kinds = world.event_kinds(&wt.id);
    assert!(
        kinds.contains(&EventKind::CapabilityGranted { cap: pay() }),
        "{kinds:?}"
    );
    Ok(())
}

#[test]
fn restart_take_stops_holderless_victim_first() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    let mut wt = running(&world, "web", WT, 200)?;
    hold(&world, &mut wt, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &wt);

    let report = run(&world, WT, "web", &["pay"], false)?;

    taken(supervisor)?;
    assert_eq!(report.capabilities, BTreeMap::from([(pay(), true)]));
    assert_eq!(
        world.store().take_request(&main.id)?,
        Some(SupervisorRequest::Stop {
            generation: main.generation.clone(),
            reason: StopReason::CapabilityEvicted,
        })
    );
    assert_eq!(
        world.stored(&main.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::CapabilityEvicted
        }
    );
    assert_eq!(
        world.event_kinds(&main.id),
        vec![EventKind::CapabilityTaken {
            cap: pay(),
            to: wt.id.clone()
        }]
    );
    assert_eq!(
        world.processes().notified(),
        vec![identity(100), identity(200)]
    );
    Ok(())
}

#[test]
fn restart_without_take_keeps_cap_off_when_grant_rule_refuses() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    let mut wt = running(&world, "web", WT, 100)?;
    hold(&world, &mut wt, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &wt);

    let report = run(&world, WT, "web", &[], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    // limit 1: the only slot is reserved for the primary.
    assert_eq!(caps_off, BTreeSet::from([pay()]));
    assert!(!report.capabilities.get(&pay()).copied().unwrap_or(false));
    Ok(())
}

/// Two worktree instances of `web` with `pay` off: B (ordinal 0, held by the caller)
/// and C (ordinal 1, held by another session). No instance holds `pay` (limit 1): the
/// primary that had it has stopped and is gone from the store.
#[track_caller]
fn freed_slot_world() -> TestResult<(World, Instance, Instance)> {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    let mut c = running(&world, "web", WT, 300)?;
    world.store().delete_instance(&c.id)?;
    c.key.ordinal = 1;
    c.id = c.key.id();
    world.store().put_instance(&c)?;
    hold(&world, &mut c, "other", HolderKind::Agent)?;
    let mut b = running(&world, "web", WT, 100)?;
    hold(&world, &mut b, CALLER, HolderKind::Agent)?;
    Ok((world, b, c))
}

#[track_caller]
fn assert_untouched(world: &World, before: &Instance) -> TestResult {
    assert_eq!(world.store().take_request(&before.id)?, None);
    assert_eq!(&world.stored(&before.id)?, before);
    assert_eq!(world.event_kinds(&before.id), Vec::<EventKind>::new());
    Ok(())
}

#[test]
fn restart_does_not_give_back_to_other_instances() -> TestResult {
    let (world, b, c) = freed_slot_world()?;
    let supervisor = restart_on_request(&world, &b);

    let report = run(&world, WT, "web", &[], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    // The only slot is reserved for the primary; auto_grant does not give it to B.
    assert_eq!(caps_off, BTreeSet::from([pay()]));
    assert!(!report.capabilities.get(&pay()).copied().unwrap_or(false));
    assert!(
        !world
            .event_kinds(&b.id)
            .contains(&EventKind::CapabilityGranted { cap: pay() })
    );
    assert_untouched(&world, &c)?;
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    Ok(())
}

#[test]
fn restart_take_after_slot_freed_grants_it() -> TestResult {
    let (world, b, c) = freed_slot_world()?;
    let supervisor = restart_on_request(&world, &b);

    let report = run(&world, WT, "web", &["pay"], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert!(caps_off.is_empty());
    assert_eq!(report.capabilities, BTreeMap::from([(pay(), true)]));
    assert!(world.stored(&b.id)?.capabilities[&pay()].on);
    assert_untouched(&world, &c)?;
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    Ok(())
}

#[test]
fn from_without_take_is_usage_error() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    let mut b = running(&world, "web", WT, 100)?;
    hold(&world, &mut b, CALLER, HolderKind::Agent)?;
    let main = running(&world, "web", MAIN, 200)?;

    let mut req = request(WT, "web", &[]);
    req.take.from = Some(main.id);
    let err = expect_err(restart(&world.deps(), &req))?;

    assert!(
        matches!(&err, AppError::Usage(m) if m == "--from needs --take"),
        "{err:?}"
    );
    assert_eq!(world.store().take_request(&b.id)?, None);
    Ok(())
}

#[test]
fn restart_frees_slot_of_cap_the_service_no_longer_lists() -> TestResult {
    // `web` no longer lists `pay`, but its running instance still holds the slot. `api`
    // lists it; both of its instances run with it off.
    let world = world(&[svc("web"), with_pay("api")], &[("pay", 2)]);
    let mut a = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut a, "pay")?;
    hold(&world, &mut a, CALLER, HolderKind::Agent)?;
    let mut b = running(&world, "api", MAIN, 200)?;
    hold(&world, &mut b, "other", HolderKind::Agent)?;
    let mut c = running(&world, "api", WT, 300)?;
    hold(&world, &mut c, "third", HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &a);

    run(&world, MAIN, "web", &[], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert_eq!(caps_off, BTreeSet::from([pay()]));
    assert!(!world.stored(&a.id)?.capabilities[&pay()].on);
    assert!(
        world
            .event_kinds(&a.id)
            .contains(&EventKind::CapabilitySlotFreed { cap: pay() })
    );
    for other in [&b, &c] {
        assert_eq!(world.store().take_request(&other.id)?, None);
        let after = world.stored(&other.id)?;
        assert_eq!(after.state, InstanceState::Ready);
        assert!(after.capabilities.is_empty());
        assert_eq!(world.event_kinds(&other.id), Vec::<EventKind>::new());
    }
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    Ok(())
}

#[test]
fn restart_event_carries_note() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    inst.holders[0].note = Some(Note::new("fixing login")?);
    world.store().put_instance(&inst)?;
    let supervisor = restart_on_request(&world, &inst);

    run(&world, MAIN, "web", &[], false)?;

    let SupervisorRequest::Restart { note, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert_eq!(note.as_deref(), Some("fixing login"));
    let restarted: Vec<_> = world
        .events()
        .all()
        .into_iter()
        .filter(|e| matches!(e.kind, EventKind::Restarted { .. }))
        .collect();
    assert_eq!(restarted.len(), 1);
    assert_eq!(
        restarted[0].kind,
        EventKind::Restarted {
            note: Some("fixing login".into())
        }
    );
    assert_eq!(restarted[0].actor, Some((caller_key(), "test".into())));
    assert_eq!(restarted[0].instance, inst.id);
    Ok(())
}

#[test]
fn restart_take_refused_against_human_held() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    hold(&world, &mut main, "human-1", HolderKind::Human)?;
    let mut wt = running(&world, "web", WT, 200)?;
    hold(&world, &mut wt, CALLER, HolderKind::Agent)?;
    let (main_before, wt_before) = (world.stored(&main.id)?, world.stored(&wt.id)?);

    let err = expect_err(run_from(&world, WT, &["pay"], &main.id, true))?;

    assert_eq!(
        err,
        AppError::TakeRefused {
            service: ServiceName("web".into()),
            cap: CapabilityName("pay".into()),
            refusal: TakeRefusal::HumanHeld {
                instance: main.id.clone()
            },
        }
    );
    assert_eq!(err.exit_code(), 12);
    for before in [&main_before, &wt_before] {
        assert_eq!(world.store().take_request(&before.id)?, None);
        assert_eq!(&world.stored(&before.id)?, before);
    }
    assert_eq!(
        world.events().all(),
        Vec::<timeshare_domain::event::Event>::new()
    );
    Ok(())
}

/// Whether `victim` has a pending request (it stays), and the last event sequence.
fn pending_and_seq(deps: &Deps, victim: &InstanceId) -> TestResult<(bool, u64)> {
    let pending = deps.store.take_request(victim)?;
    if let Some(request) = &pending {
        deps.store.put_request(victim, request)?;
    }
    Ok((pending.is_some(), deps.events.last_seq()?))
}

#[test]
fn restart_take_relaunches_held_victim_without_cap() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1)]);
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    hold(&world, &mut main, "other", HolderKind::Agent)?;
    let mut wt = running(&world, "web", WT, 200)?;
    hold(&world, &mut wt, CALLER, HolderKind::Agent)?;

    // The victim has another live holder: an agent needs --force.
    let err = expect_err(run_from(&world, WT, &["pay"], &main.id, false))?;
    assert!(
        matches!(
            err,
            AppError::TakeRefused {
                refusal: TakeRefusal::NeedsForce { .. },
                ..
            }
        ),
        "{err:?}"
    );

    // When the victim's grant is stored off, its request exists and no event is out yet.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let callbacks = CallbackLog::default();
    {
        let (deps, seen, victim) = (world.deps(), Arc::clone(&seen), main.id.clone());
        let log = callbacks.clone();
        world
            .store()
            .on_put_instance(Box::new(move |inst: &Instance| {
                if inst.id != victim || inst.capabilities[&pay()].on {
                    return;
                }
                log.record(|| {
                    seen.lock()?.push(pending_and_seq(&deps, &victim)?);
                    Ok(())
                });
            }));
    }
    let supervisor = restart_on_request(&world, &wt);

    let report = run_from(&world, WT, &["pay"], &main.id, true)?;

    taken(supervisor)?;
    callbacks.check()?;
    assert_eq!(report.capabilities, BTreeMap::from([(pay(), true)]));
    let after = world.stored(&main.id)?;
    assert_eq!(after.state, InstanceState::Ready);
    assert!(
        !after.capabilities[&pay()].on,
        "the victim grant is stored off"
    );
    assert_eq!(
        world.store().take_request(&main.id)?,
        Some(SupervisorRequest::Restart {
            generation: main.generation.clone(),
            caps_off: BTreeSet::from([pay()]),
            by: Some(caller_key()),
            note: None,
        })
    );
    let seen = seen.lock()?.clone();
    assert_eq!(seen.len(), 1);
    let (request_written, seq_then) = seen[0];
    assert!(request_written);
    let taken: Vec<_> = world
        .events()
        .all()
        .into_iter()
        .filter(|e| e.instance == main.id)
        .collect();
    assert_eq!(taken.len(), 1);
    assert_eq!(
        taken[0].kind,
        EventKind::CapabilityTaken {
            cap: pay(),
            to: wt.id.clone()
        }
    );
    assert!(taken[0].seq > seq_then);
    Ok(())
}

#[test]
fn no_instance_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);

    let err = expect_err(run(&world, MAIN, "web", &[], false))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(err.exit_code(), 17);
    Ok(())
}

#[test]
fn stopping_instance_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    inst.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    world.store().put_instance(&inst)?;

    let err = expect_err(run(&world, MAIN, "web", &[], false))?;

    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    assert_eq!(world.store().take_request(&inst.id)?, None);
    Ok(())
}

#[test]
fn take_of_unknown_or_unlisted_cap_is_usage_error() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 1), ("ship", 1)]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;

    for (cap, message) in [
        ("nope", "unknown capability 'nope'"),
        ("ship", "web does not use capability 'ship'"),
    ] {
        let err = expect_err(run(&world, MAIN, "web", &[cap], false))?;
        assert_eq!(err, AppError::Usage(message.into()));
    }
    assert_eq!(world.store().take_request(&inst.id)?, None);
    Ok(())
}

#[test]
fn restart_auto_grants_free_non_reserved_slot() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 2)]);
    let mut wt = running(&world, "web", WT, 100)?;
    hold(&world, &mut wt, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &wt);

    let report = run(&world, WT, "web", &[], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert!(caps_off.is_empty());
    assert_eq!(report.capabilities, BTreeMap::from([(pay(), true)]));
    assert!(
        world
            .event_kinds(&wt.id)
            .contains(&EventKind::CapabilityGranted { cap: pay() })
    );
    Ok(())
}

#[test]
fn restart_on_dead_supervisor_with_live_group_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().keep_group(101);

    for (cwd, text) in [
        (
            MAIN,
            "web in this checkout is waiting for process group 101 to exit; see timeshare doctor",
        ),
        // The caller's own claim picks the instance in the other checkout.
        (
            WT,
            "web is waiting for process group 101 to exit; see timeshare doctor",
        ),
    ] {
        let err = expect_err(run(&world, cwd, "web", &[], false))?;

        assert_eq!(err, AppError::Busy(text.into()));
        assert_eq!(err.exit_code(), 18);
        assert_eq!(world.store().take_request(&inst.id)?, None);
        assert_eq!(
            world.spawner().launches(),
            Vec::<(
                timeshare_app::ports::process::ResolvedLaunch,
                std::path::PathBuf
            )>::new()
        );
    }
    Ok(())
}
