#![cfg(feature = "testing")]
//! `up --variant`: a service runs once for each variant in the same checkout.

mod common;

use common::{
    MAIN, WT, answer, as_human, hold, identity, name, pay, project, req, running, running_variant,
    svc, take, with_variant, world,
};
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_app::config::VariantService;
use timeshare_app::error::AppError;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{TestResult, World, expect_err};
use timeshare_app::usecases::up::{UpAction, UpReport, UpRequest, up};
use timeshare_domain::capacity::CapacityScope;
use timeshare_domain::ids::{InstanceId, InstanceKey, ServiceName, VariantName};
use timeshare_domain::instance::StopReason;
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::time::Timestamp;

fn variant(v: &str) -> VariantName {
    VariantName(v.into())
}

fn in_variant(cwd: &str, services: &[&str], v: &str) -> UpRequest {
    UpRequest {
        variant: Some(variant(v)),
        ..req(cwd, services, Mode::Auto)
    }
}

fn plain_id(service: &str, checkout: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), checkout.into(), 0).id()
}

fn variant_id(service: &str, checkout: &str, v: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), checkout.into(), 0)
        .in_variant(Some(variant(v)))
        .id()
}

fn actions(report: &UpReport) -> Vec<(ServiceName, UpAction)> {
    report
        .services
        .iter()
        .map(|s| (s.service.clone(), s.action.clone()))
        .collect()
}

fn settings(env_file: Option<&str>) -> VariantService {
    VariantService {
        env_file: env_file.map(Into::into),
        ..VariantService::default()
    }
}

/// A world whose services all have variant `testdb`, with no settings.
fn with_testdb(services: &[timeshare_app::config::ServiceConfig], caps: &[(&str, u32)]) -> World {
    let world = world(services, caps);
    let declared = with_variant(&world, "testdb", None, &[]);
    assert!(declared.is_ok(), "{declared:?}");
    world
}

#[test]
fn up_with_variant_starts_a_second_instance_of_the_service_in_the_same_checkout() -> TestResult {
    let world = with_testdb(&[svc("web")], &[]);
    let default = running(&world, "web", MAIN, 100)?;
    let played = answer(&world);

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;

    let id = variant_id("web", MAIN, "testdb");
    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(report.services[0].instance, id);
    assert!(id.0.ends_with(".0.testdb"), "{id:?}");
    let started = world.stored(&id)?;
    assert_eq!(started.key.variant, Some(variant("testdb")));
    assert!(!started.is_primary);
    assert_eq!(
        world.stored(&default.id)?,
        default,
        "the default one is left alone"
    );
    assert_eq!(world.spawner().supervisors(), vec![id]);
    played.check()
}

#[test]
fn the_report_names_the_variant_of_each_service() -> TestResult {
    let world = with_testdb(&[svc("web")], &[]);
    let played = answer(&world);

    let in_testdb = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;
    let default = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(in_testdb.services[0].variant, Some(variant("testdb")));
    assert_eq!(default.services[0].variant, None);
    played.check()
}

#[test]
fn up_without_variant_does_not_join_a_variant_instance() -> TestResult {
    let world = with_testdb(&[svc("web")], &[]);
    let in_testdb = running_variant(&world, "web", MAIN, 100, "testdb")?;
    let played = answer(&world);

    let report = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(report.services[0].instance, plain_id("web", MAIN));
    assert_eq!(world.stored(&in_testdb.id)?, in_testdb);
    played.check()
}

#[test]
fn up_with_variant_does_not_join_the_default_instance() -> TestResult {
    let world = with_testdb(&[svc("web")], &[]);
    let default = running(&world, "web", MAIN, 100)?;
    let played = answer(&world);

    let report = up(&world.deps(), &in_variant(WT, &["web"], "testdb"))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(report.services[0].instance, variant_id("web", WT, "testdb"));
    assert_eq!(world.stored(&default.id)?, default);
    played.check()
}

#[test]
fn two_sessions_join_the_same_variant() -> TestResult {
    let world = with_testdb(&[svc("web")], &[]);
    let mut inst = running_variant(&world, "web", MAIN, 100, "testdb")?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Joined)]);
    assert_eq!(report.services[0].instance, inst.id);
    assert_eq!(world.stored(&inst.id)?.holders.len(), 2);
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn variant_applies_to_dependencies() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = with_testdb(&[svc("api"), web], &[]);
    let api = running(&world, "api", MAIN, 100)?;
    let default_web = running(&world, "web", MAIN, 110)?;
    let played = answer(&world);

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Started),
            (name("web"), UpAction::Started)
        ]
    );
    assert_eq!(
        report.services[0].instance,
        variant_id("api", MAIN, "testdb")
    );
    assert_eq!(
        report.services[1].instance,
        variant_id("web", MAIN, "testdb")
    );
    assert_eq!(world.stored(&api.id)?, api);
    assert_eq!(world.stored(&default_web.id)?, default_web);
    played.check()
}

#[test]
fn variant_instance_gets_a_range_port_although_the_preferred_port_is_free() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(3000);
    let world = with_testdb(&[web], &[]);
    let played = answer(&world);

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;
    assert_eq!(report.services[0].port, 20000);

    let default = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    assert_eq!(
        default.services[0].port, 3000,
        "the default one is unchanged"
    );
    played.check()
}

#[test]
fn variant_instance_counts_against_max_instances() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let world = with_testdb(&[web], &[]);
    let mut held = running(&world, "web", MAIN, 100)?;
    hold(&world, &mut held, "other", HolderKind::Agent)?;
    let before = world.store().instances()?;

    let err = expect_err(up(&world.deps(), &in_variant(MAIN, &["web"], "testdb")))?;

    let AppError::Capacity { service, refusal } = &err else {
        return Err(format!("not a capacity refusal: {err:?}").into());
    };
    assert_eq!(*service, name("web"));
    assert_eq!(refusal.scope, CapacityScope::Service);
    assert_eq!(err.code(), "capacity_refused");
    assert_eq!(world.store().instances()?, before);
    Ok(())
}

#[test]
fn variant_start_evicts_a_lingering_default_instance() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let world = with_testdb(&[web], &[]);
    let mut lingering = running(&world, "web", MAIN, 100)?;
    lingering.linger_since = Some(Timestamp(1));
    world.store().put_instance(&lingering)?;
    let played = answer(&world);

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(
        world.store().take_request(&lingering.id)?,
        Some(SupervisorRequest::Stop {
            generation: lingering.generation.clone(),
            reason: StopReason::Evicted,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(100)]);
    played.check()
}

#[test]
fn variant_instance_gets_no_capability() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![pay()];
    let world = with_testdb(&[web], &[("pay", 1)]);
    let played = answer(&world);

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;
    assert_eq!(
        report.services[0].capabilities,
        BTreeMap::from([(pay(), false)])
    );
    let in_testdb = world.stored(&variant_id("web", MAIN, "testdb"))?;
    assert!(in_testdb.capabilities.get(&pay()).is_some_and(|g| !g.on));

    let default = up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    assert_eq!(
        default.services[0].capabilities,
        BTreeMap::from([(pay(), true)]),
        "the default one that starts later still gets the grant"
    );
    played.check()
}

#[test]
fn take_with_a_variant_is_a_usage_error() -> TestResult {
    let mut web = svc("web");
    web.capabilities = vec![pay()];
    let world = with_testdb(&[web], &[("pay", 1)]);
    let r = UpRequest {
        take: take(&["pay"]),
        ..in_variant(MAIN, &["web"], "testdb")
    };

    let err = expect_err(up(&world.deps(), &r))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    assert_eq!(world.store().instances()?, vec![]);
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn unknown_variant_is_a_usage_error_that_lists_the_variants() -> TestResult {
    let world = with_testdb(&[svc("web")], &[]);
    let declared = with_variant(&world, "load", None, &[]);
    assert!(declared.is_ok(), "{declared:?}");

    let err = expect_err(up(&world.deps(), &in_variant(MAIN, &["web"], "nope")))?;

    let AppError::Usage(message) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(message.contains("'nope'"), "{message}");
    assert!(message.contains("load, testdb"), "{message}");
    assert_eq!(world.store().instances()?, vec![]);

    let bare = common::world(&[svc("web")], &[]);
    let err = expect_err(up(&bare.deps(), &in_variant(MAIN, &["web"], "nope")))?;
    let AppError::Usage(message) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(message.contains("has no variants"), "{message}");
    Ok(())
}

fn with_env_file(file: &str) -> TestResult<World> {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[("web", settings(Some(file)))])?;
    Ok(world)
}

#[test]
fn missing_env_file_fails_before_anything_starts() -> TestResult {
    let mut web = svc("web");
    web.max_instances = Some(1);
    let world = world(&[web], &[]);
    with_variant(
        &world,
        "testdb",
        None,
        &[("web", settings(Some("/secrets/testdb.env")))],
    )?;
    let mut lingering = running(&world, "web", MAIN, 100)?;
    lingering.linger_since = Some(Timestamp(1));
    world.store().put_instance(&lingering)?;
    let before = world.store().instances()?;

    let err = expect_err(up(&world.deps(), &in_variant(MAIN, &["web"], "testdb")))?;

    assert!(matches!(err, AppError::Config(_)), "{err:?}");
    assert_eq!(err.exit_code(), 3);
    assert!(err.to_string().contains("/secrets/testdb.env"), "{err}");
    assert_eq!(world.store().instances()?, before, "no instance is stored");
    assert_eq!(
        world.store().take_request(&lingering.id)?,
        None,
        "nothing is evicted"
    );
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn broken_env_file_names_the_line_and_no_value() -> TestResult {
    let world = with_env_file("/secrets/testdb.env")?;
    world
        .env_files()
        .set("/secrets/testdb.env", "A=1\nsuper-secret-value\n");

    let err = expect_err(up(&world.deps(), &in_variant(MAIN, &["web"], "testdb")))?;

    assert!(matches!(err, AppError::Config(_)), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("/secrets/testdb.env"), "{text}");
    assert!(text.contains("line 2"), "{text}");
    assert!(!text.contains("super-secret-value"), "{text}");
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn env_file_path_forms_resolve_against_home_and_the_config_root() -> TestResult {
    for (file, resolved) in [
        ("~/rota/testdb.env", "/home/test/rota/testdb.env"),
        ("testdb.env", "/w/main/testdb.env"),
        ("/etc/testdb.env", "/etc/testdb.env"),
    ] {
        let world = with_env_file(file)?;
        let played = answer(&world);
        world.env_files().set(resolved, "A=1\n");

        up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;

        assert_eq!(
            world.env_files().reads(),
            vec![std::path::PathBuf::from(resolved)],
            "{file}"
        );
        played.check()?;
    }
    Ok(())
}

#[test]
fn a_home_path_without_a_home_is_a_config_error() -> TestResult {
    let world = with_env_file("~/testdb.env")?;
    world.env_files().set_no_home();

    let err = expect_err(up(&world.deps(), &in_variant(MAIN, &["web"], "testdb")))?;

    assert!(matches!(err, AppError::Config(_)), "{err:?}");
    assert!(err.to_string().contains("~/testdb.env"), "{err}");
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn a_join_reads_no_env_file() -> TestResult {
    let world = with_env_file("/secrets/testdb.env")?;
    let mut inst = running_variant(&world, "web", MAIN, 100, "testdb")?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let report = up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Joined)]);
    assert_eq!(world.env_files().reads(), Vec::<std::path::PathBuf>::new());
    Ok(())
}

#[test]
fn variant_linger_is_the_variant_linger_else_the_agent_linger() -> TestResult {
    let mut web = svc("web");
    web.linger = Some(Duration::from_secs(60));
    let mut world = world(&[web], &[]);
    with_variant(&world, "short", Some(Duration::from_secs(30)), &[])?;
    with_variant(&world, "plain", None, &[])?;
    with_variant(&world, "by_human", None, &[])?;
    world.settings_mut().agent_linger = Duration::from_secs(420);
    let played = answer(&world);

    up(&world.deps(), &in_variant(MAIN, &["web"], "short"))?;
    up(&world.deps(), &in_variant(MAIN, &["web"], "plain"))?;
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;
    as_human(&world);
    up(&world.deps(), &in_variant(MAIN, &["web"], "by_human"))?;

    let linger = |id: InstanceId| -> TestResult<Duration> { Ok(world.stored(&id)?.linger) };
    assert_eq!(
        linger(variant_id("web", MAIN, "short"))?,
        Duration::from_secs(30)
    );
    assert_eq!(
        linger(variant_id("web", MAIN, "plain"))?,
        Duration::from_secs(420),
        "the linger of the service does not apply to a variant instance"
    );
    assert_eq!(
        linger(variant_id("web", MAIN, "by_human"))?,
        Duration::from_secs(420),
        "a variant instance takes the agent linger whoever started it"
    );
    assert_eq!(linger(plain_id("web", MAIN))?, Duration::from_secs(60));
    played.check()
}

#[test]
fn a_variant_instance_stores_the_hash_of_the_launch_it_runs() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let changes = VariantService {
        args: vec!["--no-launch-profile".into()],
        ..VariantService::default()
    };
    with_variant(&world, "testdb", None, &[("web", changes.clone())])?;
    let played = answer(&world);

    up(&world.deps(), &in_variant(MAIN, &["web"], "testdb"))?;
    up(&world.deps(), &req(MAIN, &["web"], Mode::Auto))?;

    let base = svc("web");
    let in_testdb = world.stored(&variant_id("web", MAIN, "testdb"))?;
    let default = world.stored(&plain_id("web", MAIN))?;
    assert_eq!(default.config_hash, Some(base.launch_hash()));
    assert_eq!(
        in_testdb.config_hash,
        Some(base.in_variant(Some(&changes)).launch_hash())
    );
    assert_ne!(in_testdb.config_hash, default.config_hash);
    played.check()
}

#[test]
fn a_mismatch_in_a_variant_gives_hints_that_name_the_variant() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = with_testdb(&[svc("api"), web], &[]);
    running_variant(&world, "api", MAIN, 100, "testdb")?;

    let err = expect_err(up(
        &world.deps(),
        &UpRequest {
            mode: Mode::Here,
            ..in_variant(WT, &["web"], "testdb")
        },
    ))?;

    let hints = err.hint_commands();
    assert!(
        hints.contains(&"timeshare up web --shared-deps --variant testdb".to_owned()),
        "{hints:?}"
    );
    assert!(
        hints.contains(&"timeshare up api --here --variant testdb".to_owned()),
        "{hints:?}"
    );
    Ok(())
}
