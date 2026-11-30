//! `timeshare setup`, run as the real binary against a fake `claude` on PATH.
//!
//! Every test puts the fake first on PATH and uses a temp HOME and `CARGO_HOME`, so the
//! real `claude` and the real Claude Code config are never reached. The binary is
//! registered as a local-path install in the temp `CARGO_HOME`, so the marketplace source is
//! the temp git checkout.

mod support;

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;
use support::install::{FAKE_CLAUDE, InstallWorld};
use timeshare_app::testing::TestResult;

const FAKES: &[(&str, &str)] = &[("claude", FAKE_CLAUDE)];

/// `timeshare setup <args>` with the fake first on PATH.
fn setup(world: &InstallWorld, args: &[&str]) -> Command {
    world.command(&world.fakes_first(), &[&["setup"], args].concat())
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn setup_without_tty_or_yes_exits_22_and_runs_nothing() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = setup(&world, &["cc"]).output()?;
    assert_eq!(out.status.code(), Some(22), "{}", stderr_of(&out));
    assert!(stderr_of(&out).contains("--yes"), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn setup_yes_runs_add_and_install() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = setup(&world, &["cc", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            format!("plugin marketplace add {}", world.checkout().display()),
            "plugin install timeshare@timeshare".to_owned(),
        ]
    );
    assert!(
        stdout_of(&out).contains("restart Claude Code to load the plugin"),
        "{}",
        stdout_of(&out)
    );
    Ok(())
}

#[test]
fn setup_yes_json_envelope() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = setup(&world, &["cc", "--yes", "--json"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let env: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["harness"], "cc");
    assert_eq!(env["data"]["result"], "installed");
    Ok(())
}

#[test]
fn setup_already_set_up_changes_nothing_and_needs_no_yes() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = setup(&world, &["cc"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("already set up"),
        "{}",
        stdout_of(&out)
    );
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn setup_other_source_exits_23_without_force() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(Path::new("/somewhere/else"))?;
    let out = setup(&world, &["cc", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(23), "{}", stderr_of(&out));
    assert!(stderr_of(&out).contains("/somewhere/else"));
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn setup_force_replaces_the_other_source() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(Path::new("/somewhere/else"))?;
    let out = setup(&world, &["cc", "--yes", "--force"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            "plugin uninstall timeshare@timeshare".to_owned(),
            "plugin marketplace remove timeshare".to_owned(),
            format!("plugin marketplace add {}", world.checkout().display()),
            "plugin install timeshare@timeshare".to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn setup_status_prints_harness_part() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(Path::new("/src/ts"))?;
    let out = setup(&world, &["cc", "--status"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let text = stdout_of(&out);
    assert!(text.contains("cc"), "{text}");
    assert!(text.contains("0.1.0"), "{text}");
    assert!(text.contains("directory /src/ts"), "{text}");
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn setup_status_when_not_installed() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = setup(&world, &["cc", "--status"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("not set up"),
        "{}",
        stdout_of(&out)
    );
    Ok(())
}

#[test]
fn setup_remove_yes_uninstalls() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = setup(&world, &["cc", "--remove", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            "plugin uninstall timeshare@timeshare",
            "plugin marketplace remove timeshare"
        ]
    );
    assert!(
        stdout_of(&out).contains("restart Claude Code"),
        "{}",
        stdout_of(&out)
    );
    Ok(())
}

#[test]
fn setup_finishes_and_removes_a_half_finished_install() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.plugins("[]")?;
    let status = setup(&world, &["cc", "--status"]).output()?;
    assert!(
        stdout_of(&status).contains("the plugin is not installed"),
        "{}",
        stdout_of(&status)
    );
    let out = setup(&world, &["cc", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), ["plugin install timeshare@timeshare"]);
    let out = setup(&world, &["cc", "--remove", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            "plugin install timeshare@timeshare",
            "plugin marketplace remove timeshare"
        ]
    );
    Ok(())
}

#[test]
fn setup_remove_without_tty_or_yes_exits_22() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = setup(&world, &["cc", "--remove"]).output()?;
    assert_eq!(out.status.code(), Some(22), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn setup_remove_and_status_conflict() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = setup(&world, &["cc", "--remove", "--status"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

#[test]
fn setup_runs_in_agent_session_with_yes() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = setup(&world, &["cc", "--yes"])
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_SESSION_ID", "s1")
        .output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations().len(), 2);
    Ok(())
}

#[test]
fn setup_without_a_local_install_adds_the_github_marketplace() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    // No `.crates2.json`: the install source is unknown, so the marketplace is this build's
    // repository.
    fs::remove_file(world.cargo_home.path().join(".crates2.json"))?;
    let out = setup(&world, &["cc", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            "plugin marketplace add ilhaniskurt/timeshare".to_owned(),
            "plugin install timeshare@timeshare".to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn setup_claude_failure_exits_20() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let claude = world.fake.path().join("claude");
    support::write_script(&claude, "#!/bin/sh\necho 'no network' >&2\nexit 1\n")?;
    let out = setup(&world, &["cc", "--yes"]).output()?;
    assert_eq!(out.status.code(), Some(20), "{}", stderr_of(&out));
    Ok(())
}
