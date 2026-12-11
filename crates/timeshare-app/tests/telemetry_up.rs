#![cfg(feature = "testing")]
//! `up` records its resolutions, joins, takes and port reassignments as telemetry facts.

mod common;

use common::{
    MAIN, WT, as_human, grant, hold, human_key, project, req, running, running_elsewhere, svc,
    take, world,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::{CallerHint, CallerIdentity};
use timeshare_app::ports::store::StateStore;
use timeshare_app::ports::telemetry::Usage;
use timeshare_app::testing::{CallbackLog, FakeSessions, TestResult, World, expect_err};
use timeshare_app::usecases::restart::{RestartRequest, restart};
use timeshare_app::usecases::up::{UpRequest, up};
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::{
    CapabilityName, InstanceId, InstanceKey, ServiceName, SessionId, VariantName,
};
use timeshare_domain::instance::{InstanceEvent, ReadinessOutcome};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::telemetry::Tally;

fn new_id(service: &str, checkout: &str) -> InstanceId {
    InstanceKey::new(project(), ServiceName(service.into()), checkout.into(), 0).id()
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

/// Plays the supervisor of every spawned instance: it reports the instance ready.
#[must_use]
fn answer(world: &World) -> CallbackLog {
    let deps = world.deps();
    let clock = world.clock().clone();
    let played = CallbackLog::default();
    let log = played.clone();
    let event = Arc::new(|| InstanceEvent::Readiness(ReadinessOutcome::Answered));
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
                    inst.apply(event(), deps.clock.now())?;
                    deps.store.put_instance(&inst)?;
                    Ok(())
                });
                clock.release_sleeps();
            });
        }));
    played
}

fn agent(id: &str) -> CallerIdentity {
    CallerIdentity {
        session_id: SessionId(id.into()),
        label: id.into(),
        ..FakeSessions::default_caller()
    }
}

/// Session A starts `web` in MAIN; the supervisor reaches Ready and stores its cold
/// start; the child's group gets a resource sample. Returns the instance id.
#[track_caller]
fn start_ready_web(world: &World) -> TestResult<InstanceId> {
    let played = answer(world);
    world.sessions().set_caller(Ok(agent("a")));
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    played.check()?;
    let id = new_id("web", MAIN);
    let mut inst = world.stored(&id)?;
    inst.cold_ms = Some(1234);
    inst.cold_cpu_ms = Some(567);
    inst.child_pgid = Some(4242);
    world.store().put_instance(&inst)?;
    world.resources().set(
        4242,
        Usage {
            rss_bytes: 50_000_000,
            cpu_ms: 900,
        },
    );
    Ok(id)
}

/// Counters that no project owns (they are recorded globally).
fn global(world: &World) -> Tally {
    world.telemetry().global
}

#[test]
fn first_up_of_an_agent_session_counts_once() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();

    start_ready_web(&world)?;
    assert_eq!(global(&world).get("sessions.agent.up"), 1);
    assert!(
        world
            .store()
            .session(&agent("a").key())?
            .ok_or("no session")?
            .called_up
    );

    // A repeat `up` counts nothing more.
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    assert_eq!(global(&world).get("sessions.agent.up"), 1);
    assert_eq!(demo(&world).get("sessions.agent.up"), 0);

    // Another agent session counts for itself.
    world.sessions().set_caller(Ok(agent("b")));
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    assert_eq!(global(&world).get("sessions.agent.up"), 2);
    Ok(())
}

#[test]
fn up_by_a_human_does_not_count_a_session() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let played = answer(&world);
    as_human(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    played.check()?;
    assert_eq!(global(&world).get("sessions.agent.up"), 0);
    assert_eq!(demo(&world).get("up.by.human"), 1);
    let human = world.store().session(&human_key())?.ok_or("no session")?;
    assert!(!human.called_up);
    Ok(())
}

#[test]
fn an_up_that_fails_before_the_session_write_does_not_count() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    world.sessions().set_caller(Ok(agent("a")));

    let err = expect_err(up(&world.deps(), &req(MAIN, &["nope"], Mode::Auto)))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(global(&world).get("sessions.agent.up"), 0);
    assert_eq!(world.store().session(&agent("a").key())?, None);
    Ok(())
}

#[test]
fn cold_start_then_join_counts_both() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();

    let id = start_ready_web(&world)?;

    assert_eq!(demo(&world).get("up.started_cold"), 1);
    assert_eq!(demo(&world).get("up.by.agent"), 1);
    let started = world.stored(&id)?;
    assert_eq!(started.starter, Some(agent("a").key()));
    assert_eq!(started.starter_label.as_deref(), Some("a"));

    world.sessions().set_caller(Ok(agent("b")));
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    let t = demo(&world);
    assert_eq!(t.get("up.joined"), 1);
    assert_eq!(t.get("up.started_cold"), 1);
    assert_eq!(t.get("saved.joins"), 1);
    assert_eq!(t.get("saved.wall_ms"), 1234);
    assert_eq!(t.get("saved.cpu_ms"), 567);
    let inst = world.stored(&id)?;
    assert_eq!(
        inst.starter,
        Some(agent("a").key()),
        "a join keeps the starter"
    );
    let b = inst
        .holders
        .iter()
        .find(|c| c.session == agent("b").key())
        .ok_or("b holds web")?;
    assert_eq!(b.rss_at_join, Some(50_000_000));
    assert_eq!(world.resources().calls(), 1);

    // A repeat `up` by a holder adds no claim, so it counts no join.
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    let t = demo(&world);
    assert_eq!(t.get("up.already_holding"), 1);
    assert_eq!(t.get("up.joined"), 1);
    assert_eq!(t.get("up.by.agent"), 3);
    assert_eq!(t.get("saved.joins"), 1);
    assert_eq!(world.resources().calls(), 1);
    Ok(())
}

#[test]
fn join_to_lingering_and_despite_are_told_apart() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.linger_since = Some(world.deps().clock.now());
    world.store().put_instance(&inst)?;

    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    world.sessions().set_caller(Ok(agent("other")));
    up(&world.deps(), &req(WT, &["web"], Mode::Shared))?;

    let t = demo(&world);
    assert_eq!(t.get("up.joined_lingering"), 1);
    assert_eq!(t.get("up.joined_despite"), 1);
    assert_eq!(t.get("miss.group.other"), 1);
    assert_eq!(t.get("up.joined"), 0);
    assert_eq!(t.get("saved.joins"), 2);
    assert_eq!(t.get("saved.wall_ms"), 0, "no cold start was stored");
    Ok(())
}

#[test]
fn mismatch_records_unresolved_with_groups() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let print = |src: &str| Fingerprint {
        groups: BTreeMap::from([
            ("src".to_owned(), src.to_owned()),
            ("deps".to_owned(), "same".to_owned()),
        ]),
        full: format!("full-{src}"),
    };
    world.fingerprinter().set(MAIN, print("a"));
    world.fingerprinter().set(WT, print("b"));
    let mut inst = running(&world, "web", MAIN, 100)?;
    inst.fingerprint_at_start = print("a");
    world.store().put_instance(&inst)?;

    expect_err(up(&world.deps(), &req(WT, &["web"], Mode::Auto)))?;

    let t = demo(&world);
    assert_eq!(t.get("up.unresolved"), 1);
    assert_eq!(t.get("miss.group.src"), 1);
    assert_eq!(t.get("miss.group.deps"), 0);
    assert_eq!(t.get("up.by.agent"), 1);
    Ok(())
}

#[test]
fn forced_here_is_told_apart() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]).with_telemetry();
    running(&world, "web", MAIN, 100)?;
    let played = answer(&world);

    up(&world.deps(), &req(WT, &["web"], Mode::Here))?;
    up(&world.deps(), &req(WT, &["api"], Mode::Here))?;

    let t = demo(&world);
    assert_eq!(t.get("up.forced_here"), 1);
    assert_eq!(t.get("up.started_cold"), 1, "api had no other instance");
    played.check()
}

#[test]
fn capacity_refusal_records_scope() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let service = world(&[web], &[]).with_telemetry();
    let mut inst = running(&service, "web", MAIN, 100)?;
    hold(&service, &mut inst, "other", HolderKind::Agent)?;

    expect_err(up(&service.deps(), &req(WT, &["web"], Mode::Here)))?;

    let t = demo(&service);
    assert_eq!(t.get("up.refused_capacity.service"), 1);
    assert_eq!(
        t.get("up.forced_here"),
        0,
        "a refused start is not a resolution"
    );

    let mut global = world(&[svc("web")], &[]).with_telemetry();
    global.settings_mut().max_instances = Some(1);
    let mut a = running_elsewhere(&global, "x", 100)?;
    hold(&global, &mut a, "s1", HolderKind::Agent)?;

    expect_err(up(&global.deps(), &req(MAIN, &["web"], Mode::Here)))?;

    let t = demo(&global);
    assert_eq!(t.get("up.refused_capacity.global"), 1);
    assert_eq!(t.get("up.started_cold"), 0);
    Ok(())
}

#[test]
fn take_records_granted_and_refused() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![CapabilityName("pay".into())];
    let world = world(&[web], &[("pay", 1)]).with_telemetry();
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    hold(&world, &mut main, "human", HolderKind::Human)?;
    let played = answer(&world);
    let mut r = req(WT, &["web"], Mode::Here);
    r.take = take(&["pay"]);

    expect_err(up(&world.deps(), &r))?;
    assert_eq!(demo(&world).get("take.refused"), 1);

    let mut main = world.stored(&main.id)?;
    main.holders.clear();
    world.store().put_instance(&main)?;
    up(&world.deps(), &r)?;

    let t = demo(&world);
    assert_eq!(t.get("take.granted"), 1);
    assert_eq!(t.get("take.refused"), 1);

    // The caller's instance already has `pay`: a repeat take is not an overtake.
    up(&world.deps(), &r)?;

    let t = demo(&world);
    assert_eq!(t.get("take.granted"), 1);
    assert_eq!(t.get("take.refused"), 1);
    assert_eq!(t.get("up.already_holding"), 1);
    played.check()
}

#[test]
fn preferred_port_busy_records_reassigned() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(5173);
    let world = world(&[web, svc("api")], &[]).with_telemetry();
    world.ports().set_bound(5173, true);
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    up(&world.deps(), &req(MAIN, &["api"], Mode::Auto))?;

    assert_ne!(report.services[0].port, 5173);
    assert_eq!(
        demo(&world).get("port.reassigned"),
        1,
        "api has no preferred port"
    );
    played.check()
}

#[test]
fn telemetry_off_records_nothing_and_samples_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);

    let id = start_ready_web(&world)?;
    world.sessions().set_caller(Ok(agent("b")));
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(world.resources().calls(), 0);
    let inst = world.stored(&id)?;
    assert_eq!(
        inst.starter,
        Some(agent("a").key()),
        "the starter is always kept"
    );
    assert_eq!(inst.starter_label.as_deref(), Some("a"));
    assert!(inst.holders.iter().all(|c| c.rss_at_join.is_none()));
    let tallies = world.telemetry();
    assert!(tallies.projects.is_empty());
    assert_eq!(tallies.global, Tally::default());
    Ok(())
}

#[test]
fn restart_take_refusal_records_refused() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![CapabilityName("pay".into())];
    let world = world(&[web], &[("pay", 1)]).with_telemetry();
    let mut main = running(&world, "web", MAIN, 100)?;
    grant(&world, &mut main, "pay")?;
    hold(&world, &mut main, "other", HolderKind::Agent)?;
    let mut wt = running(&world, "web", WT, 200)?;
    hold(&world, &mut wt, "sess-test", HolderKind::Agent)?;

    let mut take = take(&["pay"]);
    take.from = Some(main.id.clone());
    let req = RestartRequest {
        cwd: WT.into(),
        hint: CallerHint::default(),
        service: ServiceName("web".into()),
        variant: None,
        take,
        instance: None,
    };
    expect_err(restart(&world.deps(), &req))?;

    assert_eq!(demo(&world).get("take.refused"), 1);
    assert_eq!(demo(&world).get("take.granted"), 0);
    Ok(())
}

#[test]
fn up_with_variant_counts_once_per_call() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![ServiceName("api".into())];
    let world = world(&[svc("api"), web], &[]).with_telemetry();
    let declared = common::with_variant(&world, "testdb", None, &[]);
    assert!(declared.is_ok(), "{declared:?}");
    let played = answer(&world);
    let request = |variant: Option<&str>| UpRequest {
        variant: variant.map(|v| VariantName(v.into())),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    // One call that starts two services in the variant counts 1.
    up(&world.deps(), &request(Some("testdb")))?;
    assert_eq!(global(&world).get("up.variant"), 1);
    assert_eq!(demo(&world).get("up.variant"), 1);

    // A call that only joins counts too; a call without a variant counts nothing.
    up(&world.deps(), &request(Some("testdb")))?;
    up(&world.deps(), &request(None))?;
    assert_eq!(global(&world).get("up.variant"), 2);
    played.check()
}

#[test]
fn an_up_with_an_unknown_variant_does_not_count() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let request = UpRequest {
        variant: Some(VariantName("nope".into())),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    let err = expect_err(up(&world.deps(), &request))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(global(&world).get("up.variant"), 0);
    Ok(())
}

#[test]
fn an_adhoc_variant_up_counts_once_and_records_no_name_key_or_value() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let played = answer(&world);
    let request = UpRequest {
        variant: Some(VariantName("adhoc-load".into())),
        env: BTreeMap::from([("LoadKey__Enabled".to_owned(), "loadvalue".to_owned())]),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    up(&world.deps(), &request)?;

    assert_eq!(global(&world).get("up.variant"), 1);
    let recorded = format!("{:?}", world.telemetry());
    for secret in ["adhoc-load", "LoadKey", "loadvalue"] {
        assert!(!recorded.contains(secret), "{secret}: {recorded}");
    }
    played.check()
}
