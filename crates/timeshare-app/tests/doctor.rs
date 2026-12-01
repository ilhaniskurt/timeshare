#![cfg(feature = "testing")]
//! `doctor`: a report that never fails.

mod common;

use common::{MAIN, grant, name, running, svc, world};
use timeshare_app::config::ServiceConfig;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::install::InstallError;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::ports::process::ExitInfo;
use timeshare_app::ports::session::{CallerHint, IdSourceKind, IdentityError};
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{TestResult, World, install_world};
use timeshare_app::usecases::doctor::{ConfigStatus, doctor};
use timeshare_app::usecases::sweep::sweep;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::install::InstallSource;
use timeshare_domain::instance::Instance;

fn with_port(name: &str, port: u16) -> ServiceConfig {
    let mut s = svc(name);
    s.preferred_port = Some(port);
    s
}

/// An instance of another project, also named `demo`, started in `/o/main`.
#[track_caller]
fn other_demo(world: &World, cap: &str) -> TestResult<Instance> {
    world.git().set(
        "/o/main",
        CheckoutInfo {
            root: "/o/main".into(),
            common_dir: Some("/o/main/.git".into()),
            is_primary: true,
            branch: None,
            head: None,
            dirty: false,
        },
    );
    let mut inst = running(world, "web", "/o/main", 2000)?;
    world.store().delete_instance(&inst.id)?;
    inst.key.project = ProjectId::derive("demo", "/o/main/.git".as_ref());
    inst.id = inst.key.id();
    grant(world, &mut inst, cap)?;
    Ok(inst)
}

#[test]
fn doctor_reports_identity_source_and_config_error() {
    let world = world(&[svc("web")], &[]);
    let broken = ConfigError {
        file: Some("/w/broken/timeshare.toml".into()),
        key: Some("services.web.port".into()),
        message: "must be a number".into(),
    };
    world.config().set_error("/w/broken", broken.clone());

    let report = doctor(
        &world.deps(),
        "/w/broken".as_ref(),
        &CallerHint::default(),
        None,
    );

    assert_eq!(
        report.identity,
        Ok(("sess-test".to_owned(), IdSourceKind::EnvClaudeSessionId))
    );
    assert_eq!(report.state_dir, std::path::PathBuf::from("/fake-state"));
    assert_eq!(report.config, ConfigStatus::Invalid(broken));
    assert_eq!(report.platform, "test");
    assert!(report.ports.is_empty(), "no config, no services");
}

#[test]
fn doctor_never_fails() {
    let world = world(&[svc("web")], &[]);
    world
        .sessions()
        .set_caller(Err(IdentityError::NotFound("no session id".into())));
    world
        .store()
        .fail_next(timeshare_app::ports::store::StoreError::Io("disk".into()));

    let report = doctor(
        &world.deps(),
        "/nowhere".as_ref(),
        &CallerHint::default(),
        None,
    );

    assert_eq!(report.identity, Err("no session id".to_owned()));
    assert_eq!(
        report.config,
        ConfigStatus::Missing("no timeshare.toml covers /nowhere".to_owned())
    );
    assert!(
        report.warnings.iter().any(|w| w.contains("disk")),
        "{report:?}"
    );
}

#[test]
fn doctor_reports_config_summary() {
    let world = world(&[svc("web"), svc("api")], &[]);

    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);

    assert_eq!(
        report.config,
        ConfigStatus::Loaded("demo (2 services)".to_owned())
    );
    assert!(report.warnings.is_empty(), "{report:?}");
}

#[test]
fn doctor_reports_port_status_per_service() -> TestResult {
    let services = vec![
        with_port("web", 20000),
        with_port("api", 20001),
        with_port("db", 20002),
        with_port("cache", 20003),
        svc("worker"),
    ];
    let world = world(&services, &[]);
    let web = running(&world, "web", MAIN, 100)?;
    world.ports().set_listener(
        20001,
        Some(ListenerInfo {
            pid: Some(42),
            cmd: Some("node".into()),
        }),
    );
    world.ports().set_listener(
        20002,
        Some(ListenerInfo {
            pid: None,
            cmd: None,
        }),
    );

    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);

    let status = |s: &str| {
        report
            .ports
            .iter()
            .find(|(n, ..)| *n == name(s))
            .map(|(_, port, status)| (*port, status.clone()))
    };
    assert_eq!(report.ports.len(), 4, "worker has no preferred port");
    assert_eq!(
        status("web"),
        Some((20000, format!("used by instance {}", web.id.0)))
    );
    assert_eq!(
        status("api"),
        Some((20001, "foreign listener (pid 42 `node`)".to_owned()))
    );
    assert_eq!(
        status("db"),
        Some((20002, "foreign listener (owner unknown)".to_owned()))
    );
    assert_eq!(status("cache"), Some((20003, "free".to_owned())));
    Ok(())
}

#[test]
fn doctor_warns_about_same_name_projects() -> TestResult {
    let world = world(&[svc("web")], &[("db", 1)]);
    other_demo(&world, "db")?;

    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);

    assert_eq!(
        report.warnings,
        vec![
            "another project named 'demo' (/o/main/.git) has live instances using capability db"
                .to_owned()
        ]
    );
    Ok(())
}

#[test]
fn doctor_reports_pending_orphans_and_dead_supervisors() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let orphan = running(&world, "web", MAIN, 100)?;
    world.processes().keep_group(101);
    world.processes().kill(100);
    world.processes().exit_child(
        101,
        ExitInfo {
            code: None,
            signal: None,
            usage: None,
        },
    );
    sweep(&world.deps())?;
    running(&world, "api", MAIN, 200)?;
    world.processes().kill(200);

    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);

    assert_eq!(
        report.warnings,
        vec![
            format!("possible orphan group 101 (instance {})", orphan.id.0),
            "2 instance(s) with a dead supervisor".to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn doctor_warns_about_each_unreadable_state_file() {
    let world = world(&[svc("web")], &[]);
    world
        .store()
        .mark_unreadable("/state/instances/x.json", "expected value at line 1");
    world.store().mark_unreadable(
        "/state/sessions/y.json",
        "state file has unknown schema version 2",
    );

    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);

    assert_eq!(
        report.warnings,
        vec![
            "unreadable state file /state/instances/x.json: expected value at line 1".to_owned(),
            "unreadable state file /state/sessions/y.json: state file has unknown schema version 2"
                .to_owned(),
        ]
    );
}

fn source_checkout(root: &str) -> CheckoutInfo {
    CheckoutInfo {
        root: root.into(),
        common_dir: Some(format!("{root}/.git").into()),
        is_primary: true,
        branch: Some("main".into()),
        head: Some("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into()),
        dirty: false,
    }
}

#[test]
fn doctor_reports_install_and_binary() {
    let world = world(&[svc("web")], &[]);
    let mut install = install_world();
    install.build.sha = Some("a1b2c3d".into());
    install.add_probe(
        "cargo",
        Ok(Some(InstallSource::LocalPath {
            checkout: "/src/ts".into(),
        })),
    );
    install.git().set("/src/ts", source_checkout("/src/ts"));

    let report = doctor(
        &world.deps(),
        MAIN.as_ref(),
        &CallerHint::default(),
        Some(&install.deps()),
    );

    assert_eq!(
        report.install,
        Ok("local checkout /src/ts (main a1b2c3d)".to_owned())
    );
    assert_eq!(report.binary, "/home/u/.cargo/bin/timeshare");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn doctor_without_install_deps_leaves_install_empty() {
    let world = world(&[svc("web")], &[]);

    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);

    assert_eq!(report.install, Ok(String::new()));
    assert_eq!(report.binary, "");
}

#[test]
fn probe_error_becomes_doctor_warning_not_failure() {
    let world = world(&[svc("web")], &[]);
    let install = install_world();
    install.add_probe("dist", Err(InstallError::Parse("bad receipt".into())));

    let report = doctor(
        &world.deps(),
        MAIN.as_ref(),
        &CallerHint::default(),
        Some(&install.deps()),
    );

    assert_eq!(
        report.install,
        Ok("unknown (/home/u/.cargo/bin/timeshare)".to_owned())
    );
    assert_eq!(
        report.warnings,
        vec!["install probe dist: bad receipt".to_owned()]
    );
}

#[test]
fn doctor_shows_an_undetectable_install_as_text() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let install = install_world();
    install.add_probe(
        "cargo",
        Ok(Some(InstallSource::LocalPath {
            checkout: "/gone/ts".into(),
        })),
    );

    let report = doctor(
        &world.deps(),
        MAIN.as_ref(),
        &CallerHint::default(),
        Some(&install.deps()),
    );

    let Err(text) = report.install else {
        return Err("expected an install error".into());
    };
    assert!(text.contains("/gone/ts"), "{text}");
    assert_eq!(report.binary, "/home/u/.cargo/bin/timeshare");
    Ok(())
}

#[test]
fn doctor_shows_the_global_limit_and_telemetry() {
    let mut world = world(&[svc("web")], &[]);
    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);
    assert_eq!(report.max_instances, None);
    assert_eq!(report.telemetry, None);

    world.settings_mut().max_instances = Some(3);
    let world = world.with_telemetry();
    let report = doctor(&world.deps(), MAIN.as_ref(), &CallerHint::default(), None);
    assert_eq!(report.max_instances, Some(3));
    assert_eq!(
        report.telemetry,
        Some(std::path::PathBuf::from("/telemetry"))
    );
}
