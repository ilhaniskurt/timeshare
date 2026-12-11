//! `leave --now` and the lingering list of `leave`, against real `python3 -m http.server`
//! processes.

mod support;

use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use support::detached::Detached;
use support::{alive, show, try_wait_for, wait_for};
use timeshare_app::testing::TestResult;
use timeshare_domain::instance::Instance;

/// No `linger` key: an instance that an agent starts gets the agent default of two minutes.
const CONFIG: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
"#;

const WAIT: Duration = Duration::from_secs(20);

struct World {
    inner: Detached,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        Ok(Self {
            inner: Detached::new(CONFIG, &["http.server"])?,
        })
    }

    /// Runs the binary as agent `session` and expects exit 0; returns stdout.
    #[track_caller]
    fn ok(&self, session: &str, args: &[&str]) -> TestResult<String> {
        let out = self.inner.run(Some(session), args)?;
        assert_eq!(out.status.code(), Some(0), "{args:?}\n{}", show(&out));
        Ok(String::from_utf8(out.stdout)?)
    }

    /// The `data` of a `--json` call.
    #[track_caller]
    fn data(&self, session: &str, args: &[&str]) -> TestResult<Value> {
        let mut words = vec!["--json"];
        words.extend_from_slice(args);
        let envelope: Value = serde_json::from_str(&self.ok(session, &words)?)?;
        Ok(envelope["data"].clone())
    }

    #[track_caller]
    fn api(&self) -> TestResult<Instance> {
        let mut all = self.inner.instances()?;
        assert_eq!(all.len(), 1, "{all:?}");
        Ok(all.remove(0))
    }

    /// Waits until the instance file is gone.
    #[track_caller]
    fn gone(&self) -> TestResult<bool> {
        try_wait_for(WAIT, || Ok(self.inner.instances()?.is_empty()))
    }
}

fn child_pid(inst: &Instance) -> TestResult<u32> {
    Ok(inst.child.as_ref().ok_or("a child is recorded")?.pid)
}

fn millis_now() -> TestResult<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

#[test]
fn leave_now_stops_the_instance_and_prints_one_stopping_line() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    let pid = child_pid(&api)?;

    let out = world.ok("sess-ab12", &["leave", "api", "--now"])?;

    assert_eq!(out, format!("left {0}\nstopping {0}\n", api.id.0));
    assert!(world.gone()?, "the instance file is deleted");
    assert!(wait_for(WAIT, || !alive(pid)), "the child is gone");
    Ok(())
}

#[test]
fn leave_now_json_has_left_stopped_kept_and_lingering() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let id = world.api()?.id.0;

    let data = world.data("sess-ab12", &["leave", "api", "--now"])?;

    assert_eq!(data["left"], serde_json::json!([id]));
    assert_eq!(data["stopped"], serde_json::json!([id]));
    assert_eq!(data["kept"], serde_json::json!([]));
    assert_eq!(data["lingering"], serde_json::json!([]));
    assert!(world.gone()?);
    Ok(())
}

#[test]
fn leave_now_keeps_an_instance_that_another_session_holds() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    world.ok("sess-cd34", &["up", "api"])?;
    let api = world.api()?;
    let pid = child_pid(&api)?;

    let plain = world.ok("sess-cd34", &["leave", "api", "--now"])?;
    assert_eq!(plain, format!("left {}\n", api.id.0), "no stopping line");

    world.ok("sess-cd34", &["up", "api"])?;
    let data = world.data("sess-cd34", &["leave", "api", "--now"])?;
    assert_eq!(data["stopped"], serde_json::json!([]));
    assert_eq!(data["lingering"], serde_json::json!([]));
    let kept = &data["kept"][0];
    assert_eq!(kept["instance"], api.id.0.as_str(), "{data}");
    assert!(
        kept.get("reason").is_none(),
        "a live holder is no reason: {data}"
    );
    let holders = kept["holders"].as_array().ok_or("no holders list")?;
    assert_eq!(holders.len(), 1, "{data}");
    assert!(
        holders[0].as_str().is_some_and(|h| h.contains("ab12")),
        "{data}"
    );
    assert!(alive(pid), "the other holder keeps the process");
    Ok(())
}

#[test]
fn leave_without_now_lists_what_lingers_with_port_and_end() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    let before = millis_now()?;

    let data = world.data("sess-ab12", &["leave", "api"])?;

    assert_eq!(data["left"], serde_json::json!([api.id.0]));
    assert_eq!(data["stopped"], serde_json::json!([]));
    assert_eq!(data["kept"], serde_json::json!([]));
    let lingering = &data["lingering"][0];
    assert_eq!(lingering["instance"], api.id.0.as_str(), "{data}");
    assert_eq!(lingering["port"], api.port, "{data}");
    let until = lingering["until"].as_u64().ok_or("until is not a number")?;
    // The agent default is two minutes.
    assert!(until >= before + 100_000, "{until} {before}");
    assert!(until <= millis_now()? + 125_000, "{until}");
    // The plain text is what it was.
    world.ok("sess-ab12", &["up", "api"])?;
    assert_eq!(
        world.ok("sess-ab12", &["leave", "api"])?,
        format!("left {}\n", api.id.0)
    );
    Ok(())
}

#[test]
fn leave_all_now_stops_every_instance_the_call_left() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let id = world.api()?.id.0;

    let data = world.data("sess-ab12", &["leave", "--all", "--now"])?;

    assert_eq!(data["stopped"], serde_json::json!([id]));
    assert!(world.gone()?);
    Ok(())
}

#[test]
fn leave_now_leaves_an_instance_alone_that_the_caller_did_not_hold() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    world.ok("sess-ab12", &["leave", "api"])?;
    let api = world.api()?;
    let pid = child_pid(&api)?;

    // `sess-cd34` holds nothing: it has nothing to leave, so it stops nothing.
    let data = world.data("sess-cd34", &["leave", "--all", "--now"])?;

    assert_eq!(data["left"], serde_json::json!([]));
    assert_eq!(data["stopped"], serde_json::json!([]));
    assert!(alive(pid), "the lingering instance runs on");
    Ok(())
}

#[test]
fn the_variant_help_of_leave_and_note_does_not_claim_one_instance() -> TestResult {
    let world = World::new()?;
    for command in ["leave", "note"] {
        let out = world.inner.run(None, &[command, "--help"])?;
        let help = String::from_utf8(out.stdout)?;
        assert!(help.contains("--variant"), "{command}: {help}");
        assert!(
            !help.contains("the instance you hold"),
            "{command} acts on every instance, not the one you hold: {help}"
        );
    }
    let out = world.inner.run(None, &["leave", "--help"])?;
    assert!(String::from_utf8(out.stdout)?.contains("--now"));
    // `stop` keeps its text: it picks one instance.
    let out = world.inner.run(None, &["stop", "--help"])?;
    assert!(String::from_utf8(out.stdout)?.contains("the instance you hold"));
    Ok(())
}
