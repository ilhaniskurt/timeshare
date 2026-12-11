//! Telemetry facts of the edges (CLI, hook), run as the real binary.

mod support;

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;
use timeshare_app::testing::TestResult;

const CONFIG: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sleep", "600"]
guard = ["scripts/dev.sh"]
"#;

/// A state dir, a git repo with a `timeshare.toml`, and a temp HOME.
struct World {
    state: TempDir,
    repo: TempDir,
    home: TempDir,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        Ok(Self {
            state: TempDir::new()?,
            repo: support::git_repo(|repo| Ok(fs::write(repo.join("timeshare.toml"), CONFIG)?))?,
            home: TempDir::new()?,
        })
    }

    fn command(&self, dir: &Path, telemetry: Option<&str>) -> Command {
        let mut cmd = support::timeshare(
            self.home.path(),
            self.state.path(),
            dir,
            &support::host_path(),
        );
        if let Some(v) = telemetry {
            cmd.env("TIMESHARE_TELEMETRY", v);
        }
        cmd
    }

    #[track_caller]
    fn cli(&self, args: &[&str], telemetry: Option<&str>) -> TestResult<Output> {
        Ok(self
            .command(self.repo.path(), telemetry)
            .args(args)
            .output()?)
    }

    /// Runs `__hook` with `input` on stdin.
    #[track_caller]
    fn hook(&self, input: &Value, telemetry: Option<&str>) -> TestResult<Output> {
        let mut cmd = self.command(self.repo.path(), telemetry);
        cmd.arg("__hook")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        child
            .stdin
            .take()
            .ok_or("the child has no stdin pipe")?
            .write_all(input.to_string().as_bytes())?;
        Ok(child.wait_with_output()?)
    }

    fn telemetry_dir(&self) -> PathBuf {
        self.state.path().join("telemetry")
    }

    /// The sum of the global counter `name` over every day file.
    #[track_caller]
    fn counter(&self, name: &str) -> TestResult<u64> {
        let Ok(days) = fs::read_dir(self.telemetry_dir().join("days")) else {
            return Ok(0);
        };
        let mut sum = 0;
        for entry in days {
            let text = fs::read_to_string(entry?.path())?;
            let file: Value = serde_json::from_str(&text)?;
            sum += file["value"]["global"]["counters"][name]
                .as_u64()
                .unwrap_or(0);
        }
        Ok(sum)
    }
}

#[track_caller]
fn session_start(world: &World) -> TestResult<Value> {
    Ok(json!({
        "session_id": "s1",
        "cwd": fs::canonicalize(world.repo.path())?,
        "hook_event_name": "SessionStart",
        "source": "startup",
    }))
}

#[test]
fn cli_command_is_counted() -> TestResult {
    let world = World::new()?;
    let out = world.cli(&["ls"], None)?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(world.counter("cmd.human.cli.ls")?, 1);
    world.cli(&["ls"], None)?;
    assert_eq!(world.counter("cmd.human.cli.ls")?, 2);
    Ok(())
}

#[test]
fn a_human_command_counts_as_human() -> TestResult {
    let world = World::new()?;
    let out = world.cli(&["ls"], None)?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(world.counter("cmd.human.cli.ls")?, 1);
    assert_eq!(world.counter("cmd.agent.cli.ls")?, 0);
    assert_eq!(world.counter("cmd.cli.ls")?, 0);
    Ok(())
}

#[test]
fn an_agent_command_counts_as_agent() -> TestResult {
    let world = World::new()?;
    let out = world
        .command(world.repo.path(), None)
        .env("CLAUDECODE", "1")
        .arg("ls")
        .output()?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(world.counter("cmd.agent.cli.ls")?, 1);
    assert_eq!(world.counter("cmd.human.cli.ls")?, 0);
    assert_eq!(world.counter("cmd.cli.ls")?, 0);
    Ok(())
}

#[test]
fn cli_error_is_counted() -> TestResult {
    let world = World::new()?;
    let out = world.cli(&["logs", "nope"], None)?;
    assert!(!out.status.success());
    assert_eq!(world.counter("cmd.human.cli.logs")?, 1);
    assert_eq!(world.counter("err.not_found")?, 1);
    Ok(())
}

#[test]
fn the_dev_run_starter_is_not_counted() -> TestResult {
    let world = World::new()?;
    let out = world.cli(&["__dev-up", "demo-0123abcd", "run-9"], None)?;
    assert_eq!(out.status.code(), Some(17), "{out:?}");
    assert!(!world.telemetry_dir().exists());
    Ok(())
}

#[test]
fn hook_session_start_counts_session() -> TestResult {
    let world = World::new()?;
    let out = world.hook(&session_start(&world)?, None)?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(world.counter("sessions.agent")?, 1);
    // The hook is not a command.
    assert_eq!(world.counter("cmd.agent.cli.__hook")?, 0);
    assert_eq!(world.counter("cmd.human.cli.__hook")?, 0);
    Ok(())
}

#[test]
fn hook_session_start_other_than_startup_counts_nothing() -> TestResult {
    let world = World::new()?;
    for source in ["resume", "clear", "compact"] {
        let mut input = session_start(&world)?;
        input["source"] = json!(source);
        let out = world.hook(&input, None)?;
        assert_eq!(out.status.code(), Some(0));
    }
    assert!(!world.telemetry_dir().exists());
    // A missing source counts like a startup.
    let mut input = session_start(&world)?;
    input
        .as_object_mut()
        .ok_or("the input is not an object")?
        .remove("source");
    world.hook(&input, None)?;
    assert_eq!(world.counter("sessions.agent")?, 1);
    Ok(())
}

#[test]
fn hook_guard_deny_is_counted() -> TestResult {
    let world = World::new()?;
    let input = json!({
        "session_id": "s1",
        "cwd": fs::canonicalize(world.repo.path())?,
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "sleep 600"},
    });
    let out = world.hook(&input, None)?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("\"permissionDecision\":\"deny\""), "{text}");
    assert_eq!(world.counter("guard.denied")?, 1);
    assert_eq!(world.counter("guard.denied.direct")?, 1);
    // A command the guard allows counts nothing more.
    let mut allowed = input;
    allowed["tool_input"] = json!({"command": "echo hi"});
    world.hook(&allowed, None)?;
    assert_eq!(world.counter("guard.denied")?, 1);
    Ok(())
}

#[test]
fn guard_denial_records_shape_and_subagent() -> TestResult {
    let world = World::new()?;
    let input = |command: &str, agent: Option<&str>| -> TestResult<Value> {
        let mut input = json!({
            "session_id": "s1",
            "cwd": fs::canonicalize(world.repo.path())?,
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": command},
        });
        if let Some(agent) = agent {
            input["agent_id"] = json!(agent);
        }
        Ok(input)
    };

    world.hook(&input("./scripts/dev.sh", None)?, None)?;
    assert_eq!(world.counter("guard.denied")?, 1);
    assert_eq!(world.counter("guard.denied.script")?, 1);
    assert_eq!(world.counter("guard.denied.direct")?, 0);
    assert_eq!(world.counter("guard.denied.subagent")?, 0);

    let out = world.hook(&input("./scripts/dev.sh", Some("agent-1"))?, None)?;
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("\"permissionDecision\":\"deny\""),
        "{out:?}"
    );
    assert_eq!(world.counter("guard.denied")?, 2);
    assert_eq!(world.counter("guard.denied.script")?, 2);
    assert_eq!(world.counter("guard.denied.subagent")?, 1);

    world.hook(&input("sleep 600", Some("agent-1"))?, None)?;
    assert_eq!(world.counter("guard.denied")?, 3);
    assert_eq!(world.counter("guard.denied.direct")?, 1);
    assert_eq!(world.counter("guard.denied.subagent")?, 2);
    Ok(())
}

#[test]
fn post_tool_use_counts_up_in_a_subagent() -> TestResult {
    counts_up_in_a_subagent("PostToolUse")
}

/// A failed `up` (an MCP error result, a Bash exit code other than 0) comes as this event.
#[test]
fn post_tool_use_failure_counts_up_in_a_subagent() -> TestResult {
    counts_up_in_a_subagent("PostToolUseFailure")
}

#[track_caller]
fn counts_up_in_a_subagent(event: &str) -> TestResult {
    let world = World::new()?;
    let hook = |cwd: &Path, tool: &str, command: Option<&str>, agent: Option<&str>| {
        let mut input = json!({
            "session_id": "s1",
            "cwd": cwd,
            "hook_event_name": event,
            "tool_name": tool,
            "tool_input": command.map_or_else(|| json!({}), |c| json!({"command": c})),
        });
        if let Some(agent) = agent {
            input["agent_id"] = json!(agent);
        }
        world.hook(&input, None)
    };
    let repo = fs::canonicalize(world.repo.path())?;
    let counts = [
        (repo.as_path(), "mcp__plugin_timeshare_timeshare__up", None),
        (repo.as_path(), "Bash", Some("timeshare up web --json")),
        (repo.as_path(), "Bash", Some("cd x && timeshare up api")),
        // Counted whatever the directory.
        (world.home.path(), "Bash", Some("timeshare up web")),
    ];
    for (n, (cwd, tool, command)) in counts.into_iter().enumerate() {
        let out = hook(cwd, tool, command, Some("agent-1"))?;
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.stdout, b"", "the hook prints nothing: {out:?}");
        assert_eq!(world.counter("up.calls.subagent")?, n as u64 + 1, "{tool}");
    }

    let none = [
        (
            repo.as_path(),
            "mcp__plugin_timeshare_timeshare__up",
            None,
            None,
        ),
        (repo.as_path(), "Bash", Some("timeshare up web"), None),
        (
            repo.as_path(),
            "Bash",
            Some("timeshare ls"),
            Some("agent-1"),
        ),
        (
            repo.as_path(),
            "Bash",
            Some("echo timeshare up"),
            Some("agent-1"),
        ),
        (repo.as_path(), "mcp__other__up", None, Some("agent-1")),
        (
            repo.as_path(),
            "mcp__plugin_timeshare_timeshare__ls",
            None,
            Some("agent-1"),
        ),
    ];
    for (cwd, tool, command, agent) in none {
        hook(cwd, tool, command, agent)?;
        assert_eq!(world.counter("up.calls.subagent")?, 4, "{tool} {command:?}");
    }
    Ok(())
}

#[test]
fn hook_post_tool_use_writes_nothing() -> TestResult {
    let world = World::new()?;
    let input = json!({
        "session_id": "s1",
        "cwd": fs::canonicalize(world.repo.path())?,
        "hook_event_name": "PostToolUse",
    });
    let out = world.hook(&input, None)?;
    assert_eq!(out.status.code(), Some(0));
    assert!(!world.telemetry_dir().exists());
    Ok(())
}

#[test]
fn telemetry_off_writes_no_files() -> TestResult {
    let world = World::new()?;
    assert!(world.cli(&["ls"], Some("0"))?.status.success());
    let out = world.hook(&session_start(&world)?, Some("0"))?;
    assert_eq!(out.status.code(), Some(0));
    assert!(!world.telemetry_dir().exists());
    Ok(())
}
