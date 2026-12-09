#![cfg(feature = "testing")]
//! `restart` relaunches an instance in place, with capability takes and no give-back.

mod common;

use common::{
    MAIN, WT, answer, as_human, grant, hold, human_claims, identity, name, pay, project,
    req as up_request, running, running_elsewhere, running_variant, svc, world,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use timeshare_app::config::{ReadyOverride, ServiceConfig};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::ports::logs::LogSink;
use timeshare_app::ports::process::ExitInfo;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{
    CallbackLog, FakeSessions, PlayedSupervisor, TestResult, World, expect_err,
};
use timeshare_app::usecases::restart::{RestartRequest, restart, restart_with};
use timeshare_app::usecases::supervise::Supervisor;
use timeshare_app::usecases::up::{ServiceReport, UpAction, up};
use timeshare_app::usecases::up_observer::{CommittedStep, UpObserver};
use timeshare_domain::capability::TakeRefusal;
use timeshare_domain::claim::Note;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{CapabilityName, InstanceId, ServiceName, VariantName};
use timeshare_domain::instance::{
    Blocker, Hold, Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason,
};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{HolderKind, SessionKey};

const CALLER: &str = "sess-test";

fn caller_key() -> SessionKey {
    FakeSessions::default_caller().key()
}

fn with_pay(name: &str) -> ServiceConfig {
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
        variant: None,
        take: common::take(take),
        instance: None,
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
fn a_restart_by_an_agent_keeps_the_linger_of_the_human_who_started_it() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let played = answer(&world);
    up(&world.deps(), &up_request(MAIN, &["web"], Mode::Here))?;
    world
        .sessions()
        .set_caller(Ok(FakeSessions::default_caller()));
    let id = world
        .store()
        .instances()?
        .first()
        .ok_or("no instance")?
        .id
        .clone();
    let mut inst = world.stored(&id)?;
    assert_eq!(inst.linger, Duration::from_mins(10));
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &inst);

    run(&world, MAIN, "web", &[], false)?;

    taken(supervisor)?;
    assert_eq!(world.stored(&id)?.linger, Duration::from_mins(10));
    played.check()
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

/// A restart of the instance `id` of `service`, asked from `cwd`.
fn run_instance(
    world: &World,
    cwd: &str,
    service: &str,
    take: &[&str],
    id: &InstanceId,
) -> Result<ServiceReport, AppError> {
    let mut req = request(cwd, service, take);
    req.instance = Some(id.clone());
    restart(&world.deps(), &req)
}

/// The human holds `web` in MAIN and in WT.
#[track_caller]
fn held_in_both(world: &World) -> TestResult<(Instance, Instance)> {
    as_human(world);
    let mut main = running(world, "web", MAIN, 100)?;
    human_claims(world, &mut main)?;
    let mut wt = running(world, "web", WT, 200)?;
    human_claims(world, &mut wt)?;
    Ok((main, wt))
}

#[test]
fn restart_targets_the_exact_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (main, wt) = held_in_both(&world)?;
    let supervisor = restart_on_request(&world, &wt);

    // Without `instance`, the held instance of this checkout would be the one.
    let report = run_instance(&world, MAIN, "web", &[], &wt.id)?;

    taken(supervisor)?;
    assert_eq!(report.instance, wt.id);
    assert_eq!(report.action, UpAction::Restarted);
    assert_eq!(world.store().take_request(&main.id)?, None);
    assert_eq!(world.stored(&main.id)?.state, InstanceState::Ready);
    assert_eq!(world.event_kinds(&main.id), Vec::<EventKind>::new());
    assert_eq!(
        world.event_kinds(&wt.id),
        vec![EventKind::Restarted { note: None }]
    );
    Ok(())
}

#[test]
fn restart_without_instance_still_picks_by_service() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (main, wt) = held_in_both(&world)?;
    let supervisor = restart_on_request(&world, &main);

    let report = run(&world, MAIN, "web", &[], false)?;

    taken(supervisor)?;
    assert_eq!(report.instance, main.id);
    assert_eq!(world.store().take_request(&wt.id)?, None);
    Ok(())
}

#[test]
fn restart_uses_the_config_of_the_instance_checkout() -> TestResult {
    // Only the config of WT lets `web` use `pay`.
    let world = world(&[svc("web")], &[("pay", 1)]);
    let deps = world.deps();
    let mut loaded = deps
        .config
        .load(WT.as_ref(), &deps.runtimes)?
        .ok_or("no config for WT")?;
    loaded.config.services.insert(name("web"), with_pay("web"));
    world.config().set(WT, loaded);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 200)?;
    human_claims(&world, &mut wt)?;

    // The config of MAIN, where the request is made, refuses the capability.
    let err = expect_err(run(&world, MAIN, "web", &["pay"], false))?;
    assert!(matches!(err, AppError::Usage(_)), "{err:?}");

    let supervisor = restart_on_request(&world, &wt);
    let report = run_instance(&world, MAIN, "web", &["pay"], &wt.id)?;

    taken(supervisor)?;
    assert_eq!(report.capabilities, BTreeMap::from([(pay(), true)]));
    assert!(world.stored(&wt.id)?.capabilities[&pay()].on);
    Ok(())
}

#[test]
fn restart_of_an_unheld_instance_is_forbidden() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut main = running(&world, "web", MAIN, 100)?;
    human_claims(&world, &mut main)?;
    let wt = running(&world, "web", WT, 200)?;

    let err = expect_err(run_instance(&world, MAIN, "web", &[], &wt.id))?;

    assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    assert_eq!(world.store().take_request(&wt.id)?, None);
    assert_eq!(world.store().take_request(&main.id)?, None);
    assert_eq!(world.stored(&wt.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn restart_of_an_instance_of_another_project_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let other = running_elsewhere(&world, "web", 100)?;

    let err = expect_err(run_instance(&world, MAIN, "web", &[], &other.id))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(world.store().take_request(&other.id)?, None);
    Ok(())
}

#[test]
fn restart_of_a_gone_instance_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (main, _) = held_in_both(&world)?;
    let missing = InstanceId("web@missing".into());

    let err = expect_err(run_instance(&world, MAIN, "web", &[], &missing))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(world.store().take_request(&main.id)?, None);
    Ok(())
}

#[test]
fn restart_of_an_instance_of_another_service_is_usage() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let (_, wt) = held_in_both(&world)?;

    let err = expect_err(run_instance(&world, MAIN, "api", &[], &wt.id))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(world.store().take_request(&wt.id)?, None);
    Ok(())
}

#[test]
fn restart_returns_the_config_error_of_the_instance_checkout() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (_, wt) = held_in_both(&world)?;
    world
        .config()
        .set_error(WT, ConfigError::message("broken".into()));

    let err = expect_err(run_instance(&world, MAIN, "web", &[], &wt.id))?;

    assert_eq!(err.exit_code(), 3);
    assert_eq!(world.store().take_request(&wt.id)?, None);
    Ok(())
}

#[test]
fn restart_targets_a_second_instance_of_the_same_checkout() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut first = running(&world, "web", WT, 200)?;
    human_claims(&world, &mut first)?;
    let mut second = first.clone();
    second.key.ordinal = 1;
    second.id = second.key.id();
    second.supervisor = Some(identity(300));
    second.child = Some(identity(301));
    second.child_pgid = Some(301);
    world.processes().add_live(identity(300));
    world.processes().add_live(identity(301));
    world.processes().add_group(301);
    world.store().put_instance(&second)?;
    let supervisor = restart_on_request(&world, &second);

    let report = run_instance(&world, WT, "web", &[], &second.id)?;

    taken(supervisor)?;
    assert_eq!(report.instance, second.id);
    assert_eq!(world.store().take_request(&first.id)?, None);
    Ok(())
}

#[test]
fn restart_of_an_unsettled_exact_instance_names_the_caller_checkout() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (_, wt) = held_in_both(&world)?;
    world.processes().kill(200);
    world.processes().kill(201);
    world.processes().keep_group(201);

    // The request comes from MAIN, so the instance in WT is not "in this checkout".
    let err = expect_err(run_instance(&world, MAIN, "web", &[], &wt.id))?;

    assert_eq!(
        err,
        AppError::Busy("web is waiting for process group 201 to exit; see timeshare doctor".into())
    );
    Ok(())
}

#[test]
fn restart_of_an_instance_whose_checkout_is_another_project_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (main, wt) = held_in_both(&world)?;
    let deps = world.deps();
    let mut loaded = deps
        .config
        .load(WT.as_ref(), &deps.runtimes)?
        .ok_or("no config for WT")?;
    loaded.config.name = "renamed".into();
    world.config().set(WT, loaded);

    let err = expect_err(run_instance(&world, MAIN, "web", &[], &wt.id))?;

    let AppError::NotFound(text) = &err else {
        return Err(format!("expected NotFound, got {err:?}").into());
    };
    assert!(text.contains("another project"), "{text}");
    assert_eq!(world.store().take_request(&wt.id)?, None);
    assert_eq!(world.store().take_request(&main.id)?, None);
    Ok(())
}

#[test]
fn restart_of_a_stopped_instance_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let (_, mut wt) = held_in_both(&world)?;
    wt.state = InstanceState::Stopped {
        reason: StopReason::Requested,
    };
    world.store().put_instance(&wt)?;

    let err = expect_err(run_instance(&world, MAIN, "web", &[], &wt.id))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(world.store().take_request(&wt.id)?, None);
    Ok(())
}

/// Keeps what `restart_with` tells it, in order.
#[derive(Default)]
struct Told(Mutex<Vec<String>>);

impl Told {
    fn push(&self, what: String) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(what);
    }

    fn all(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl UpObserver for Told {
    fn planned(&self, services: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        let each: Vec<String> = services
            .iter()
            .map(|(s, waits)| format!("{}+{}", s.0, waits.len()))
            .collect();
        self.push(format!("planned {}", each.join(",")));
        Ok(())
    }
    fn committed(&self, step: &CommittedStep) -> Result<(), AppError> {
        self.push(format!("committed {} {:?}", step.service.0, step.action));
        Ok(())
    }
    fn ready(&self, service: &ServiceName, outcome: ReadinessOutcome) -> Result<(), AppError> {
        self.push(format!("ready {} {}", service.0, outcome.word()));
        Ok(())
    }
    fn waiting(&self, _: &ServiceName, _: &[ServiceName]) -> Result<(), AppError> {
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}

#[test]
fn restart_with_tells_the_observer_planned_committed_ready_for_the_one_service() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    world.store().require_project_lock(world.lock());
    let supervisor = restart_on_request(&world, &inst);
    let told = Told::default();

    let report = restart_with(&world.deps(), &request(MAIN, "web", &[]), &told)?;
    taken(supervisor)?;

    assert_eq!(report.action, UpAction::Restarted);
    assert_eq!(
        told.all(),
        vec![
            "planned web+0".to_owned(),
            "committed web Restarted".to_owned(),
            "ready web ready".to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn restart_with_an_observer_that_fails_ends_the_restart_with_its_error() -> TestResult {
    struct Refuses;
    impl UpObserver for Refuses {
        fn planned(&self, _: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
            Err(AppError::Cancelled)
        }
        fn committed(&self, _: &CommittedStep) -> Result<(), AppError> {
            Ok(())
        }
        fn ready(&self, _: &ServiceName, _: ReadinessOutcome) -> Result<(), AppError> {
            Ok(())
        }
        fn waiting(&self, _: &ServiceName, _: &[ServiceName]) -> Result<(), AppError> {
            Ok(())
        }
        fn cancelled(&self) -> Result<bool, AppError> {
            Ok(false)
        }
    }
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;

    let err = expect_err(restart_with(
        &world.deps(),
        &request(MAIN, "web", &[]),
        &Refuses,
    ))?;

    assert_eq!(err, AppError::Cancelled);
    assert_eq!(world.store().take_request(&inst.id)?, None);
    assert_eq!(world.stored(&inst.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn restart_of_a_variant_instance_grants_no_capability() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 2)]);
    let mut inst = running_variant(&world, "web", MAIN, 100, "testdb")?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &inst);

    let report = run(&world, MAIN, "web", &[], false)?;

    let SupervisorRequest::Restart { caps_off, .. } = taken(supervisor)? else {
        return Err("expected a restart request".into());
    };
    assert_eq!(caps_off, BTreeSet::from([pay()]));
    assert_eq!(report.instance, inst.id);
    assert!(report.capabilities.values().all(|on| !on));
    assert!(world.stored(&inst.id)?.capabilities.values().all(|g| !g.on));
    Ok(())
}

#[test]
fn restart_take_of_a_variant_instance_is_a_usage_error() -> TestResult {
    let world = world(&[with_pay("web")], &[("pay", 2)]);
    let mut inst = running_variant(&world, "web", MAIN, 100, "testdb")?;
    hold(&world, &mut inst, CALLER, HolderKind::Agent)?;

    let err = expect_err(run(&world, MAIN, "web", &["pay"], false))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(world.store().take_request(&inst.id)?, None);
    assert_eq!(world.stored(&inst.id)?, inst);
    Ok(())
}

fn in_variant(cwd: &str, service: &str, variant: &str) -> RestartRequest {
    RestartRequest {
        variant: Some(VariantName(variant.into())),
        ..request(cwd, service, &[])
    }
}

#[test]
fn restart_with_variant_restarts_that_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut default = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut default, CALLER, HolderKind::Agent)?;
    let mut in_testdb = running_variant(&world, "web", MAIN, 200, "testdb")?;
    hold(&world, &mut in_testdb, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &in_testdb);

    let report = restart(&world.deps(), &in_variant(MAIN, "web", "testdb"))?;

    taken(supervisor)?;
    assert_eq!(report.instance, in_testdb.id);
    assert_eq!(report.variant, Some(VariantName("testdb".into())));
    assert_eq!(world.stored(&default.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn restart_with_a_variant_that_no_instance_has_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut default = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut default, CALLER, HolderKind::Agent)?;

    let err = expect_err(restart(&world.deps(), &in_variant(MAIN, "web", "testdb")))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(world.stored(&default.id)?, default);
    Ok(())
}

#[test]
fn restart_without_flag_takes_the_default_before_a_held_variant() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut in_testdb = running_variant(&world, "web", MAIN, 200, "testdb")?;
    hold(&world, &mut in_testdb, CALLER, HolderKind::Agent)?;
    let mut default = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut default, CALLER, HolderKind::Agent)?;
    let supervisor = restart_on_request(&world, &default);

    let report = run(&world, MAIN, "web", &[], false)?;

    taken(supervisor)?;
    assert_eq!(report.instance, default.id);
    assert_eq!(world.stored(&in_testdb.id)?.state, InstanceState::Ready);
    Ok(())
}

/// Plays the real supervisor of a held instance while `restart` waits: at the first check
/// for a cancel it takes the restart request and 200 s pass; at the second, the blocker is
/// ready and the supervisor launches.
struct ReleasesHeld<'a> {
    sup: Mutex<Supervisor<'a>>,
    world: &'a World,
    blocker: &'a Instance,
    held: &'a Instance,
    polls: AtomicUsize,
    state_at_request: Mutex<Option<InstanceState>>,
    waiting: Mutex<Vec<(ServiceName, Vec<ServiceName>)>>,
    log: CallbackLog,
}

impl ReleasesHeld<'_> {
    fn play(&self, poll: usize) -> TestResult {
        let deps = self.world.deps();
        let mut sup = self.sup.lock().map_err(|_| "the supervisor is poisoned")?;
        match poll {
            0 => {
                let state = self.world.stored(&self.held.id)?.state;
                *self.state_at_request.lock().map_err(|_| "poisoned")? = Some(state);
                sup.on_request();
                self.world.clock().advance(Duration::from_secs(200));
            }
            1 => {
                {
                    let _lock = deps.lock.project(&self.held.key.project)?;
                    let mut api = self.world.stored(&self.blocker.id)?;
                    api.apply(
                        InstanceEvent::Readiness(ReadinessOutcome::Answered),
                        deps.clock.now(),
                    )?;
                    self.world.store().put_instance(&api)?;
                }
                sup.poll_readiness();
                let _lock = deps.lock.project(&self.held.key.project)?;
                let mut worker = self.world.stored(&self.held.id)?;
                worker.apply(
                    InstanceEvent::Readiness(ReadinessOutcome::Answered),
                    deps.clock.now(),
                )?;
                self.world.store().put_instance(&worker)?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl UpObserver for ReleasesHeld<'_> {
    fn planned(&self, _: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        Ok(())
    }
    fn committed(&self, _: &CommittedStep) -> Result<(), AppError> {
        Ok(())
    }
    fn ready(&self, _: &ServiceName, _: ReadinessOutcome) -> Result<(), AppError> {
        Ok(())
    }
    fn waiting(&self, service: &ServiceName, waits_for: &[ServiceName]) -> Result<(), AppError> {
        self.waiting
            .lock()
            .map_err(|_| AppError::Internal("poisoned".into()))?
            .push((service.clone(), waits_for.to_vec()));
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        let poll = self.polls.fetch_add(1, Ordering::SeqCst);
        self.log.record(|| self.play(poll));
        Ok(false)
    }
}

#[test]
fn restart_of_a_held_instance_waits_for_the_release() -> TestResult {
    let ready_in_30 = ReadyOverride {
        http: None,
        tcp: false,
        timeout_s: Some(30),
        insecure_tls: None,
    };
    let worker_config = ServiceConfig {
        ready: Some(ready_in_30),
        ..svc("worker")
    };
    let world = world(&[svc("api"), worker_config], &[]);
    let api = Instance {
        state: InstanceState::Starting,
        readiness: None,
        last_ready_at: None,
        ..running(&world, "api", MAIN, 600)?
    };
    world.store().put_instance(&api)?;
    let mut worker = running(&world, "worker", MAIN, 500)?;
    world.exit_child(
        501,
        ExitInfo {
            code: Some(0),
            signal: None,
            usage: None,
        },
    );
    worker.state = InstanceState::Starting;
    worker.child = None;
    worker.child_pgid = None;
    worker.last_ready_at = None;
    worker.log_path = world.logs().path(&worker.id);
    worker.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: api.id.clone(),
            generation: api.generation.clone(),
            service: api.key.service.clone(),
        }],
        until: world.deps().clock.now().plus(Duration::from_secs(1000)),
    });
    hold(&world, &mut worker, CALLER, HolderKind::Agent)?;
    world.store().require_project_lock(world.lock());
    let deps = world.deps();
    let driver = ReleasesHeld {
        sup: Mutex::new(Supervisor::boot(&deps, &worker.id)?),
        world: &world,
        blocker: &api,
        held: &worker,
        polls: AtomicUsize::new(0),
        state_at_request: Mutex::default(),
        waiting: Mutex::default(),
        log: CallbackLog::default(),
    };

    let report = restart_with(&deps, &request(MAIN, "worker", &[]), &driver)?;

    driver.log.check()?;
    let state = driver
        .state_at_request
        .lock()
        .map_err(|_| "poisoned")?
        .take();
    assert_eq!(state, Some(InstanceState::Restarting));
    assert_eq!(report.action, UpAction::Restarted);
    assert_eq!(report.waited_for, vec![name("api")]);
    assert_eq!(report.readiness, Some(ReadinessOutcome::Answered));
    assert_eq!(world.spawner().launches().len(), 1);
    assert_eq!(world.stored(&worker.id)?.hold, None);
    let told = driver.waiting.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(told, vec![(name("worker"), vec![name("api")])]);
    Ok(())
}
