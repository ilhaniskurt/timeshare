//! `timeshare view`: the checks that come before the first frame. The viewer itself runs on
//! a pty (`view_pty.rs`); here no command has a terminal.

mod support;

use std::process::Output;
use support::detached::{Detached, Mode};
use timeshare_app::testing::TestResult;

const CONFIG: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sleep", "30"]
"#;

fn world() -> TestResult<Detached> {
    Detached::new(CONFIG, &["sleep"])
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[track_caller]
fn assert_code(out: &Output, code: i32) {
    assert_eq!(out.status.code(), Some(code), "{}", support::show(out));
}

/// A refused `view` writes nothing but telemetry.
#[track_caller]
fn assert_nothing_written(world: &Detached) {
    let files = world.state_files();
    let elsewhere: Vec<&String> = files
        .iter()
        .filter(|f| !f.starts_with("telemetry/"))
        .collect();
    assert_eq!(elsewhere, Vec::<&String>::new(), "{files:?}");
}

/// `args` in a directory with no `timeshare.toml` above it.
#[track_caller]
fn run_outside_a_project(world: &Detached, args: &[&str]) -> TestResult<Output> {
    let bare = tempfile::TempDir::new_in(world.home.path())?;
    let started = world.start_in(Mode::Plain, args, bare.path())?;
    Ok(started.finish().ok_or("the command did not finish")?)
}

#[test]
fn view_refused_in_agent_session_exit_16() -> TestResult {
    let world = world()?;

    let out = world.run(Some("sess-ab12"), &["view"])?;

    assert_code(&out, 16);
    assert!(
        text(&out.stderr).contains("timeshare ls"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn view_json_is_usage_exit_2() -> TestResult {
    let world = world()?;

    let out = world.run(None, &["--json", "view"])?;

    assert_code(&out, 2);
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(envelope["code"], "usage", "{}", support::show(&out));
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn view_without_project_exit_3() -> TestResult {
    let world = world()?;

    let out = run_outside_a_project(&world, &["view"])?;

    assert_code(&out, 3);
    assert!(
        text(&out.stderr).contains("no timeshare.toml"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn view_without_terminal_exit_1() -> TestResult {
    let world = world()?;

    let out = world.run(None, &["view"])?;

    assert_code(&out, 1);
    assert!(
        text(&out.stderr).contains("timeshare view needs a terminal"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn the_checks_come_in_the_order_agent_json_project_terminal() -> TestResult {
    let world = world()?;

    // An agent session with --json: the agent check first.
    let agent_json = world.run(Some("sess-ab12"), &["--json", "view"])?;
    assert_code(&agent_json, 16);
    // --json outside a project: the usage error first.
    let json_bare = run_outside_a_project(&world, &["--json", "view"])?;
    assert_code(&json_bare, 2);
    // Outside a project with no terminal: the project first.
    let bare = run_outside_a_project(&world, &["view"])?;
    assert_code(&bare, 3);
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn view_is_in_the_help() -> TestResult {
    let world = world()?;

    let out = world.run(None, &["--help"])?;

    assert_code(&out, 0);
    let help = text(&out.stdout);
    assert!(
        help.lines().any(|l| l.trim_start().starts_with("view ")),
        "{help}"
    );
    Ok(())
}
