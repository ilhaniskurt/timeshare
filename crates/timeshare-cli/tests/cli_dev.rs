//! `dev up` and `dev down`, against real `python3 -m http.server` processes.
//!
//! Every command runs as a human unless a test names a session: the wrapper of
//! `support::detached` takes it out from under any `claude` ancestor of the test run,
//! and gives it no terminal.

mod support;

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;
use support::detached::{Detached, Mode, Started};
use support::pty::Pty;
use support::{try_wait_for, wait_for};
use timeshare_app::testing::TestResult;
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::session::SessionKey;

const FAST: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` listens 2 s after it starts.
const SLOW: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "sleep 2; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` never listens within the test.
const NEVER: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "sleep 25", "{port}"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` exits at once.
const BROKEN: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "echo boom-from-api; exit 3"]
ready = { http = "/" }
"#;

/// `api` lingers for a minute after its last holder leaves.
const LINGER: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1m"
"#;

/// Two services; `dev up` starts both.
const TWO: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"

[services.web]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` sets no linger: its instance gets the default of whoever started it.
const NO_LINGER: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
"#;

const WAIT: Duration = Duration::from_secs(20);
/// The argv words of the servers of these tests, besides their port.
const NEEDLES: &[&str] = &["http.server", "sleep 25"];

fn world(config: &str) -> TestResult<Detached> {
    Detached::new(config, NEEDLES)
}

#[track_caller]
fn finished(started: &Started) -> TestResult<Output> {
    Ok(started.finish().ok_or("the command did not finish")?)
}

/// The record files of the dev runs of `world`.
fn dev_run_files(world: &Detached) -> Vec<PathBuf> {
    let projects = world.state.path().join("projects");
    let dirs: Vec<PathBuf> = fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|project| project.path().join("dev-runs"))
        .collect();
    let files = dirs
        .iter()
        .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten());
    files
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[track_caller]
fn assert_code(out: &Output, code: i32) {
    assert_eq!(out.status.code(), Some(code), "{}", support::show(out));
}

#[test]
fn dev_up_refused_in_agent_session_exit_16() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(Some("sess-ab12"), &["dev", "up"])?;

    assert_code(&out, 16);
    assert!(
        text(&out.stderr).contains("timeshare up"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn dev_down_refused_in_agent_session_exit_16() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(Some("sess-ab12"), &["dev", "down"])?;

    assert_code(&out, 16);
    assert!(
        text(&out.stderr).contains("timeshare leave"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

/// A refused command writes nothing but telemetry: no instance, session, dev run or request.
#[track_caller]
fn assert_nothing_written(world: &Detached) {
    let files = world.state_files();
    let elsewhere: Vec<&String> = files
        .iter()
        .filter(|f| !f.starts_with("telemetry/"))
        .collect();
    assert_eq!(elsewhere, Vec::<&String>::new(), "{files:?}");
}

/// The envelope of a refusal in `--json`: exit 16, code `agent_session`, and the command
/// that the agent uses instead, in the message and in the hints.
#[track_caller]
fn assert_refusal_envelope(out: &Output, instead: &str) -> TestResult {
    assert_code(out, 16);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "agent_session");
    assert_eq!(env["exit_code"], 16);
    let message = env["error"]["message"].as_str().ok_or("no message")?;
    assert!(message.contains(instead), "{message}");
    assert_eq!(env["error"]["hint_commands"], serde_json::json!([instead]));
    Ok(())
}

#[test]
fn dev_up_refusal_in_json_names_up() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(Some("sess-ab12"), &["--json", "dev", "up"])?;

    assert_refusal_envelope(&out, "timeshare up")?;
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn dev_down_refusal_in_json_names_leave() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(Some("sess-ab12"), &["--json", "dev", "down"])?;

    assert_refusal_envelope(&out, "timeshare leave")?;
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn dev_alone_prints_help() -> TestResult {
    let world = world(FAST)?;
    let out = support::timeshare(
        world.home.path(),
        world.state.path(),
        world.repo.path(),
        &support::host_path(),
    )
    .arg("dev")
    .output()?;

    assert_code(&out, 2);
    let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(shown.contains("Usage: timeshare dev"), "{shown}");
    let commands: Vec<&str> = shown
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert!(commands.contains(&"up"), "{shown}");
    assert!(commands.contains(&"down"), "{shown}");
    assert_eq!(world.instances()?, Vec::<Instance>::new());
    Ok(())
}

#[test]
fn dev_up_needs_no_terminal() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(None, &["dev", "up"])?;

    assert_code(&out, 0);
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with("api  started    http://localhost:"),
        "{stdout}"
    );
    let api = world.instances()?;
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].state, InstanceState::Ready);
    assert!(
        api[0]
            .holders
            .iter()
            .any(|c| matches!(c.session, SessionKey::Human { .. })),
        "{:?}",
        api[0].holders
    );
    Ok(())
}

#[test]
fn dev_up_starts_an_instance_with_the_human_default_linger() -> TestResult {
    let world = world(NO_LINGER)?;

    let out = world.run(None, &["dev", "up"])?;

    assert_code(&out, 0);
    let api = world.instances()?;
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].linger, Duration::from_mins(10));
    Ok(())
}

#[test]
fn up_by_an_agent_starts_an_instance_with_the_agent_linger() -> TestResult {
    let world = world(NO_LINGER)?;

    let out = world.run(Some("sess-ab12"), &["up", "api"])?;

    assert_code(&out, 0);
    let api = world.instances()?;
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].linger, Duration::from_mins(2));
    Ok(())
}

#[test]
fn dev_up_prints_each_line_as_it_happens() -> TestResult {
    let world = world(SLOW)?;

    let up = world.start(Mode::Plain, None, &["dev", "up"])?;

    let early = wait_for(WAIT, || up.stdout().contains("started"));
    assert!(early, "no started line: {}", up.stdout());
    assert!(!up.done(), "the command ended before the service listened");
    let out = finished(&up)?;
    assert_code(&out, 0);
    let stdout = text(&out.stdout);
    assert!(stdout.contains("api  ready"), "{stdout}");
    assert!(stdout.find("started") < stdout.find("ready"), "{stdout}");
    Ok(())
}

#[test]
fn dev_up_exit_code_is_the_error_of_up() -> TestResult {
    let world = world(BROKEN)?;

    let out = world.run(None, &["dev", "up"])?;

    assert_code(&out, 14);
    let stderr = text(&out.stderr);
    assert!(stderr.contains("api did not become ready"), "{stderr}");
    assert!(stderr.contains("boom-from-api"), "{stderr}");
    Ok(())
}

#[test]
fn dev_up_json_prints_one_envelope() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(None, &["--json", "dev", "up"])?;

    assert_code(&out, 0);
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let env: Value = serde_json::from_str(&stdout)?;
    assert_eq!(env["ok"], true);
    let service = &env["data"]["services"][0];
    assert_eq!(service["service"], "api");
    assert!(
        service["instance"]
            .as_str()
            .is_some_and(|i| i.contains("api"))
    );
    assert!(
        service["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("http://localhost:"))
    );
    assert_eq!(service["action"], "started");
    assert!(service.get("started_by").is_some(), "{service}");
    assert_eq!(env["data"]["services"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[test]
fn dev_up_json_failure_has_the_recorded_error() -> TestResult {
    let world = world(BROKEN)?;

    let out = world.run(None, &["--json", "dev", "up"])?;

    assert_code(&out, 14);
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let env: Value = serde_json::from_str(&stdout)?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "readiness_failed");
    assert_eq!(env["exit_code"], 14);
    assert!(
        env["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("api did not become ready")),
        "{env}"
    );
    assert!(env["error"]["hint_commands"].is_array(), "{env}");
    // The run committed `api` before it failed: the envelope still says what it started.
    assert_eq!(env["data"]["profile"], "default");
    assert_eq!(env["data"]["services"][0]["service"], "api");
    assert_eq!(env["data"]["services"][0]["action"], "started");
    Ok(())
}

#[test]
fn dev_up_does_not_fail_on_a_closed_stdout() -> TestResult {
    let world = world(FAST)?;

    let up = world.start(Mode::ClosedStdout, None, &["dev", "up"])?;

    let out = finished(&up)?;
    assert_code(&out, 0);
    assert!(
        !text(&out.stderr).contains("panicked"),
        "{}",
        support::show(&out)
    );
    Ok(())
}

#[test]
fn dev_up_reports_a_stdout_that_cannot_be_written_once() -> TestResult {
    let world = world(FAST)?;

    let up = world.start(Mode::FullStdout, None, &["dev", "up"])?;

    let out = finished(&up)?;
    assert_code(&out, 1);
    let stderr = text(&out.stderr);
    assert_eq!(
        stderr.matches("cannot write the output").count(),
        1,
        "{stderr}"
    );
    // The run itself went on.
    let api = world.instances()?;
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].state, InstanceState::Ready);
    Ok(())
}

#[test]
fn ctrl_c_ends_only_the_wait() -> TestResult {
    let world = world(SLOW)?;
    let up = world.start(Mode::Group, None, &["dev", "up"])?;
    assert!(
        wait_for(WAIT, || up.stdout().contains("started")),
        "{}",
        up.stdout()
    );
    // The signal goes to the group of the wrapper, and only while the wrapper still leads it.
    let leader = up.group_leader()?;
    assert!(leader.leads_group());
    let argv = leader.argv();
    assert!(argv.iter().any(|a| a == "python3"), "{argv:?}");
    assert!(
        argv.iter().any(|a| *a == up.path().display().to_string()),
        "{argv:?}"
    );

    let sent = leader.signal("INT", true)?;

    assert!(sent, "the wrapper is not the process that was seen");
    let out = finished(&up)?;
    assert_ne!(out.status.code(), Some(0), "{}", support::show(&out));
    let ready = try_wait_for(WAIT, || {
        Ok(world
            .instances()?
            .iter()
            .any(|i| i.state == InstanceState::Ready))
    })?;
    assert!(ready, "the service did not become ready");
    let api = world.instances()?;
    assert!(
        api[0]
            .holders
            .iter()
            .any(|c| matches!(c.session, SessionKey::Human { .. })),
        "{:?}",
        api[0].holders
    );
    Ok(())
}

#[test]
fn dev_down_cancels_a_running_dev_up() -> TestResult {
    let world = world(NEVER)?;
    let up = world.start(Mode::Plain, None, &["dev", "up"])?;
    assert!(
        wait_for(WAIT, || up.stdout().contains("started")),
        "{}",
        up.stdout()
    );

    let down = world.run(None, &["dev", "down"])?;

    assert_code(&down, 0);
    assert!(
        text(&down.stdout).starts_with("cancelled 1 launch\n"),
        "{}",
        support::show(&down)
    );
    let out = finished(&up)?;
    assert_code(&out, 1);
    assert!(
        text(&out.stderr).contains("timeshare: cancelled"),
        "{}",
        support::show(&out)
    );
    Ok(())
}

#[test]
fn a_cancelled_dev_up_has_the_code_cancelled_in_json() -> TestResult {
    let world = world(NEVER)?;
    let up = world.start(Mode::Plain, None, &["--json", "dev", "up"])?;
    assert!(
        wait_for(WAIT, || !world.instances().unwrap_or_default().is_empty()),
        "api never started"
    );

    let down = world.run(None, &["--json", "dev", "down"])?;
    assert_code(&down, 0);
    let down_env: Value = serde_json::from_str(&text(&down.stdout))?;
    let cancelled = down_env["data"]["cancelled"]
        .as_array()
        .ok_or("no cancelled array")?;
    assert_eq!(cancelled.len(), 1, "{down_env}");
    assert!(cancelled[0].is_string());
    assert!(down_env["data"]["still_held"].is_array());

    let out = finished(&up)?;
    assert_code(&out, 1);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "cancelled");
    assert_eq!(env["exit_code"], 1);
    Ok(())
}

#[test]
fn a_run_that_cannot_be_followed_ends_dev_up_with_exit_1() -> TestResult {
    let world = world(NEVER)?;
    let up = world.start(Mode::Plain, None, &["dev", "up"])?;
    assert!(
        wait_for(WAIT, || up.stdout().contains("started")),
        "{}",
        up.stdout()
    );

    for record in dev_run_files(&world) {
        fs::remove_file(record)?;
    }

    let out = finished(&up)?;
    assert_code(&out, 1);
    let stderr = text(&out.stderr);
    assert!(stderr.starts_with("timeshare: dev run "), "{stderr}");
    assert!(stderr.contains("has no record any more"), "{stderr}");
    Ok(())
}

#[test]
fn dev_down_prints_a_line_for_each_service() -> TestResult {
    let world = world(FAST)?;
    assert_code(&world.run(None, &["dev", "up"])?, 0);

    let out = world.run(None, &["dev", "down"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "api  stopped\n");
    Ok(())
}

#[test]
fn dev_down_json_keeps_its_shape() -> TestResult {
    let world = world(FAST)?;
    assert_code(&world.run(None, &["dev", "up"])?, 0);

    let out = world.run(None, &["--json", "dev", "down"])?;

    assert_code(&out, 0);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["data"]["stopped"][0]["service"], "api");
    assert!(env["data"]["kept"].is_array());
    assert!(env["data"]["warnings"].is_array());
    Ok(())
}

/// A world whose `api` runs and lingers: `dev up`, then the human leaves it.
fn lingering_api() -> TestResult<Detached> {
    let world = world(LINGER)?;
    assert_code(&world.run(None, &["dev", "up"])?, 0);
    assert_code(&world.run(None, &["leave", "api"])?, 0);
    Ok(world)
}

/// Whether every instance of `world` is gone within `WAIT`.
#[track_caller]
fn all_gone(world: &Detached) -> TestResult<bool> {
    try_wait_for(WAIT, || Ok(world.instances()?.is_empty()))
}

#[test]
fn stop_linger_stops_what_leave_left() -> TestResult {
    let world = lingering_api()?;

    let out = world.run(None, &["stop", "--linger"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "api  stopped\n");
    assert!(all_gone(&world)?, "{:?}", world.instances()?);
    Ok(())
}

#[test]
fn stop_linger_with_nothing_lingering_says_so() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(None, &["stop", "--linger"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "nothing to stop\n");
    Ok(())
}

#[test]
fn stop_linger_refused_in_agent_session_exit_16() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(Some("sess-ab12"), &["stop", "--linger"])?;
    assert_code(&out, 16);
    assert!(
        text(&out.stderr).contains("timeshare stop <service>"),
        "{}",
        support::show(&out)
    );

    let out = world.run(Some("sess-ab12"), &["--json", "stop", "--linger"])?;
    assert_refusal_envelope(&out, "timeshare stop <service>")?;
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn stop_every_without_a_terminal_needs_yes() -> TestResult {
    let world = world(FAST)?;
    assert_code(&world.run(None, &["dev", "up"])?, 0);

    let out = world.run(None, &["--json", "stop", "--every"])?;

    assert_code(&out, 22);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["code"], "needs_yes");
    let api = world.instances()?;
    assert_eq!(api.len(), 1, "{api:?}");
    assert!(!api[0].state.is_leaving(), "{api:?}");
    Ok(())
}

#[test]
fn stop_every_with_nothing_running_asks_nothing() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(None, &["stop", "--every"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "nothing to stop\n");
    Ok(())
}

#[test]
fn stop_every_yes_stops_held_instances() -> TestResult {
    let world = world(FAST)?;
    assert_code(&world.run(None, &["dev", "up"])?, 0);

    let out = world.run(None, &["stop", "--every", "-y"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "api  stopped\n");
    assert!(all_gone(&world)?, "{:?}", world.instances()?);
    Ok(())
}

/// `stop --every` on a terminal, after `dev up`: it asks, shows what it would stop, and
/// gets `answer`. Returns the pty once the command has ended with exit 0.
fn stop_every_answered(world: &Detached, answer: &[u8]) -> TestResult<Pty> {
    assert_code(&world.run(None, &["dev", "up"])?, 0);
    let pty = Pty::start(world, &["stop", "--every"], &[])?;
    pty.wait_text("Continue? [y/N]")?;
    let screen = pty.screen();
    assert!(screen.contains("stop api (demo"), "{screen}");
    assert!(screen.contains("  held by you"), "{screen}");
    pty.send(answer)?;
    assert_eq!(pty.exit_code(WAIT)?, 0, "{}", pty.screen());
    Ok(pty)
}

#[test]
fn stop_every_answered_no_on_a_terminal_stops_nothing() -> TestResult {
    let world = world(FAST)?;

    let pty = stop_every_answered(&world, b"n\r")?;

    pty.wait_text("Nothing stopped")?;
    let api = world.instances()?;
    assert_eq!(api.len(), 1, "{api:?}");
    assert!(!api[0].state.is_leaving(), "{api:?}");
    Ok(())
}

#[test]
fn stop_every_answered_yes_on_a_terminal_stops_it() -> TestResult {
    let world = world(FAST)?;

    let pty = stop_every_answered(&world, b"y\r")?;

    pty.wait_text("api  stopped")?;
    assert!(all_gone(&world)?, "{:?}", world.instances()?);
    Ok(())
}

#[test]
fn stop_every_owned_stops_only_what_the_human_started() -> TestResult {
    let world = world(TWO)?;
    let agent = world.run(Some("sess-ab12"), &["up", "api"])?;
    assert_code(&agent, 0);
    assert_code(&world.run(None, &["dev", "up"])?, 0);
    assert_eq!(world.instances()?.len(), 2, "{:?}", world.instances()?);

    let out = world.run(None, &["stop", "--every", "--owned", "-y"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "web  stopped\n");
    let left = || -> TestResult<bool> {
        let instances = world.instances()?;
        Ok(instances.len() == 1 && instances[0].key.service.0 == "api")
    };
    assert!(try_wait_for(WAIT, left)?, "{:?}", world.instances()?);
    Ok(())
}

#[test]
fn stop_linger_json_has_the_dev_down_shape() -> TestResult {
    let world = lingering_api()?;

    let out = world.run(None, &["--json", "stop", "--linger"])?;

    assert_code(&out, 0);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["data"]["stopped"][0]["service"], "api");
    assert!(env["data"]["kept"].is_array());
    assert!(env["data"]["warnings"].is_array());
    Ok(())
}

#[test]
fn dev_up_honors_the_as_label() -> TestResult {
    let world = world(FAST)?;

    let out = world.run(None, &["--as", "bob", "dev", "up"])?;

    assert_code(&out, 0);
    let files = dev_run_files(&world);
    assert_eq!(files.len(), 1, "{files:?}");
    let file = fs::read_to_string(&files[0])?;
    let record: Value = serde_json::from_str(&file)?;
    assert_eq!(record["value"]["label"], "bob", "{file}");
    Ok(())
}
