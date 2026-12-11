#![cfg(feature = "testing")]
//! `logs`.

mod common;

use common::{MAIN, WT, hold, name, running, running_variant, svc, world};
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::logs::{LogsRequest, log_target, logs};
use timeshare_domain::ids::VariantName;
use timeshare_domain::session::HolderKind;

fn request(cwd: &str, service: &str, lines: usize, raw: bool) -> LogsRequest {
    LogsRequest {
        cwd: cwd.into(),
        hint: CallerHint::default(),
        service: name(service),
        variant: None,
        lines,
        raw,
    }
}

const COLOURED: &str = "\u{1b}[32mlistening\u{1b}[0m on 7078";

#[test]
fn logs_resolves_held_instance_and_strips_ansi() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // The caller holds the instance in the main checkout; it works in the worktree.
    let mut held = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut held, "sess-test", HolderKind::Agent)?;
    let own = running(&world, "web", WT, 1010)?;
    world.logs().append(&held.id, "old line");
    world.logs().append(&held.id, COLOURED);
    world.logs().append(&own.id, "wrong instance");

    let got = logs(&world.deps(), &request(WT, "web", 2, false))?;

    assert_eq!(got, vec!["old line", "listening on 7078"]);
    Ok(())
}

#[test]
fn logs_raw_keeps_ansi() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = running(&world, "web", MAIN, 1000)?;
    world.logs().append(&inst.id, COLOURED);

    let got = logs(&world.deps(), &request(MAIN, "web", 50, true))?;

    assert_eq!(got, vec![COLOURED]);
    Ok(())
}

#[test]
fn logs_without_instance_or_service_is_not_found() {
    let world = world(&[svc("web")], &[]);
    let call = |service: &str| logs(&world.deps(), &request(MAIN, service, 10, false));

    assert!(matches!(call("web"), Err(AppError::NotFound(_))));
    assert!(matches!(call("nope"), Err(AppError::NotFound(_))));
}

#[test]
fn log_target_is_the_held_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut held = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut held, "sess-test", HolderKind::Agent)?;
    running(&world, "web", WT, 1010)?;

    let got = log_target(
        &world.deps(),
        WT.as_ref(),
        &CallerHint::default(),
        &name("web"),
        None,
    );

    assert_eq!(got, Ok(held.id));
    Ok(())
}

fn in_variant(cwd: &str, service: &str, variant: &str) -> LogsRequest {
    LogsRequest {
        variant: Some(VariantName(variant.into())),
        ..request(cwd, service, 10, false)
    }
}

#[test]
fn logs_with_variant_reads_that_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut default = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut default, "sess-test", HolderKind::Agent)?;
    let in_testdb = running_variant(&world, "web", MAIN, 2000, "testdb")?;
    world.logs().append(&default.id, "from the default");
    world.logs().append(&in_testdb.id, "from testdb");

    let got = logs(&world.deps(), &in_variant(MAIN, "web", "testdb"))?;

    assert_eq!(got, vec!["from testdb"]);
    let plain = logs(&world.deps(), &request(MAIN, "web", 10, false))?;
    assert_eq!(plain, vec!["from the default"]);
    Ok(())
}

#[test]
fn logs_without_flag_read_the_held_variant_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = running(&world, "web", MAIN, 1000)?;
    let mut in_testdb = running_variant(&world, "web", MAIN, 2000, "testdb")?;
    hold(&world, &mut in_testdb, "sess-test", HolderKind::Agent)?;
    world.logs().append(&default.id, "from the default");
    world.logs().append(&in_testdb.id, "from testdb");

    let got = logs(&world.deps(), &request(MAIN, "web", 10, false))?;

    assert_eq!(got, vec!["from testdb"]);
    Ok(())
}

#[test]
fn logs_with_a_variant_that_no_instance_has_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = running(&world, "web", MAIN, 1000)?;
    world.logs().append(&default.id, "from the default");

    let got = logs(&world.deps(), &in_variant(MAIN, "web", "testdb"));

    assert!(matches!(got, Err(AppError::NotFound(_))), "{got:?}");
    Ok(())
}
