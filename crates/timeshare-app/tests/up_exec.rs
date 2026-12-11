#![cfg(feature = "testing")]
//! `up` executes its plan layer by layer: joins, restarts, starts, takes and readiness.

mod common;

use common::{
    MAIN, WT, as_human, grant, hold, identity, name, pay, project, req, running, running_elsewhere,
    svc, take, world,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use timeshare_app::config::{ProjectConfig, ServiceConfig};
use timeshare_app::deps::Deps;
use timeshare_app::error::{AppError, Released};
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{
    CallbackLog, FakeLock, FakeSessions, PlayedSupervisor, TestResult, World, expect_err,
};
use timeshare_app::usecases::launch::render_launch;
use timeshare_app::usecases::up::{UpAction, UpReport, up, up_with};
use timeshare_app::usecases::up_observer::{CommittedStep, UpObserver, UpOptions};
use timeshare_domain::capability::TakeRefusal;
use timeshare_domain::capacity::CapacityScope;
use timeshare_domain::claim::Claim;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{InstanceId, InstanceKey, ServiceName, SessionId};
use timeshare_domain::instance::{
    Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason,
};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{HolderKind, SessionKey};
use timeshare_domain::time::Timestamp;

fn caller_key() -> SessionKey {
    FakeSessions::default_caller().key()
}

fn new_id(service: &str, checkout: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), checkout.into(), 0).id()
}

/// Plays the supervisor of every spawned instance: a thread waits for the project lock,
/// then applies `event(instance)`. Sleeps are held until it is done, so the readiness
/// poll cannot pass its deadline first.
#[must_use]
fn supervise(
    world: &World,
    event: impl Fn(&Instance) -> TestResult<InstanceEvent> + Send + Sync + 'static,
) -> CallbackLog {
    let deps = world.deps();
    let clock = world.clock().clone();
    let event = Arc::new(event);
    let played = CallbackLog::default();
    let log = played.clone();
    world
        .spawner()
        .on_spawn_supervisor(Box::new(move |id: &InstanceId| {
            clock.hold_sleeps();
            let (deps, clock, event, id) =
                (deps.clone(), clock.clone(), Arc::clone(&event), id.clone());
            let log = log.clone();
            std::thread::spawn(move || {
                log.record(|| {
                    let _lock = deps.lock.project(&project())?;
                    let mut inst = deps
                        .store
                        .instance(&id)?
                        .ok_or("the spawned instance is not stored")?;
                    inst.apply(event(&inst)?, deps.clock.now())?;
                    deps.store.put_instance(&inst)?;
                    Ok(())
                });
                clock.release_sleeps();
            });
        }));
    played
}

/// Plays the supervisor of `inst`: takes its request under the project lock and reports the
/// restarted child ready (`up` stored Restarting at its commit). Sleeps are held until then.
fn restart_on_request(world: &World, inst: &Instance) -> PlayedSupervisor {
    let ready = InstanceEvent::Readiness(ReadinessOutcome::Answered);
    world.restart_on_request(inst, vec![ready])
}

#[must_use]
fn answer(world: &World) -> CallbackLog {
    supervise(world, |_| {
        Ok(InstanceEvent::Readiness(ReadinessOutcome::Answered))
    })
}

fn actions(report: &UpReport) -> Vec<(ServiceName, UpAction)> {
    report
        .services
        .iter()
        .map(|s| (s.service.clone(), s.action.clone()))
        .collect()
}

#[test]
fn start_writes_instance_spawns_supervisor_and_waits_ready() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    world.store().require_project_lock(world.lock());

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    let id = new_id("web", MAIN);
    let svc_report = &report.services[0];
    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(svc_report.instance, id);
    assert_eq!(svc_report.port, 20000);
    assert_eq!(svc_report.url, "http://localhost:20000");
    assert_eq!(svc_report.readiness, Some(ReadinessOutcome::Answered));
    assert_eq!(svc_report.warnings, Vec::<String>::new());
    assert_eq!(svc_report.holders.len(), 1);
    assert!(svc_report.holders[0].is_caller);

    let inst = world.stored(&id)?;
    assert_eq!(inst.state, InstanceState::Ready);
    assert_eq!(inst.generation.0, "gen-1");
    assert_eq!(inst.scheme, "http");
    assert_eq!(inst.branch.as_deref(), Some("main"));
    assert!(inst.is_primary && !inst.worktree);
    assert_eq!(inst.fingerprint_at_start.full, "fp-/w/main");
    assert_eq!(
        inst.log_path.to_str(),
        Some(&*format!("/fake-logs/{}.log", id.0))
    );
    assert_eq!(inst.supervisor, Some(identity(1000)));
    assert_eq!(inst.holders.len(), 1);
    assert_eq!(inst.holders[0].session, caller_key());
    assert_eq!(inst.starter, Some(caller_key()), "set without telemetry");
    assert_eq!(inst.starter_label.as_deref(), Some("test"));
    assert_eq!(world.spawner().supervisors(), vec![id.clone()]);
    assert_eq!(world.event_kinds(&id), vec![EventKind::Started]);
    assert_eq!(world.lock().ports_count(), 1);
    assert!(!world.lock().project_held(&project()));
    played.check()
}

#[test]
fn join_adds_claim_and_event() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;
    world.store().require_project_lock(world.lock());
    let mut r = req(MAIN, &["web"], Mode::Auto);
    r.note = Some("fixing login".into());

    let report = up(&world.deps(), &r)?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Joined)]);
    let after = world.stored(&inst.id)?;
    assert_eq!(after.holders.len(), 2);
    let claim = &after.holders[1];
    assert_eq!(claim.session, caller_key());
    assert_eq!(
        claim
            .note
            .as_ref()
            .map(timeshare_domain::claim::Note::as_str),
        Some("fixing login")
    );
    assert_eq!(claim.mismatch, None);
    let joined = world.events().all();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].kind, EventKind::HolderJoined);
    assert_eq!(joined[0].actor, Some((caller_key(), "test".into())));
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    let callers: Vec<bool> = report.services[0]
        .holders
        .iter()
        .map(|h| h.is_caller)
        .collect();
    assert_eq!(callers, vec![true, false], "the caller comes first");
    Ok(())
}

#[test]
fn shared_records_mismatch_on_claim() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = running(&world, "web", MAIN, 100)?;

    let report = up(&world.deps(), &req(WT, &["web"], Mode::Shared))?;

    let groups = vec!["other".to_owned()];
    assert_eq!(
        actions(&report),
        vec![(
            name("web"),
            UpAction::JoinedDespiteMismatch {
                groups: groups.clone()
            }
        )]
    );
    assert_eq!(world.stored(&inst.id)?.holders[0].mismatch, Some(groups));
    Ok(())
}

#[test]
fn primary_gets_preferred_port() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(5173);
    let world = world(&[web], &[]);
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(report.services[0].port, 5173);
    assert_eq!(world.stored(&new_id("web", MAIN))?.port, 5173);
    played.check()
}

#[test]
fn port_lock_held_until_instance_written() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    // Ports are machine-global, so the port choice and the write share one ports lock.
    let held: Arc<Mutex<Vec<bool>>> = Arc::default();
    let seen = Arc::clone(&held);
    let lock = world.lock().clone();
    world
        .store()
        .on_put_instance(Box::new(move |inst: &Instance| {
            if inst.state == InstanceState::Starting && inst.supervisor.is_none() {
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(lock.ports_held());
            }
        }));

    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(*held.lock()?, vec![true]);
    assert!(!world.lock().ports_held());
    played.check()
}

#[test]
fn worktree_gets_range_port() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(5173);
    let world = world(&[web], &[]);
    running(&world, "web", MAIN, 100)?; // holds 20000
    world.ports().set_bound(20001, true);
    let played = answer(&world);

    let report = up(&world.deps(), &req(WT, &["web"], Mode::Here))?;

    assert_eq!(report.services[0].port, 20002);
    assert_eq!(report.services[0].url, "http://localhost:20002");
    let inst = world.stored(&new_id("web", WT))?;
    assert!(!inst.is_primary && inst.worktree);
    played.check()
}

fn with_pay(limit_without: bool) -> ServiceConfig {
    let mut web = svc("web");
    web.capabilities = vec![pay()];
    if limit_without {
        web.without.insert(
            pay(),
            timeshare_app::config::Toggle {
                env: BTreeMap::from([("Payments__Enabled".into(), "false".into())]),
                args: Vec::new(),
            },
        );
    }
    web
}

#[test]
fn primary_gets_capability_worktree_gets_without_env() -> TestResult {
    let world = world(&[with_pay(true)], &[("pay", 1)]);
    let played = answer(&world);
    let deps = world.deps();

    let main = up(&deps, &req(MAIN, &["web"], Mode::Auto))?;
    let wt = up(&deps, &req(WT, &["web"], Mode::Here))?;

    assert_eq!(
        main.services[0].capabilities,
        BTreeMap::from([(pay(), true)])
    );
    assert_eq!(
        wt.services[0].capabilities,
        BTreeMap::from([(pay(), false)])
    );
    let main_inst = world.stored(&new_id("web", MAIN))?;
    let wt_inst = world.stored(&new_id("web", WT))?;
    assert_eq!(
        world.event_kinds(&main_inst.id),
        vec![
            EventKind::Started,
            EventKind::CapabilityGranted { cap: pay() }
        ]
    );
    assert_eq!(world.event_kinds(&wt_inst.id), vec![EventKind::Started]);

    let cfg = |root: &str| -> TestResult<ProjectConfig> {
        let loaded = deps.config.load(root.as_ref(), &deps.runtimes)?;
        Ok(loaded.ok_or("no config for the checkout")?.config)
    };
    let main_cfg = cfg(MAIN)?;
    let wt_cfg = cfg(WT)?;
    let web = &wt_cfg.services[&name("web")];
    let (wt_launch, _) = render_launch(&deps, &wt_cfg, web, &wt_inst, &BTreeMap::new())?;
    let (main_launch, _) = render_launch(&deps, &main_cfg, web, &main_inst, &BTreeMap::new())?;
    assert_eq!(
        wt_launch.env.get("Payments__Enabled").map(String::as_str),
        Some("false")
    );
    assert_eq!(wt_launch.argv, vec!["fake-server", "--port", "20001"]);
    assert_eq!(main_launch.env.get("Payments__Enabled"), None);
    played.check()
}

#[test]
fn take_free_slot_no_disturbance() -> TestResult {
    let world = world(&[with_pay(false)], &[("pay", 2)]);
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    let played = answer(&world);
    let mut r = req(WT, &["web"], Mode::Here);
    r.take = take(&["pay"]);

    let report = up(&world.deps(), &r)?;

    assert_eq!(
        report.services[0].capabilities,
        BTreeMap::from([(pay(), true)])
    );
    assert_eq!(world.store().take_request(&main.id)?, None);
    assert_eq!(
        world.processes().notified(),
        Vec::<timeshare_domain::process::ProcessIdentity>::new()
    );
    assert_eq!(world.event_kinds(&main.id), Vec::<EventKind>::new());
    played.check()
}

#[test]
fn take_evicts_holderless_with_stop_request() -> TestResult {
    let world = world(&[with_pay(false)], &[("pay", 1)]);
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    let played = answer(&world);
    let mut r = req(WT, &["web"], Mode::Here);
    r.take = take(&["pay"]);

    let report = up(&world.deps(), &r)?;

    let started = new_id("web", WT);
    assert_eq!(
        report.services[0].capabilities,
        BTreeMap::from([(pay(), true)])
    );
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
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    assert_eq!(
        world.event_kinds(&main.id),
        vec![EventKind::CapabilityTaken {
            cap: pay(),
            to: started
        }]
    );
    played.check()
}

#[test]
fn take_relaunches_held_victim_without_cap() -> TestResult {
    let world = world(&[with_pay(false)], &[("pay", 1)]);
    let mut wt = running(&world, "web", WT, 100)?;
    grant(&world, &mut wt, "pay")?;
    // The caller itself holds the worktree instance.
    hold(&world, &mut wt, "sess-test", HolderKind::Agent)?;
    let played = answer(&world);
    let mut r = req(MAIN, &["web"], Mode::Here);
    r.take = take(&["pay"]);
    r.note = Some("payments work".into());

    up(&world.deps(), &r)?;

    assert_eq!(
        world.store().take_request(&wt.id)?,
        Some(SupervisorRequest::Restart {
            generation: wt.generation.clone(),
            caps_off: BTreeSet::from([pay()]),
            by: Some(caller_key()),
            note: Some("payments work".into()),
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    assert_eq!(
        world.event_kinds(&wt.id),
        vec![EventKind::CapabilityTaken {
            cap: pay(),
            to: new_id("web", MAIN)
        }]
    );
    played.check()
}

#[test]
fn relaunch_victim_grant_stored_off() -> TestResult {
    let world = world(&[with_pay(false)], &[("pay", 1)]);
    let mut wt = running(&world, "web", WT, 100)?;
    grant(&world, &mut wt, "pay")?;
    hold(&world, &mut wt, "sess-test", HolderKind::Agent)?;
    let played = answer(&world);
    let mut r = req(MAIN, &["web"], Mode::Here);
    r.take = take(&["pay"]);

    up(&world.deps(), &r)?;

    // Only the new primary instance holds the slot in the store.
    let holders: Vec<InstanceId> = world
        .store()
        .instances()?
        .into_iter()
        .filter(|i| i.capabilities.get(&pay()).is_some_and(|g| g.on))
        .map(|i| i.id)
        .collect();
    assert_eq!(holders, vec![new_id("web", MAIN)]);
    assert_eq!(world.stored(&wt.id)?.state, InstanceState::Ready);
    played.check()
}

#[test]
fn take_refused_lists_holders_exit_12() -> TestResult {
    let world = world(&[with_pay(false)], &[("pay", 1)]);
    let mut wt = running(&world, "web", WT, 100)?;
    grant(&world, &mut wt, "pay")?;
    hold(&world, &mut wt, "other", HolderKind::Agent)?;
    let before = world.store().instances()?;
    let mut r = req(MAIN, &["web"], Mode::Here);
    r.take = take(&["pay"]);

    let err = expect_err(up(&world.deps(), &r))?;

    assert_eq!(
        err,
        AppError::TakeRefused {
            service: ServiceName("web".into()),
            cap: pay(),
            refusal: TakeRefusal::LimitReached {
                holders: vec![wt.id.clone()]
            },
        }
    );
    assert_eq!(err.exit_code(), 12);
    assert_eq!(
        err.hint_commands(),
        vec![format!("timeshare up web --take pay --from {}", wt.id.0)]
    );
    assert_eq!(world.store().instances()?, before);
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    assert_eq!(world.store().take_request(&wt.id)?, None);
    Ok(())
}

#[test]
fn max_instances_evicts_lingering_then_starts() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let world = world(&[web], &[]);
    let mut main = running(&world, "web", MAIN, 100)?;
    main.linger_since = Some(Timestamp(1));
    world.store().put_instance(&main)?;
    let played = answer(&world);

    let report = up(&world.deps(), &req(WT, &["web"], Mode::Here))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(
        world.store().take_request(&main.id)?,
        Some(SupervisorRequest::Stop {
            generation: main.generation.clone(),
            reason: StopReason::Evicted,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    assert_eq!(world.spawner().supervisors(), vec![new_id("web", WT)]);
    played.check()
}

#[test]
fn dependent_layer_waits_for_dependency_ready() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[]);
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&log);
    let deps = world.deps();
    let played = supervise(&world, move |inst| {
        // The supervisor of a later layer starts only after the earlier layer is ready.
        let started: Vec<String> = deps
            .store
            .instances()?
            .iter()
            .map(|i| format!("{}:{:?}", i.key.service.0, i.readiness))
            .collect();
        seen.lock()?
            .push(format!("{} sees {started:?}", inst.key.service.0));
        Ok(InstanceEvent::Readiness(ReadinessOutcome::Answered))
    });

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Started),
            (name("web"), UpAction::Started)
        ]
    );
    assert_eq!(
        *log.lock()?,
        vec![
            r#"api sees ["api:None"]"#.to_owned(),
            r#"web sees ["api:Some(Answered)", "web:None"]"#.to_owned(),
        ]
    );
    assert_eq!(
        report.services[1].readiness,
        Some(ReadinessOutcome::Answered)
    );
    played.check()
}

#[test]
fn readiness_timeout_returns_exit_14_with_tail() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let id = new_id("web", MAIN);
    for n in 1..=25 {
        world.logs().append(&id, &format!("line {n}"));
    }
    let before = world.deps().clock.now();

    let err = expect_err(up(&world.deps(), &req(MAIN, &["web"], Mode::Auto)))?;

    let tail: Vec<String> = (6..=25).map(|n| format!("line {n}")).collect();
    assert_eq!(
        err,
        AppError::Readiness {
            service: name("web"),
            outcome: ReadinessOutcome::TimedOut,
            log_tail: tail,
            released: Vec::new(),
        }
    );
    assert_eq!(err.exit_code(), 14);
    // The fake runtime waits 5 s; up allows 5 s more.
    assert!(world.deps().clock.now().since(before) >= Duration::from_secs(10));
    assert_eq!(world.stored(&id)?.state, InstanceState::Starting);
    assert!(!world.lock().project_held(&project()));
    Ok(())
}

#[test]
fn readiness_exited_returns_exit_14() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = supervise(&world, |_| Ok(InstanceEvent::ChildExited { code: Some(3) }));

    let err = expect_err(up(&world.deps(), &req(MAIN, &["web"], Mode::Auto)))?;

    let AppError::Readiness { outcome, .. } = &err else {
        return Err(format!("{err:?}").into());
    };
    assert_eq!(*outcome, ReadinessOutcome::Exited { code: Some(3) });
    assert_eq!(err.exit_code(), 14);
    played.check()
}

#[test]
fn listening_is_success_with_warning() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = supervise(&world, |_| {
        Ok(InstanceEvent::Readiness(ReadinessOutcome::Listening))
    });

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(
        report.services[0].readiness,
        Some(ReadinessOutcome::Listening)
    );
    assert_eq!(
        report.services[0].warnings,
        vec!["listening but not answering yet".to_owned()]
    );
    played.check()
}

#[test]
fn crashed_own_slot_gets_restart_request() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.state = InstanceState::Crashed;
    inst.readiness = Some(ReadinessOutcome::Exited { code: Some(1) });
    world.store().put_instance(&inst)?;
    let supervisor = restart_on_request(&world, &inst);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(
        supervisor.join()?.request,
        SupervisorRequest::Restart {
            generation: inst.generation.clone(),
            caps_off: BTreeSet::new(),
            by: Some(caller_key()),
            note: None,
        }
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    assert_eq!(
        actions(&report),
        vec![(name("web"), UpAction::RestartedCrashed)]
    );
    assert_eq!(
        report.services[0].readiness,
        Some(ReadinessOutcome::Answered)
    );
    let after = world.stored(&inst.id)?;
    assert_eq!(after.holders.len(), 1);
    assert_eq!(after.holders[0].session, caller_key());
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn up_twice_is_idempotent() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    let deps = world.deps();

    let first = up(&deps, &req(MAIN, &["web"], Mode::Auto))?;
    let second = up(&deps, &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(actions(&first), vec![(name("web"), UpAction::Started)]);
    assert_eq!(actions(&second), vec![(name("web"), UpAction::Joined)]);
    let inst = world.stored(&new_id("web", MAIN))?;
    assert_eq!(inst.holders.len(), 1);
    assert_eq!(
        inst.holders[0].session,
        SessionKey::Id(SessionId("sess-test".into()))
    );
    assert_eq!(world.spawner().supervisors().len(), 1);
    assert_eq!(second.services[0].holders.len(), 1);
    played.check()
}

#[test]
fn take_for_joined_instance_relaunches_it_with_cap() -> TestResult {
    let world = world(&[with_pay(false)], &[("pay", 1)]);
    let inst = running(&world, "web", MAIN, 100)?;
    let supervisor = restart_on_request(&world, &inst);
    let mut r = req(MAIN, &["web"], Mode::Auto);
    r.take = take(&["pay"]);

    let report = up(&world.deps(), &r)?;

    assert_eq!(
        supervisor.join()?.request,
        SupervisorRequest::Restart {
            generation: inst.generation.clone(),
            caps_off: BTreeSet::new(),
            by: Some(caller_key()),
            note: None,
        }
    );
    assert_eq!(actions(&report), vec![(name("web"), UpAction::Joined)]);
    assert_eq!(
        report.services[0].capabilities,
        BTreeMap::from([(pay(), true)])
    );
    assert_eq!(
        report.services[0].readiness,
        Some(ReadinessOutcome::Answered)
    );
    assert_eq!(
        world.event_kinds(&inst.id),
        vec![
            EventKind::HolderJoined,
            EventKind::CapabilityGranted { cap: pay() }
        ]
    );
    Ok(())
}

#[test]
fn take_of_later_layer_waits_for_that_layer() -> TestResult {
    let mut web = with_pay(false);
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[("pay", 1)]);
    let mut victim = running(&world, "web", WT, 100)?;
    grant(&world, &mut victim, "pay")?;
    let taken_at_api: Arc<Mutex<Vec<usize>>> = Arc::default();
    let seen = Arc::clone(&taken_at_api);
    let deps = world.deps();
    let played = supervise(&world, move |inst| {
        if inst.key.service == name("api") {
            let mut taken = 0;
            deps.events.visit_after(0, &mut |e| {
                taken += usize::from(matches!(e.kind, EventKind::CapabilityTaken { .. }));
            })?;
            seen.lock()?.push(taken);
        }
        Ok(InstanceEvent::Readiness(ReadinessOutcome::Answered))
    });
    let mut r = req(MAIN, &["web"], Mode::Here);
    r.take = take(&["pay"]);

    let report = up(&world.deps(), &r)?;

    assert_eq!(*taken_at_api.lock()?, vec![0]);
    assert_eq!(
        world.event_kinds(&victim.id),
        vec![EventKind::CapabilityTaken {
            cap: pay(),
            to: new_id("web", MAIN)
        }]
    );
    assert_eq!(
        report.services[1].capabilities,
        BTreeMap::from([(pay(), true)])
    );
    played.check()
}

#[test]
fn second_start_fails_but_victim_request_still_written() -> TestResult {
    let mut a = svc("a");
    a.max_instances = Some(1);
    let world = world(&[a, svc("b")], &[]);
    let mut victim = running(&world, "a", WT, 100)?; // port 20000
    victim.linger_since = Some(Timestamp(1));
    world.store().put_instance(&victim)?;
    let played = answer(&world);
    let mut deps = world.deps();
    // One free port: `a` gets 20001, `b` gets none.
    deps.settings.port_range = 20000..=20001;

    let err = expect_err(up(&deps, &req(MAIN, &["a", "b"], Mode::Here)))?;

    assert_eq!(
        err,
        AppError::Internal("no free port in 20000-20001".into())
    );
    assert_eq!(
        world.store().take_request(&victim.id)?,
        Some(SupervisorRequest::Stop {
            generation: victim.generation.clone(),
            reason: StopReason::Evicted,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    assert_eq!(world.stored(&new_id("a", MAIN))?.port, 20001);
    played.check()
}

#[test]
fn evicted_victim_is_stopping_and_not_joinable() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let world = world(&[web], &[]);
    let mut victim = running(&world, "web", MAIN, 100)?;
    victim.linger_since = Some(Timestamp(1));
    world.store().put_instance(&victim)?;
    let played = answer(&world);
    let deps = world.deps();

    up(&deps, &req(WT, &["web"], Mode::Here))?;

    assert_eq!(
        world.stored(&victim.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Evicted
        }
    );
    let wt_only = req(WT, &["web"], Mode::Shared);
    let report = up(&deps, &wt_only)?;
    assert_eq!(report.services[0].instance, new_id("web", WT));
    assert_eq!(report.services[0].action, UpAction::Joined);
    played.check()
}

#[test]
fn instance_deleted_during_wait_is_exited() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let clock = world.clock().clone();
    let played = CallbackLog::default();
    let log = played.clone();
    world
        .spawner()
        .on_spawn_supervisor(Box::new(move |id: &InstanceId| {
            clock.hold_sleeps();
            let (deps, clock, id) = (deps.clone(), clock.clone(), id.clone());
            let log = log.clone();
            std::thread::spawn(move || {
                log.record(|| {
                    let _lock = deps.lock.project(&project())?;
                    deps.store.delete_instance(&id)?;
                    Ok(())
                });
                clock.release_sleeps();
            });
        }));
    world.logs().append(&new_id("web", MAIN), "boom");

    let err = expect_err(up(&world.deps(), &req(MAIN, &["web"], Mode::Auto)))?;

    assert_eq!(
        err,
        AppError::Readiness {
            service: name("web"),
            outcome: ReadinessOutcome::Exited { code: None },
            log_tail: Vec::new(),
            released: Vec::new(),
        }
    );
    played.check()
}

/// `web` sets no linger and `api` sets 300 s; the settings are the defaults.
fn linger_world() -> World {
    let mut api = svc("api");
    api.linger = Some(Duration::from_secs(300));
    world(&[svc("web"), api], &[])
}

#[test]
fn an_instance_that_an_agent_started_lingers_two_minutes() -> TestResult {
    let world = linger_world();
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web", "api"], Mode::Here))?;

    let web = world.stored(&new_id("web", MAIN))?;
    assert_eq!(web.linger, Duration::from_mins(2));
    let api = world.stored(&new_id("api", MAIN))?;
    assert_eq!(api.linger, Duration::from_secs(300), "the service wins");
    played.check()
}

#[test]
fn an_instance_that_a_human_started_lingers_ten() -> TestResult {
    let world = linger_world();
    as_human(&world);
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web", "api"], Mode::Here))?;

    let web = world.stored(&new_id("web", MAIN))?;
    assert_eq!(web.linger, Duration::from_mins(10));
    let api = world.stored(&new_id("api", MAIN))?;
    assert_eq!(api.linger, Duration::from_secs(300), "the service wins");
    played.check()
}

#[test]
fn the_linger_comes_from_the_settings() -> TestResult {
    let mut world = linger_world();
    world.settings_mut().default_linger = Duration::from_secs(90);
    world.settings_mut().agent_linger = Duration::from_secs(45);
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;
    as_human(&world);
    up(&world.deps(), &req(WT, &["web"], Mode::Here))?;

    assert_eq!(
        world.stored(&new_id("web", MAIN))?.linger,
        Duration::from_secs(45)
    );
    assert_eq!(
        world.stored(&new_id("web", WT))?.linger,
        Duration::from_secs(90)
    );
    played.check()
}

#[test]
fn a_dependency_has_the_linger_of_the_caller_that_started_it() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[]);
    as_human(&world);
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    for service in ["web", "api"] {
        let started = world.stored(&new_id(service, MAIN))?;
        assert_eq!(started.linger, Duration::from_mins(10), "{service}");
    }
    played.check()
}

#[test]
fn a_later_join_by_another_kind_of_caller_keeps_the_linger() -> TestResult {
    let world = linger_world();
    as_human(&world);
    let played = answer(&world);
    up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;
    world
        .sessions()
        .set_caller(Ok(FakeSessions::default_caller()));

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Joined)]);
    let web = world.stored(&new_id("web", MAIN))?;
    assert_eq!(web.linger, Duration::from_mins(10));
    assert_eq!(web.holders.len(), 2);
    played.check()
}

#[test]
fn global_limit_evicts_lingering_first() -> TestResult {
    let mut world = world(&[svc("web")], &[]);
    world.settings_mut().max_instances = Some(2);
    let idle = running_elsewhere(&world, "x", 100)?;
    let mut lingering = running_elsewhere(&world, "y", 200)?;
    lingering.linger_since = Some(Timestamp(1));
    world.store().put_instance(&lingering)?;
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(
        world.store().take_request(&lingering.id)?,
        Some(SupervisorRequest::Stop {
            generation: lingering.generation.clone(),
            reason: StopReason::Evicted,
        })
    );
    assert_eq!(world.store().take_request(&idle.id)?, None);
    played.check()
}

#[test]
fn global_limit_refuses_when_all_held() -> TestResult {
    let mut world = world(&[svc("web")], &[]);
    world.settings_mut().max_instances = Some(2);
    let mut a = running_elsewhere(&world, "x", 100)?;
    hold(&world, &mut a, "s1", HolderKind::Agent)?;
    let mut b = running_elsewhere(&world, "y", 200)?;
    hold(&world, &mut b, "s2", HolderKind::Agent)?;

    let err = expect_err(up(&world.deps(), &req(MAIN, &["web"], Mode::Here)))?;

    let AppError::Capacity { service, refusal } = &err else {
        return Err(format!("{err:?}").into());
    };
    assert_eq!(service, &name("web"));
    assert_eq!(refusal.scope, CapacityScope::Global);
    assert_eq!(refusal.instances.len(), 2);
    assert_eq!(err.exit_code(), 11);
    assert!(err.to_string().contains("across all projects"), "{err}");
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    assert_eq!(world.store().take_request(&a.id)?, None);
    Ok(())
}

#[test]
fn global_eviction_in_other_project_only_sends_request() -> TestResult {
    let mut world = world(&[svc("web")], &[]);
    world.settings_mut().max_instances = Some(1);
    let mut victim = running_elsewhere(&world, "x", 100)?;
    victim.linger_since = Some(Timestamp(1));
    world.store().put_instance(&victim)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    assert_eq!(world.stored(&victim.id)?, victim);
    assert_eq!(
        world.store().take_request(&victim.id)?,
        Some(SupervisorRequest::Stop {
            generation: victim.generation.clone(),
            reason: StopReason::Evicted,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    played.check()
}

#[test]
fn global_eviction_in_own_project_marks_stopping() -> TestResult {
    let mut world = world(&[svc("web"), svc("api")], &[]);
    world.settings_mut().max_instances = Some(1);
    let mut victim = running(&world, "api", WT, 100)?;
    victim.linger_since = Some(Timestamp(1));
    world.store().put_instance(&victim)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    assert_eq!(
        world.stored(&victim.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Evicted
        }
    );
    played.check()
}

#[test]
fn per_service_evictions_count_toward_global() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let mut world = world(&[web], &[]);
    world.settings_mut().max_instances = Some(2);
    let mut own = running(&world, "web", WT, 100)?;
    own.linger_since = Some(Timestamp(5));
    world.store().put_instance(&own)?;
    // Lingers longer, so a global count that still saw `own` would pick it.
    let mut other = running_elsewhere(&world, "x", 200)?;
    other.linger_since = Some(Timestamp(1));
    world.store().put_instance(&other)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    assert!(world.store().take_request(&own.id)?.is_some());
    assert_eq!(world.store().take_request(&other.id)?, None);
    played.check()
}

#[test]
fn global_limit_never_evicts_the_instance_being_joined() -> TestResult {
    let mut world = world(&[svc("web"), svc("api")], &[]);
    world.settings_mut().max_instances = Some(2);
    let mut web = running(&world, "web", MAIN, 100)?;
    web.linger_since = Some(Timestamp(1));
    world.store().put_instance(&web)?;
    let idle = running_elsewhere(&world, "x", 200)?;
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web", "api"], Mode::Here))?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Started),
            (name("web"), UpAction::Joined)
        ]
    );
    assert_eq!(world.store().take_request(&web.id)?, None);
    assert!(world.store().take_request(&idle.id)?.is_some());
    played.check()
}

#[test]
fn global_victim_elsewhere_gone_before_commit_is_skipped() -> TestResult {
    let mut world = world(&[svc("web")], &[]);
    world.settings_mut().max_instances = Some(1);
    let mut victim = running_elsewhere(&world, "x", 100)?;
    // A released claim: its session read happens only while the global view is built,
    // after the victim was read and before the commit.
    let gone = SessionKey::Id(SessionId("gone".into()));
    victim.holders.push(Claim {
        session: gone.clone(),
        since: Timestamp(1),
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&victim)?;
    let deps = world.deps();
    let (store, id) = (Arc::clone(&deps.store), victim.id.clone());
    let deleted = CallbackLog::default();
    let log = deleted.clone();
    world.store().on_next_session_read(
        gone,
        Box::new(move || log.record(|| Ok(store.delete_instance(&id)?))),
    );
    let played = answer(&world);

    let report = up(&deps, &req(MAIN, &["web"], Mode::Here))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(world.store().instance(&victim.id)?, None);
    assert_eq!(world.store().take_request(&victim.id)?, None);
    deleted.check()?;
    played.check()
}

#[test]
fn no_global_limit_by_default() -> TestResult {
    let world = world(&[svc("web")], &[]);
    assert_eq!(world.deps().settings.max_instances, None);
    let others = (0..3)
        .map(|n| running_elsewhere(&world, &format!("x{n}"), 100 + 10 * n))
        .collect::<TestResult<Vec<Instance>>>()?;
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Here))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    for inst in others {
        assert_eq!(world.store().take_request(&inst.id)?, None);
    }
    played.check()
}

/// What a [`Recorder`] was told.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seen {
    Planned(Vec<(ServiceName, Vec<ServiceName>)>),
    Committed(ServiceName),
    Ready(ServiceName, ReadinessOutcome),
}

/// An observer that records every call. It cancels once `cancel_on` was seen, or from
/// poll number `cancel_from_poll` on.
struct Recorder<'a> {
    seen: Mutex<Vec<Seen>>,
    /// How often `cancelled` was called when each entry of `seen` was recorded.
    polls_at: Mutex<Vec<usize>>,
    steps: Mutex<Vec<CommittedStep>>,
    cancel_on: Option<Seen>,
    cancel_from_poll: Option<usize>,
    cancel: AtomicBool,
    polls: Arc<AtomicUsize>,
    /// Whether the calling thread held the project lock at each `cancelled` call.
    lock_at_poll: Mutex<Vec<bool>>,
    lock: &'a FakeLock,
    /// With deps: at the second `cancelled` call under the lock, a thread takes the lock
    /// and reports whether `web` is stored by then.
    racer: Option<Deps>,
    race: Mutex<Option<std::thread::JoinHandle<TestResult<bool>>>>,
}

impl<'a> Recorder<'a> {
    fn new(world: &'a World) -> Self {
        Self {
            seen: Mutex::default(),
            polls_at: Mutex::default(),
            steps: Mutex::default(),
            cancel_on: None,
            cancel_from_poll: None,
            cancel: AtomicBool::new(false),
            polls: Arc::default(),
            lock_at_poll: Mutex::default(),
            lock: world.lock(),
            racer: None,
            race: Mutex::default(),
        }
    }

    fn racing(mut self, deps: Deps) -> Self {
        self.racer = Some(deps);
        self
    }

    /// What the racing thread saw: whether `web` was stored when it got the lock.
    fn race_result(&self) -> TestResult<bool> {
        let handle = self
            .race
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or("the race did not start")?;
        handle.join().map_err(|_| "the racing thread panicked")?
    }

    fn cancelling_on(mut self, seen: Seen) -> Self {
        self.cancel_on = Some(seen);
        self
    }

    fn cancelling_from_poll(mut self, poll: usize) -> Self {
        self.cancel_from_poll = Some(poll);
        self
    }

    fn cancelled_at_once(self) -> Self {
        self.cancelling_from_poll(1)
    }

    fn note(&self, seen: Seen) {
        if self.cancel_on.as_ref() == Some(&seen) {
            self.cancel.store(true, Ordering::SeqCst);
        }
        self.polls_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(self.polls.load(Ordering::SeqCst));
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(seen);
    }

    /// How often `cancelled` was called when `wanted` was recorded.
    fn polls_when(&self, wanted: &Seen) -> Option<usize> {
        let at = self.seen().iter().position(|s| s == wanted)?;
        self.polls_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(at)
            .copied()
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn steps(&self) -> Vec<CommittedStep> {
        self.steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn lock_at_poll(&self) -> Vec<bool> {
        self.lock_at_poll
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Recorder<'_> {
    /// Counts the checks under the lock; the second one starts the racing thread.
    fn start_race(&self) {
        let under_lock = self
            .lock_at_poll
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|held| **held)
            .count();
        let Some(deps) = self.racer.clone().filter(|_| under_lock == 2) else {
            return;
        };
        let handle = std::thread::spawn(move || -> TestResult<bool> {
            let _lock = deps.lock.project(&project())?;
            Ok(deps.store.instance(&new_id("web", MAIN))?.is_some())
        });
        *self.race.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
        // Let the thread queue for the lock before `up` goes on.
        let give_up = std::time::Instant::now() + Duration::from_secs(5);
        while self.lock.project_waiters(&project()) == 0 && std::time::Instant::now() < give_up {
            std::thread::yield_now();
        }
    }
}

impl UpObserver for Recorder<'_> {
    fn planned(&self, services: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        self.note(Seen::Planned(services.to_vec()));
        Ok(())
    }
    fn committed(&self, step: &CommittedStep) -> Result<(), AppError> {
        self.steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(step.clone());
        self.note(Seen::Committed(step.service.clone()));
        Ok(())
    }
    fn ready(&self, service: &ServiceName, outcome: ReadinessOutcome) -> Result<(), AppError> {
        self.note(Seen::Ready(service.clone(), outcome));
        Ok(())
    }
    fn waiting(&self, _: &ServiceName, _: &[ServiceName]) -> Result<(), AppError> {
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        let poll = self.polls.fetch_add(1, Ordering::SeqCst) + 1;
        let mine = self.lock.project_held_by_me(&project());
        self.lock_at_poll
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(mine);
        if mine {
            self.start_race();
        }
        Ok(self.cancel.load(Ordering::SeqCst) || self.cancel_from_poll.is_some_and(|p| poll >= p))
    }
}

fn watched<'a>(observer: &'a Recorder<'_>, wait_on_join: bool) -> UpOptions<'a> {
    UpOptions {
        observer,
        wait_on_join,
    }
}

fn api_and_web() -> (ServiceConfig, ServiceConfig) {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    (svc("api"), web)
}

/// The agent's `api`, still starting, held by another session.
#[track_caller]
fn starting_api(world: &World) -> TestResult<Instance> {
    let mut api = running(world, "api", MAIN, 100)?;
    api.state = InstanceState::Starting;
    api.last_ready_at = None;
    hold(world, &mut api, "agent", HolderKind::Agent)?;
    Ok(api)
}

/// Waits until the observer was polled `count` times.
fn wait_for_polls(polls: &AtomicUsize, count: usize) -> TestResult {
    let give_up = std::time::Instant::now() + Duration::from_secs(5);
    while polls.load(Ordering::SeqCst) < count {
        if std::time::Instant::now() > give_up {
            return Err("the observer was not polled".into());
        }
        std::thread::yield_now();
    }
    Ok(())
}

/// Plays the supervisor of `id` on a thread once the observer was polled `polls` times:
/// takes the project lock and applies `events`. Sleeps are held until it is done.
#[must_use]
fn after_polls(
    world: &World,
    polls: &Arc<AtomicUsize>,
    count: usize,
    id: &InstanceId,
    events: Vec<InstanceEvent>,
) -> CallbackLog {
    world.clock().hold_sleeps();
    let (deps, clock, polls, id) = (
        world.deps(),
        world.clock().clone(),
        Arc::clone(polls),
        id.clone(),
    );
    let played = CallbackLog::default();
    let log = played.clone();
    std::thread::spawn(move || {
        log.record(|| {
            wait_for_polls(&polls, count)?;
            let _lock = deps.lock.project(&project())?;
            let mut inst = deps.store.instance(&id)?.ok_or("the instance is gone")?;
            for event in events {
                inst.apply(event, deps.clock.now())?;
            }
            deps.store.put_instance(&inst)?;
            Ok(())
        });
        clock.release_sleeps();
    });
    played
}

#[test]
fn observer_sees_plan_commit_and_ready_in_order() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let played = answer(&world);
    let observer = Recorder::new(&world);

    let report = up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    )?;

    let answered = ReadinessOutcome::Answered;
    assert_eq!(
        observer.seen(),
        vec![
            Seen::Planned(vec![
                (name("api"), vec![]),
                (name("web"), vec![name("api")])
            ]),
            Seen::Committed(name("api")),
            Seen::Ready(name("api"), answered),
            Seen::Committed(name("web")),
            Seen::Ready(name("web"), answered),
        ]
    );
    let steps = observer.steps();
    assert_eq!(steps[0].instance, new_id("api", MAIN));
    assert_eq!(steps[0].url, "http://localhost:20000");
    assert_eq!(steps[0].branch.as_deref(), Some("main"));
    assert_eq!(steps[0].action, UpAction::Started);
    assert_eq!(steps[0].started_by, None, "only a join names its starter");
    assert_eq!(report.services.len(), 2);
    played.check()
}

#[test]
fn a_ready_service_with_nothing_to_wait_for_is_ready_at_once() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut web = running(&world, "web", MAIN, 100)?;
    web.readiness = Some(ReadinessOutcome::Answered);
    world.store().put_instance(&web)?;
    let observer = Recorder::new(&world);

    up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    )?;

    assert_eq!(
        observer.seen()[1..],
        [
            Seen::Committed(name("web")),
            Seen::Ready(name("web"), ReadinessOutcome::Answered)
        ]
    );
    Ok(())
}

#[test]
fn joined_step_names_the_starter() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.starter_label = Some("s-a".into());
    hold(&world, &mut inst, "s-a", HolderKind::Agent)?;
    let observer = Recorder::new(&world);

    up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    )?;

    let steps = observer.steps();
    assert_eq!(steps[0].action, UpAction::Joined);
    assert_eq!(steps[0].started_by.as_deref(), Some("s-a"));
    Ok(())
}

#[test]
fn mismatched_join_names_the_starter() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.starter_label = Some("s-a".into());
    hold(&world, &mut inst, "s-a", HolderKind::Agent)?;
    let observer = Recorder::new(&world);

    up_with(
        &world.deps(),
        &req(WT, &["web"], Mode::Shared),
        &watched(&observer, false),
    )?;

    let steps = observer.steps();
    assert!(matches!(
        steps[0].action,
        UpAction::JoinedDespiteMismatch { .. }
    ));
    assert_eq!(steps[0].started_by.as_deref(), Some("s-a"));
    Ok(())
}

#[test]
fn cancel_before_the_second_layer_claims_nothing_more() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let played = answer(&world);
    let ready = Seen::Ready(name("api"), ReadinessOutcome::Answered);
    let observer = Recorder::new(&world).cancelling_on(ready);

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    ))?;

    assert_eq!(err, AppError::Cancelled);
    assert_eq!(err.exit_code(), 1);
    assert_eq!(world.store().instance(&new_id("web", MAIN))?, None);
    let api = world.stored(&new_id("api", MAIN))?;
    let holders: Vec<SessionKey> = api.holders.iter().map(|c| c.session.clone()).collect();
    assert_eq!(holders, vec![caller_key()]);
    assert_eq!(world.spawner().supervisors(), vec![api.id]);
    assert!(!observer.seen().contains(&Seen::Committed(name("web"))));
    played.check()
}

#[test]
fn the_cancel_check_runs_under_the_project_lock() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let played = answer(&world);
    let ready = Seen::Ready(name("api"), ReadinessOutcome::Answered);
    let observer = Recorder::new(&world).cancelling_on(ready);

    expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    ))?;

    let held = observer.lock_at_poll();
    assert_eq!(held.first(), Some(&true), "before the first layer");
    assert_eq!(held.last(), Some(&true), "before the second layer");
    assert_eq!(
        held.iter().filter(|h| **h).count(),
        2,
        "one check per layer; the readiness wait holds no lock: {held:?}"
    );
    played.check()
}

#[test]
fn nothing_gets_between_the_cancel_check_and_the_commit() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let played = answer(&world);
    world.lock().hand_off_to_waiters();
    let observer = Recorder::new(&world).racing(world.deps());

    up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    )?;

    assert!(
        observer.race_result()?,
        "a thread that takes the lock after the check sees web committed"
    );
    played.check()
}

#[test]
fn cancel_before_the_first_layer_writes_nothing() -> TestResult {
    let world = world(&[svc("api"), svc("web")], &[]);
    let mut web = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut web, "other", HolderKind::Agent)?;
    let observer = Recorder::new(&world).cancelled_at_once();
    world.store().require_project_lock(world.lock());

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["api", "web"], Mode::Auto),
        &watched(&observer, false),
    ))?;

    assert_eq!(err, AppError::Cancelled);
    assert_eq!(world.store().instance(&new_id("api", MAIN))?, None);
    assert_eq!(
        world.stored(&web.id)?.holders.len(),
        1,
        "the caller did not join"
    );
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    assert_eq!(
        observer.seen(),
        vec![Seen::Planned(vec![
            (name("api"), vec![]),
            (name("web"), vec![])
        ])],
        "planned is called once, before the cancel is acted on"
    );
    assert!(!world.lock().project_held(&project()));
    Ok(())
}

#[test]
fn cancel_during_the_wait_ends_it() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let begin = world.deps().clock.now();
    let observer = Recorder::new(&world).cancelling_from_poll(3);

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    ))?;

    assert_eq!(err, AppError::Cancelled);
    assert!(
        world.deps().clock.now() < begin.plus(Duration::from_secs(5)),
        "the wait ended long before its deadline"
    );
    assert!(world.store().instance(&new_id("web", MAIN))?.is_some());
    Ok(())
}

#[test]
fn wait_on_join_waits_for_a_starting_instance() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let api = starting_api(&world)?;
    let played = answer(&world);
    let observer = Recorder::new(&world);
    let ready = InstanceEvent::Readiness(ReadinessOutcome::Answered);
    let flipped = after_polls(&world, &observer.polls, 2, &api.id, vec![ready]);

    let report = up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, true),
    )?;

    let seen = observer.seen();
    let at = |wanted: &Seen| seen.iter().position(|s| s == wanted);
    let api_ready = at(&Seen::Ready(name("api"), ReadinessOutcome::Answered));
    let web_committed = at(&Seen::Committed(name("web")));
    assert!(
        api_ready.is_some() && api_ready < web_committed,
        "web is committed after api is ready: {seen:?}"
    );
    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Joined),
            (name("web"), UpAction::Started)
        ]
    );
    assert_eq!(world.stored(&api.id)?.state, InstanceState::Ready);
    played.check()?;
    flipped.check()
}

#[test]
fn wait_on_join_fails_when_the_joined_service_crashes() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let api = starting_api(&world)?;
    let observer = Recorder::new(&world);
    let crash = InstanceEvent::ChildExited { code: Some(2) };
    let crashed = after_polls(&world, &observer.polls, 2, &api.id, vec![crash]);

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, true),
    ))?;

    assert_eq!(
        err,
        AppError::Readiness {
            service: name("api"),
            outcome: ReadinessOutcome::Exited { code: Some(2) },
            log_tail: Vec::new(),
            released: vec![Released {
                service: name("api"),
                instance: api.id.clone(),
                stops_at: None,
                failed: true,
            }],
        }
    );
    assert_eq!(world.store().pending_request(&api.id), None);
    assert_eq!(world.store().instance(&new_id("web", MAIN))?, None);
    crashed.check()
}

/// A joined instance that goes down while the wait is on ends the launch at once.
#[track_caller]
fn joined_instance_goes_down_during_the_wait(events: Vec<InstanceEvent>) -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let api = relaunching_api(&world)?;
    let begin = world.deps().clock.now();
    let observer = Recorder::new(&world);
    let down = after_polls(&world, &observer.polls, 2, &api.id, events);

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, true),
    ))?;

    assert!(
        matches!(
            err,
            AppError::Readiness {
                ref service,
                outcome: ReadinessOutcome::Exited { .. },
                ..
            } if *service == name("api")
        ),
        "{err:?}"
    );
    assert!(
        world.deps().clock.now() < begin.plus(Duration::from_secs(5)),
        "the wait ended long before its deadline"
    );
    assert_eq!(world.store().instance(&new_id("web", MAIN))?, None);
    down.check()
}

#[test]
fn wait_on_join_ends_at_once_when_the_joined_service_is_stopping() -> TestResult {
    joined_instance_goes_down_during_the_wait(vec![InstanceEvent::StopRequested(
        StopReason::Requested,
    )])
}

#[test]
fn wait_on_join_ends_at_once_when_the_joined_service_is_stopped() -> TestResult {
    joined_instance_goes_down_during_the_wait(vec![
        InstanceEvent::StopRequested(StopReason::Requested),
        InstanceEvent::GroupEmpty,
    ])
}

#[test]
fn wait_on_join_ends_at_once_when_the_joined_service_crashes_from_ready() -> TestResult {
    joined_instance_goes_down_during_the_wait(vec![InstanceEvent::ChildExited { code: Some(9) }])
}

#[test]
fn plain_up_does_not_wait_for_a_joined_starting_instance() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let api = starting_api(&world)?;
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Joined),
            (name("web"), UpAction::Started)
        ]
    );
    assert_eq!(world.stored(&api.id)?.state, InstanceState::Starting);
    played.check()
}

/// Fails in `planned` or in `ready`.
struct Failing {
    in_planned: bool,
}

impl UpObserver for Failing {
    fn planned(&self, _: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        if self.in_planned {
            return Err(AppError::Internal("observer failed".into()));
        }
        Ok(())
    }
    fn committed(&self, _: &CommittedStep) -> Result<(), AppError> {
        Ok(())
    }
    fn ready(&self, _: &ServiceName, _: ReadinessOutcome) -> Result<(), AppError> {
        Err(AppError::Internal("observer failed".into()))
    }
    fn waiting(&self, _: &ServiceName, _: &[ServiceName]) -> Result<(), AppError> {
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}

#[test]
fn an_observer_error_before_the_first_commit_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let options = UpOptions {
        observer: &Failing { in_planned: true },
        wait_on_join: false,
    };

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &options,
    ))?;

    assert_eq!(err, AppError::Internal("observer failed".into()));
    assert_eq!(world.store().instance(&new_id("web", MAIN))?, None);
    Ok(())
}

#[test]
fn an_observer_error_ends_the_up_and_keeps_what_is_committed() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    let options = UpOptions {
        observer: &Failing { in_planned: false },
        wait_on_join: false,
    };

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &options,
    ))?;

    assert_eq!(err, AppError::Internal("observer failed".into()));
    assert!(world.store().instance(&new_id("web", MAIN))?.is_some());
    played.check()
}

/// Deletes `victim` when `trigger` is committed.
struct DeletesOnCommit {
    deps: Deps,
    trigger: ServiceName,
    victim: InstanceId,
}

impl UpObserver for DeletesOnCommit {
    fn planned(&self, _: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        Ok(())
    }
    fn committed(&self, step: &CommittedStep) -> Result<(), AppError> {
        if step.service == self.trigger {
            self.deps.store.delete_instance(&self.victim)?;
        }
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

#[test]
fn an_instance_deleted_between_commit_and_wait_is_exited() -> TestResult {
    let world = world(&[svc("api"), svc("web")], &[]);
    let mut api = running(&world, "api", MAIN, 100)?;
    api.readiness = Some(ReadinessOutcome::Answered);
    world.store().put_instance(&api)?;
    let observer = DeletesOnCommit {
        deps: world.deps(),
        trigger: name("api"),
        victim: new_id("web", MAIN),
    };
    let options = UpOptions {
        observer: &observer,
        wait_on_join: false,
    };

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["api", "web"], Mode::Auto),
        &options,
    ))?;

    assert_eq!(
        err,
        AppError::Readiness {
            service: name("web"),
            outcome: ReadinessOutcome::Exited { code: None },
            log_tail: Vec::new(),
            released: Vec::new(),
        }
    );
    Ok(())
}

/// A Ready instance whose readiness was forgotten for a queued relaunch.
#[track_caller]
fn relaunching_api(world: &World) -> TestResult<Instance> {
    let mut api = running(world, "api", MAIN, 100)?;
    api.readiness = None;
    hold(world, &mut api, "agent", HolderKind::Agent)?;
    Ok(api)
}

#[test]
fn wait_on_join_waits_for_a_queued_relaunch() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let api = relaunching_api(&world)?;
    let played = answer(&world);
    let observer = Recorder::new(&world);
    let relaunched = vec![
        InstanceEvent::RestartRequested,
        InstanceEvent::Readiness(ReadinessOutcome::Answered),
    ];
    let flipped = after_polls(&world, &observer.polls, 2, &api.id, relaunched);

    up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, true),
    )?;

    let seen = observer.seen();
    let at = |wanted: &Seen| seen.iter().position(|s| s == wanted);
    let api_ready = at(&Seen::Ready(name("api"), ReadinessOutcome::Answered));
    let web_committed = at(&Seen::Committed(name("web")));
    assert!(
        api_ready.is_some() && api_ready < web_committed,
        "web is committed after api is ready again: {seen:?}"
    );
    let wait_polls = observer.polls_when(&Seen::Ready(name("api"), ReadinessOutcome::Answered));
    assert!(
        wait_polls >= Some(2),
        "ready came from the wait, not at once: {wait_polls:?}"
    );
    assert_eq!(
        world.stored(&api.id)?.readiness,
        Some(ReadinessOutcome::Answered)
    );
    played.check()?;
    flipped.check()
}

#[test]
fn plain_up_does_not_wait_for_a_queued_relaunch_nor_call_it_ready() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let api = relaunching_api(&world)?;
    let played = answer(&world);
    let observer = Recorder::new(&world);

    up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, false),
    )?;

    let seen = observer.seen();
    assert!(
        seen.iter()
            .all(|s| !matches!(s, Seen::Ready(service, _) if *service == name("api"))),
        "no known outcome for api: {seen:?}"
    );
    assert!(seen.contains(&Seen::Committed(name("web"))));
    assert_eq!(world.stored(&api.id)?.readiness, None);
    played.check()
}

#[test]
fn a_joined_starting_instance_that_already_timed_out_ends_the_wait_at_once() -> TestResult {
    let (api, web) = api_and_web();
    let world = world(&[api, web], &[]);
    let mut api = starting_api(&world)?;
    api.readiness = Some(ReadinessOutcome::TimedOut);
    world.store().put_instance(&api)?;
    let begin = world.deps().clock.now();
    let observer = Recorder::new(&world);

    let err = expect_err(up_with(
        &world.deps(),
        &req(MAIN, &["web"], Mode::Auto),
        &watched(&observer, true),
    ))?;

    assert_eq!(
        err,
        AppError::Readiness {
            service: name("api"),
            outcome: ReadinessOutcome::TimedOut,
            log_tail: Vec::new(),
            released: vec![Released {
                service: name("api"),
                instance: api.id,
                stops_at: None,
                failed: false,
            }],
        }
    );
    assert_eq!(world.deps().clock.now(), begin, "no poll turn slept");
    Ok(())
}
