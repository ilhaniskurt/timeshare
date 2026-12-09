#![cfg(feature = "testing")]
//! `up` and `start_order`: a new instance that must wait for a building one stores a hold.

mod common;

use common::{MAIN, WT, answer, hold, name, project, req, running, running_variant, svc, world};
use std::time::Duration;
use timeshare_app::config::{ReadyOverride, ServiceConfig};
use timeshare_app::error::AppError;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{TestResult, World, expect_err};
use timeshare_app::usecases::up::{UpRequest, up};
use timeshare_domain::ids::{InstanceId, InstanceKey};
use timeshare_domain::instance::{Blocker, Hold, Instance, InstanceState};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;

fn ordered(service: &str, order: u16) -> ServiceConfig {
    ServiceConfig {
        start_order: Some(order),
        ..svc(service)
    }
}

/// api = 1 with a readiness timeout of `secs`.
fn api_ready_in(secs: u64) -> ServiceConfig {
    ServiceConfig {
        ready: Some(ReadyOverride {
            http: None,
            tcp: false,
            timeout_s: Some(secs),
            insecure_tls: None,
        }),
        ..ordered("api", 1)
    }
}

/// api = 1, worker = 2, web = 2 depending on api, docs with no order.
fn project_world() -> World {
    let web = ServiceConfig {
        depends_on: vec![name("api")],
        ..ordered("web", 2)
    };
    world(
        &[ordered("api", 1), ordered("worker", 2), web, svc("docs")],
        &[],
    )
}

fn id_in(service: &str, checkout: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), checkout.into(), 0).id()
}

fn id_of(service: &str) -> InstanceId {
    id_in(service, MAIN)
}

#[track_caller]
fn hold_of(world: &World, service: &str) -> TestResult<Option<Hold>> {
    Ok(world.stored(&id_of(service))?.hold)
}

/// `inst` as an instance that is still starting, stored.
#[track_caller]
fn starting(world: &World, inst: Instance) -> TestResult<Instance> {
    let inst = Instance {
        state: InstanceState::Starting,
        readiness: None,
        last_ready_at: None,
        ..inst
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

#[test]
fn the_later_number_of_one_up_is_held_for_the_earlier() -> TestResult {
    let world = project_world();
    let played = answer(&world);

    up(
        &world.deps(),
        &req(MAIN, &["api", "worker", "docs"], Mode::Auto),
    )?;

    let api = world.stored(&id_of("api"))?;
    let worker = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(worker.waits_for, vec![blocker_of(&api)]);
    assert_eq!(api.hold, None);
    assert_eq!(hold_of(&world, "docs")?, None);
    played.check()
}

#[test]
fn a_ready_instance_holds_nobody() -> TestResult {
    let world = project_world();
    running(&world, "api", MAIN, 100)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "worker")?, None);
    played.check()
}

#[test]
fn a_second_up_is_held_for_a_starting_instance_of_another_session() -> TestResult {
    let world = project_world();
    let mut api = starting(&world, running(&world, "api", MAIN, 100)?)?;
    hold(&world, &mut api, "session-a", HolderKind::Agent)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&api)]);
    played.check()
}

#[test]
fn the_earlier_number_is_held_for_a_later_one_that_builds() -> TestResult {
    let world = project_world();
    let worker = starting(&world, running(&world, "worker", MAIN, 100)?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["api"], Mode::Auto))?;

    let held = hold_of(&world, "api")?.ok_or("api has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&worker)]);
    played.check()
}

#[test]
fn equal_numbers_do_not_hold_each_other() -> TestResult {
    let world = project_world();
    starting(&world, running(&world, "worker", MAIN, 100)?)?;
    running(&world, "api", MAIN, 200)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "web")?, None);
    played.check()
}

#[test]
fn another_checkout_holds_nobody() -> TestResult {
    let world = project_world();
    starting(&world, running(&world, "api", WT, 100)?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "worker")?, None);
    played.check()
}

#[test]
fn a_variant_instance_of_the_checkout_holds() -> TestResult {
    let world = project_world();
    let api = starting(&world, running_variant(&world, "api", MAIN, 100, "test")?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&api)]);
    played.check()
}

#[test]
fn an_instance_of_a_service_that_left_the_config_holds_nobody() -> TestResult {
    let world = project_world();
    starting(&world, running(&world, "gone", MAIN, 100)?)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    assert_eq!(hold_of(&world, "worker")?, None);
    played.check()
}

#[test]
fn hold_until_is_the_blockers_timeout_plus_grace() -> TestResult {
    let world = world(&[api_ready_in(60), ordered("worker", 2)], &[]);
    starting(&world, running(&world, "api", MAIN, 100)?)?;
    let played = answer(&world);
    let now = world.deps().clock.now();

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.until, now.plus(Duration::from_secs(65)));
    played.check()
}

#[test]
fn a_blocker_that_is_held_itself_extends_the_wait_from_its_own_until() -> TestResult {
    let world = world(&[api_ready_in(60), ordered("worker", 2)], &[]);
    let own_until = world.deps().clock.now().plus(Duration::from_secs(100));
    let api = Instance {
        hold: Some(Hold {
            waits_for: Vec::new(),
            until: own_until,
        }),
        ..starting(&world, running(&world, "api", MAIN, 100)?)?
    };
    world.store().put_instance(&api)?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["worker"], Mode::Auto))?;

    let held = hold_of(&world, "worker")?.ok_or("worker has no hold")?;
    assert_eq!(held.until, own_until.plus(Duration::from_secs(65)));
    played.check()
}

#[test]
fn start_order_flag_replaces_the_config_for_one_up() -> TestResult {
    let world = project_world();
    let played = answer(&world);
    let request = UpRequest {
        start_order: [(name("worker"), 0)].into(),
        ..req(MAIN, &["api", "worker"], Mode::Auto)
    };

    up(&world.deps(), &request)?;

    let worker = world.stored(&id_of("worker"))?;
    let held = hold_of(&world, "api")?.ok_or("api has no hold")?;
    assert_eq!(held.waits_for, vec![blocker_of(&worker)]);
    assert_eq!(worker.hold, None);
    played.check()
}

#[test]
fn the_report_keeps_the_order_of_the_plan_whatever_the_commit_order() -> TestResult {
    let services = |report: timeshare_app::usecases::up::UpReport| -> Vec<_> {
        report.services.into_iter().map(|s| s.service).collect()
    };
    let plain = project_world();
    let played = answer(&plain);
    let before = services(up(
        &plain.deps(),
        &req(MAIN, &["api", "worker"], Mode::Auto),
    )?);
    played.check()?;
    let flagged = project_world();
    let played = answer(&flagged);
    let request = UpRequest {
        start_order: [(name("worker"), 0)].into(),
        ..req(MAIN, &["api", "worker"], Mode::Auto)
    };

    let after = services(up(&flagged.deps(), &request)?);

    assert_eq!(after, before);
    played.check()
}

#[test]
fn services_commit_by_number_and_those_with_no_number_commit_first() -> TestResult {
    let world = project_world();
    let played = answer(&world);
    up(
        &world.deps(),
        &req(MAIN, &["worker", "api", "docs"], Mode::Auto),
    )?;
    assert_eq!(
        world.spawner().supervisors(),
        vec![id_of("docs"), id_of("api"), id_of("worker")]
    );
    played.check()?;

    let flagged = project_world();
    let played = answer(&flagged);
    let request = UpRequest {
        start_order: [(name("worker"), 0)].into(),
        ..req(MAIN, &["api", "worker", "docs"], Mode::Auto)
    };
    up(&flagged.deps(), &request)?;
    assert_eq!(
        flagged.spawner().supervisors(),
        vec![id_of("docs"), id_of("worker"), id_of("api")]
    );
    played.check()
}

#[test]
fn start_order_flag_errors() -> TestResult {
    let world = project_world();
    let outside = UpRequest {
        start_order: [(name("worker"), 3)].into(),
        ..req(MAIN, &["api"], Mode::Auto)
    };
    let backwards = UpRequest {
        start_order: [(name("web"), 0)].into(),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    for request in [outside, backwards] {
        let err = expect_err(up(&world.deps(), &request))?;
        let AppError::Usage(text) = &err else {
            return Err(format!("not a usage error: {err:?}").into());
        };
        assert!(text.contains("--start-order"), "{text}");
    }
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn the_conflict_error_names_both_services() -> TestResult {
    let world = project_world();
    let request = UpRequest {
        start_order: [(name("web"), 0)].into(),
        ..req(MAIN, &["web"], Mode::Auto)
    };

    let err = expect_err(up(&world.deps(), &request))?;

    let AppError::Usage(text) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(text.contains("web") && text.contains("api"), "{text}");
    Ok(())
}
