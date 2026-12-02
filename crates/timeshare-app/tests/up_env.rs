#![cfg(feature = "testing")]
//! `up --env`: values for the services of a call, in a variant that may be ad hoc.

mod common;

use common::{
    MAIN, WT, answer, hold, name, project, req, running_variant, svc, with_variant, world,
};
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_app::config::{ServiceConfig, VariantService};
use timeshare_app::error::AppError;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{TestResult, World, expect_err};
use timeshare_app::usecases::launch::render_launch;
use timeshare_app::usecases::up::{UpAction, UpReport, UpRequest, up};
use timeshare_domain::ids::{InstanceId, InstanceKey, ServiceName, VariantName};
use timeshare_domain::instance::{Instance, InstanceState, StopReason, VariantOrigin};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;

fn variant(v: &str) -> VariantName {
    VariantName(v.into())
}

fn pairs(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn call(cwd: &str, services: &[&str], v: Option<&str>, env: &[(&str, &str)]) -> UpRequest {
    UpRequest {
        variant: v.map(variant),
        env: pairs(env),
        ..req(cwd, services, Mode::Auto)
    }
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

/// The env that the supervisor gives the child of `inst` (the config of MAIN).
#[track_caller]
fn launch_env(world: &World, service: &ServiceConfig, inst: &Instance) -> TestResult<Vec<String>> {
    let deps = world.deps();
    let cfg = deps
        .config
        .load(MAIN.as_ref(), &deps.runtimes)?
        .ok_or("no config for the checkout")?
        .config;
    let (launch, _) = render_launch(&deps, &cfg, service, inst, &BTreeMap::new())?;
    Ok(launch.env.iter().map(|(k, v)| format!("{k}={v}")).collect())
}

fn web_with_env() -> ServiceConfig {
    let mut web = svc("web");
    web.env = pairs(&[("MODE", "service"), ("KEEP", "service")]);
    web
}

#[test]
fn env_without_variant_is_a_usage_error() -> TestResult {
    let world = world(&[svc("web")], &[]);

    let err = expect_err(up(
        &world.deps(),
        &call(MAIN, &["web"], None, &[("A", "s3cret")]),
    ))?;

    let AppError::Usage(message) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(message.contains("--variant"), "{message}");
    assert!(!message.contains("s3cret"), "{message}");
    assert_eq!(world.store().instances()?, vec![]);
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn env_key_must_be_a_shell_name() -> TestResult {
    let world = world(&[svc("web")], &[]);
    for key in ["", "1A", "A-B", "A B", "A=B", "A.B", "ä"] {
        let request = call(MAIN, &["web"], Some("load"), &[(key, "s3cret")]);
        let err = expect_err(up(&world.deps(), &request))?;
        let AppError::Usage(message) = &err else {
            return Err(format!("{key:?}: not a usage error: {err:?}").into());
        };
        assert!(!message.contains("s3cret"), "{message}");
    }
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn an_env_value_with_a_nul_byte_is_a_usage_error_that_names_the_key_and_not_the_value() -> TestResult
{
    let world = world(&[svc("web")], &[]);
    let request = call(MAIN, &["web"], Some("load"), &[("TOKEN", "s3cr\0et")]);

    let err = expect_err(up(&world.deps(), &request))?;

    let AppError::Usage(message) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(message.contains("TOKEN"), "{message}");
    assert!(!message.contains("s3cr"), "{message}");
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn a_value_can_have_equals_and_be_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    let env = [("Conn", "Server=db;Pwd=a=b"), ("Empty", "")];

    up(&world.deps(), &call(MAIN, &["web"], Some("load"), &env))?;

    let stored = world.stored(&variant_id("web", MAIN, "load"))?;
    assert_eq!(stored.env_overrides, pairs(&env));
    played.check()
}

#[test]
fn adhoc_variant_starts_with_the_pairs() -> TestResult {
    let mut world = world(&[web_with_env()], &[]);
    world.settings_mut().agent_linger = Duration::from_secs(420);
    let played = answer(&world);
    let env = [("LoadTest__Enabled", "true"), ("MODE", "load")];

    let report = up(&world.deps(), &call(MAIN, &["web"], Some("load"), &env))?;

    let id = variant_id("web", MAIN, "load");
    assert_eq!(actions(&report), vec![(name("web"), UpAction::Started)]);
    assert_eq!(report.services[0].instance, id);
    assert_eq!(report.services[0].variant, Some(variant("load")));
    let started = world.stored(&id)?;
    assert_eq!(started.key.variant, Some(variant("load")));
    assert_eq!(started.env_overrides, pairs(&env));
    assert_eq!(started.variant_origin, VariantOrigin::AdHoc);
    assert!(!started.is_primary);
    assert_eq!(started.linger, Duration::from_secs(420));
    assert_eq!(
        started.config_hash,
        Some(web_with_env().in_variant(None).launch_hash()),
        "the pairs are no part of the launch hash"
    );
    assert_eq!(
        launch_env(&world, &web_with_env(), &started)?,
        vec!["KEEP=service", "LoadTest__Enabled=true", "MODE=load",],
        "the pairs come after the service env"
    );
    played.check()
}

#[test]
fn a_dependency_of_an_adhoc_variant_runs_in_it_without_the_pairs() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[]);
    let played = answer(&world);

    let report = up(
        &world.deps(),
        &call(MAIN, &["web"], Some("v"), &[("X", "1")]),
    )?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Started),
            (name("web"), UpAction::Started)
        ]
    );
    let api = world.stored(&variant_id("api", MAIN, "v"))?;
    let web = world.stored(&variant_id("web", MAIN, "v"))?;
    assert_eq!(
        api.env_overrides,
        BTreeMap::new(),
        "env is for the named services only"
    );
    assert_eq!(api.variant_origin, VariantOrigin::AdHoc);
    assert_eq!(web.env_overrides, pairs(&[("X", "1")]));
    played.check()
}

#[test]
fn env_in_a_variant_of_the_config_comes_after_its_env() -> TestResult {
    let world = world(&[web_with_env()], &[]);
    let settings = VariantService {
        env: pairs(&[("MODE", "variant"), ("V", "variant")]),
        ..VariantService::default()
    };
    with_variant(
        &world,
        "testdb",
        Some(Duration::from_secs(30)),
        &[("web", settings)],
    )?;
    let played = answer(&world);

    up(
        &world.deps(),
        &call(MAIN, &["web"], Some("testdb"), &[("V", "call")]),
    )?;

    let started = world.stored(&variant_id("web", MAIN, "testdb"))?;
    assert_eq!(
        started.variant_origin,
        VariantOrigin::Config,
        "the config has the variant"
    );
    assert_eq!(
        started.linger,
        Duration::from_secs(30),
        "the variant's linger"
    );
    assert_eq!(
        launch_env(&world, &web_with_env(), &started)?,
        vec!["KEEP=service", "MODE=variant", "V=call"]
    );
    played.check()
}

#[test]
fn same_pairs_join() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    let request = call(MAIN, &["web"], Some("load"), &[("A", "1"), ("B", "2")]);
    up(&world.deps(), &request)?;
    let mut inst = world.stored(&variant_id("web", MAIN, "load"))?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let report = up(&world.deps(), &request)?;

    assert_eq!(actions(&report), vec![(name("web"), UpAction::Joined)]);
    assert_eq!(world.spawner().supervisors().len(), 1);
    played.check()
}

#[test]
fn no_env_joins_an_adhoc_variant() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[]);
    let played = answer(&world);
    up(
        &world.deps(),
        &call(MAIN, &["web"], Some("load"), &[("A", "1")]),
    )?;
    let mut inst = world.stored(&variant_id("web", MAIN, "load"))?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let report = up(&world.deps(), &call(MAIN, &["web"], Some("load"), &[]))?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Joined),
            (name("web"), UpAction::Joined)
        ]
    );
    assert_eq!(
        world.stored(&inst.id)?.env_overrides,
        pairs(&[("A", "1")]),
        "the join leaves the pairs"
    );
    played.check()
}

#[test]
fn unknown_variant_without_env_is_still_a_usage_error() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[])?;

    let err = expect_err(up(&world.deps(), &call(MAIN, &["web"], Some("load"), &[])))?;

    let AppError::Usage(message) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(message.contains("'load'"), "{message}");
    assert!(message.contains("testdb"), "{message}");
    assert_eq!(world.store().instances()?, vec![]);
    Ok(())
}

#[test]
fn a_variant_that_left_the_config_is_not_joined_without_env() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running_variant(&world, "web", MAIN, 100, "gone")?;

    let err = expect_err(up(&world.deps(), &call(MAIN, &["web"], Some("gone"), &[])))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    Ok(())
}

/// Starts `web` in variant `load` with `A=1`, in `checkout`, and returns its stored form.
fn adhoc_web(world: &World, checkout: &str) -> TestResult<Instance> {
    up(
        &world.deps(),
        &call(checkout, &["web"], Some("load"), &[("A", "1")]),
    )?;
    let id = variant_id("web", checkout, "load");
    let mut inst = world.stored(&id)?;
    hold(world, &mut inst, "other", HolderKind::Agent)?;
    world.stored(&id)
}

fn assert_env_mismatch(err: &AppError) -> TestResult {
    let AppError::EnvMismatch {
        service,
        variant: v,
    } = err
    else {
        return Err(format!("not an env mismatch: {err:?}").into());
    };
    assert_eq!((service, v), (&name("web"), &variant("load")));
    assert_eq!(err.exit_code(), 10);
    assert_eq!(err.code(), "mismatch");
    let text = err.to_string();
    assert_eq!(text, "variant load of web runs with other --env values");
    assert!(!text.contains("s3cret"), "{text}");
    assert_eq!(
        err.hint_commands(),
        vec![
            "timeshare stop web --variant load".to_owned(),
            "timeshare up web --variant <other-name> --env …".to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn other_pairs_are_a_mismatch_and_start_nothing() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    for mode in [Mode::Auto, Mode::Shared, Mode::Here] {
        let world = world(&[svc("api"), web.clone()], &[]);
        let played = answer(&world);
        let before = adhoc_web(&world, MAIN)?;
        let supervisors = world.spawner().supervisors();
        let events = world.events().all();
        let request = UpRequest {
            mode,
            ..call(MAIN, &["web"], Some("load"), &[("A", "s3cret")])
        };

        let err = expect_err(up(&world.deps(), &request))?;

        assert_env_mismatch(&err)?;
        assert_eq!(world.stored(&before.id)?, before);
        assert_eq!(world.spawner().supervisors(), supervisors, "{mode:?}");
        assert_eq!(world.events().all(), events, "{mode:?}");
        played.check()?;
    }
    Ok(())
}

#[test]
fn other_pairs_in_another_checkout_are_a_mismatch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    let before = adhoc_web(&world, WT)?;
    let supervisors = world.spawner().supervisors();

    for mode in [Mode::Auto, Mode::Shared, Mode::Here] {
        let request = UpRequest {
            mode,
            ..call(MAIN, &["web"], Some("load"), &[("A", "s3cret")])
        };
        let err = expect_err(up(&world.deps(), &request))?;
        assert_env_mismatch(&err)?;
    }

    assert_eq!(world.stored(&before.id)?, before);
    assert_eq!(world.spawner().supervisors(), supervisors);
    played.check()
}

#[test]
fn pairs_against_an_instance_without_pairs_are_a_mismatch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "load", None, &[])?;
    let mut inst = running_variant(&world, "web", MAIN, 100, "load")?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let err = expect_err(up(
        &world.deps(),
        &call(MAIN, &["web"], Some("load"), &[("A", "s3cret")]),
    ))?;

    assert_env_mismatch(&err)?;
    Ok(())
}

#[test]
fn other_pairs_of_the_same_keys_are_a_mismatch_but_a_subset_is_too() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let played = answer(&world);
    adhoc_web(&world, MAIN)?;

    for env in [&[("A", "2")][..], &[("A", "1"), ("B", "2")], &[("B", "1")]] {
        let err = expect_err(up(&world.deps(), &call(MAIN, &["web"], Some("load"), env)))?;
        assert!(
            matches!(err, AppError::EnvMismatch { .. }),
            "{env:?}: {err:?}"
        );
    }
    played.check()
}

#[test]
fn no_value_is_in_an_event_a_report_or_telemetry() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    let played = answer(&world);

    let report = up(
        &world.deps(),
        &call(MAIN, &["web"], Some("load"), &[("TOKEN", "s3cret-value")]),
    )?;

    for (what, text) in [
        ("report", format!("{report:?}")),
        ("events", format!("{:?}", world.events().all())),
        ("telemetry", format!("{:?}", world.telemetry())),
    ] {
        assert!(!text.contains("s3cret-value"), "{what}: {text}");
    }
    played.check()
}

/// A live ad hoc instance of `service` in variant `load` of `checkout`, held by another
/// session, with no pairs.
#[track_caller]
fn adhoc_running(world: &World, service: &str, checkout: &str, pid: u32) -> TestResult<Instance> {
    let mut inst = running_variant(world, service, checkout, pid, "load")?;
    inst.variant_origin = VariantOrigin::AdHoc;
    world.store().put_instance(&inst)?;
    hold(world, &mut inst, "other", HolderKind::Agent)?;
    world.stored(&inst.id)
}

/// A call without `--env` for an ad hoc variant must fail as an unknown variant, and leave
/// every instance and every spawned supervisor as it was.
#[track_caller]
fn assert_refused_and_nothing_changed(world: &World, request: &UpRequest) -> TestResult {
    let before = world.store().instances()?;
    let supervisors = world.spawner().supervisors();
    let events = world.events().all();

    let err = expect_err(up(&world.deps(), request))?;

    let AppError::Usage(message) = &err else {
        return Err(format!("not a usage error: {err:?}").into());
    };
    assert!(message.contains("unknown variant 'load'"), "{message}");
    assert_eq!(world.store().instances()?, before);
    assert_eq!(world.spawner().supervisors(), supervisors);
    assert_eq!(world.events().all(), events);
    Ok(())
}

#[test]
fn a_stopping_adhoc_instance_is_not_joined_and_no_pairless_one_starts() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = adhoc_running(&world, "web", MAIN, 100)?;
    inst.state = InstanceState::Stopping {
        reason: StopReason::LingerEnded,
    };
    world.store().put_instance(&inst)?;

    assert_refused_and_nothing_changed(&world, &call(MAIN, &["web"], Some("load"), &[]))?;
    assert_refused_and_nothing_changed(&world, &call(WT, &["web"], Some("load"), &[]))
}

#[test]
fn an_adhoc_instance_with_a_dead_unreaped_supervisor_is_not_replaced_by_a_pairless_one()
-> TestResult {
    let world = world(&[svc("web")], &[]);
    adhoc_running(&world, "web", MAIN, 100)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().empty_group(101);

    // The reap of the dead supervisor is its own write; the call starts nothing after it.
    let supervisors = world.spawner().supervisors();
    let err = expect_err(up(&world.deps(), &call(MAIN, &["web"], Some("load"), &[])))?;
    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(world.spawner().supervisors(), supervisors);
    let live: Vec<_> = world
        .store()
        .instances()?
        .into_iter()
        .filter(|i| matches!(i.state, InstanceState::Starting | InstanceState::Ready))
        .collect();
    assert_eq!(live, vec![]);
    Ok(())
}

#[test]
fn another_service_is_not_started_in_an_adhoc_variant_without_env() -> TestResult {
    let world = world(&[svc("api"), svc("web")], &[]);
    adhoc_running(&world, "web", MAIN, 100)?;

    assert_refused_and_nothing_changed(&world, &call(MAIN, &["api"], Some("load"), &[]))
}

#[test]
fn a_call_that_names_a_joinable_and_an_unjoinable_service_starts_and_joins_nothing() -> TestResult {
    let world = world(&[svc("api"), svc("web")], &[]);
    adhoc_running(&world, "web", MAIN, 100)?;

    for services in [&["web", "api"][..], &["api", "web"]] {
        assert_refused_and_nothing_changed(&world, &call(MAIN, services, Some("load"), &[]))?;
    }
    Ok(())
}

#[test]
fn here_without_env_does_not_start_a_pairless_adhoc_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    adhoc_running(&world, "web", WT, 100)?;
    let request = UpRequest {
        mode: Mode::Here,
        ..call(MAIN, &["web"], Some("load"), &[])
    };

    assert_refused_and_nothing_changed(&world, &request)
}

#[test]
fn a_dependency_may_start_in_an_adhoc_variant_when_a_named_service_joins() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[]);
    let played = answer(&world);
    adhoc_running(&world, "web", MAIN, 100)?;

    let report = up(&world.deps(), &call(MAIN, &["web"], Some("load"), &[]))?;

    assert_eq!(
        actions(&report),
        vec![
            (name("api"), UpAction::Started),
            (name("web"), UpAction::Joined)
        ]
    );
    let api = world.stored(&variant_id("api", MAIN, "load"))?;
    assert_eq!(api.variant_origin, VariantOrigin::AdHoc);
    assert_eq!(api.env_overrides, BTreeMap::new());
    played.check()
}
