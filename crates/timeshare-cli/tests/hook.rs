//! `timeshare __hook`, run as the real binary with a clean environment.
//!
//! These tests run under Claude Code too, where Hook-mode anchoring would bind every
//! simulated session to the outer `claude` process. So each simulated session has its
//! own `sleep` process as its anchor, passed as `CLAUDE_PID` with the debug-build opt-in.

mod support;

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use support::KillOnDrop;
use tempfile::TempDir;
use timeshare_app::ports::events::EventLog;
use timeshare_app::ports::process::ProcessIdentityProbe;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::claim::Claim;
use timeshare_domain::event::{EventKind, NewEvent};
use timeshare_domain::fingerprint::{Fingerprint, ReloadMode};
use timeshare_domain::ids::{InstanceKey, ProjectId, ServiceName, SessionId};
use timeshare_domain::instance::Instance;
use timeshare_domain::session::{Activity, Session, SessionKey};
use timeshare_domain::time::Timestamp;
use timeshare_infra::{JsonStateStore, JsonlEventLog};
use timeshare_platform_linux::identity::LinuxIdentityProbe;

const CONFIG: &str = r#"name = "demo"

[services.api]
runtime = "dotnet"
project = "src/Api/Api.csproj"
"#;

const LAUNCH: &str = "dotnet run --project src/Api/Api.csproj";
/// The `PreToolUse` answer that denies `LAUNCH`, for a config with no variant.
fn deny() -> String {
    deny_with(
        "This project has no variant in timeshare.toml; a new name with env makes one: \
`timeshare up api --variant <new-name> --env KEY=VALUE`.",
    )
}

/// The answer with `variants` as the text under the variants bullet. The reason is spec 7.3: one
/// JSON string whose `\n` are line breaks.
fn deny_with(variants: &str) -> String {
    let reason = format!(
        "api is a dev service of this project. timeshare runs it for all sessions, so do not \
start it directly, through a wrapper script, with npx, or from the build output.\n\
- To use it: MCP tool `up` with services [\"api\"], or `timeshare up api`. It returns the URL.\n\
- For a separate instance with other settings (for example a test database):\n  \
{variants}\n\
- If neither does what you need, stop and report that to the user or to the agent that gave \
you this task. Do not start the service a different way."
    );
    format!(
        "{}\n",
        json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }})
    )
}

/// One simulated Claude Code session: its id and its anchor.
struct Sess {
    id: String,
    anchor: KillOnDrop,
}

impl Sess {
    #[track_caller]
    fn new(id: &str) -> TestResult<Self> {
        Ok(Self {
            id: id.into(),
            anchor: KillOnDrop::sleeper()?,
        })
    }
}

/// One hook call: its event, the `cwd` of its input, and the extra input fields.
struct Call<'a> {
    event: &'a str,
    cwd: &'a Path,
    extra: &'a Value,
}

/// A state dir, a git repo with `config` (when given), and a dir outside any project.
struct World {
    state: TempDir,
    repo: TempDir,
    home: TempDir,
    outside: TempDir,
    /// `TIMESHARE_IDLE_PARK_MS` for every hook run, when set.
    idle_park_ms: Option<u64>,
}

impl World {
    #[track_caller]
    fn new(config: Option<&str>) -> TestResult<Self> {
        let fill = |repo: &Path| {
            fs::create_dir_all(repo.join("src/Api"))?;
            fs::write(repo.join("src/Api/Api.csproj"), "<Project />\n")?;
            if let Some(config) = config {
                fs::write(repo.join("timeshare.toml"), config)?;
            }
            Ok(())
        };
        Ok(Self {
            state: TempDir::new()?,
            repo: support::git_repo(fill)?,
            home: TempDir::new()?,
            outside: TempDir::new()?,
            idle_park_ms: None,
        })
    }

    #[track_caller]
    fn root(&self) -> TestResult<PathBuf> {
        Ok(fs::canonicalize(self.repo.path())?)
    }

    fn store(&self) -> JsonStateStore {
        JsonStateStore::new(self.state.path().to_path_buf())
    }

    fn command(&self, exe: &Path, sess: &Sess) -> Command {
        let mut cmd = support::launch(
            exe,
            self.home.path(),
            self.state.path(),
            self.outside.path(),
            &support::host_path(),
        );
        cmd.arg("__hook")
            .env("CLAUDE_PID", sess.anchor.pid().to_string())
            .env("CLAUDECODE", "1")
            .env("TIMESHARE_TEST_ACCEPT_CLAUDE_PID", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ms) = self.idle_park_ms {
            cmd.env("TIMESHARE_IDLE_PARK_MS", ms.to_string());
        }
        cmd
    }

    /// The hook with `stdin` as its input.
    #[track_caller]
    fn raw(&self, sess: &Sess, stdin: &str) -> TestResult<Output> {
        run_with(self.command(&bin(), sess), stdin)
    }

    /// The hook for `event` in `cwd`, with the extra input fields of `extra`.
    #[track_caller]
    fn hook(&self, sess: &Sess, event: &str, cwd: &Path, extra: &Value) -> TestResult<Output> {
        self.hook_from(sess, &Call { event, cwd, extra }, self.outside.path())
    }

    /// [`World::hook`] with the process started in `dir`.
    #[track_caller]
    fn hook_from(&self, sess: &Sess, call: &Call<'_>, dir: &Path) -> TestResult<Output> {
        let event = call.event;
        let mut input = json!({
            "session_id": sess.id,
            "transcript_path": "/tmp/t.jsonl",
            "cwd": call.cwd,
            "hook_event_name": event,
        });
        let extra = call.extra.as_object();
        for (k, v) in extra.ok_or("the extra fields are not an object")? {
            input[k] = v.clone();
        }
        let mut cmd = self.command(&bin(), sess);
        cmd.current_dir(dir);
        let out = run_with(cmd, &input.to_string())?;
        assert_eq!(out.status.code(), Some(0), "{event}: {}", stderr(&out));
        assert_eq!(stderr(&out), "", "{event}");
        Ok(out)
    }

    /// The hook in the repo; returns its stdout.
    #[track_caller]
    fn hook_here(&self, sess: &Sess, event: &str, extra: &Value) -> TestResult<String> {
        stdout(&self.hook(sess, event, &self.root()?, extra)?)
    }

    #[track_caller]
    fn bash(&self, sess: &Sess, command: &str) -> TestResult<String> {
        self.hook_here(
            sess,
            "PreToolUse",
            &json!({"tool_name": "Bash", "tool_input": {"command": command}}),
        )
    }

    /// Runs `SessionStart` for `sess` in the repo and returns its stored session.
    #[track_caller]
    fn start(&self, sess: &Sess) -> TestResult<Session> {
        self.hook_here(sess, "SessionStart", &json!({"source": "startup"}))?;
        self.session(sess)
    }

    #[track_caller]
    fn session(&self, sess: &Sess) -> TestResult<Session> {
        let all = self.store().sessions()?;
        Ok(all
            .into_iter()
            .find(|s| s.session_id == SessionId(sess.id.clone()))
            .ok_or_else(|| format!("no session {}", sess.id))?)
    }

    /// Writes a Ready `api` instance supervised by `supervisor`, held by `holders`.
    #[track_caller]
    fn put_api(&self, supervisor: &KillOnDrop, holders: &[SessionKey]) -> TestResult<Instance> {
        let root = self.root()?;
        let project = ProjectId::derive("demo", &fs::canonicalize(root.join(".git"))?);
        let key = InstanceKey {
            project,
            service: ServiceName("api".into()),
            checkout: root,
            ordinal: 0,
            variant: None,
        };
        let id = key.id();
        let fp = Fingerprint {
            full: "f".into(),
            groups: BTreeMap::from([("other".to_owned(), "f".to_owned())]),
        };
        let inst = Instance {
            port: 20500,
            url: "http://localhost:20500".into(),
            fingerprint_at_start: fp,
            reload: ReloadMode::NoReload,
            log_path: self.state.path().join("logs").join(format!("{}.log", id.0)),
            supervisor: LinuxIdentityProbe::new().current(supervisor.pid()),
            holders: holders
                .iter()
                .map(|k| Claim {
                    session: k.clone(),
                    since: Timestamp(1),
                    note: None,
                    mismatch: None,
                    event_cursor: 0,
                    rss_at_join: None,
                })
                .collect(),
            ..testing::instance(key, Timestamp(1))
        };
        assert!(inst.supervisor.is_some());
        self.store().put_instance(&inst)?;
        Ok(inst)
    }

    /// Appends an event on `inst` by another session.
    #[track_caller]
    fn put_event(&self, inst: &Instance, kind: EventKind) -> TestResult {
        JsonlEventLog::new(self.state.path().to_path_buf()).append(NewEvent {
            at: Timestamp(2),
            project: inst.key.project.clone(),
            instance: inst.id.clone(),
            service: inst.key.service.clone(),
            actor: Some((
                SessionKey::Id(SessionId("s-other".into())),
                "s-other".into(),
            )),
            kind,
        })?;
        Ok(())
    }

    fn error_log(&self) -> PathBuf {
        self.state.path().join("hook-errors.log")
    }
}

fn bin() -> PathBuf {
    PathBuf::from(support::BIN)
}

#[track_caller]
fn run_with(mut cmd: Command, stdin: &str) -> TestResult<Output> {
    let mut child = cmd.spawn()?;
    let mut pipe = child.stdin.take().ok_or("the child has no stdin pipe")?;
    // A hook that exits before it reads stdin (a bad flag) closes the pipe first.
    support::written_or_closed(pipe.write_all(stdin.as_bytes()))?;
    drop(pipe);
    Ok(child.wait_with_output()?)
}

#[track_caller]
fn stdout(out: &Output) -> TestResult<String> {
    Ok(String::from_utf8(out.stdout.clone())?)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The additionalContext of a hook's JSON output, after checking its event name.
#[track_caller]
fn context_of(out: &str, event: &str) -> TestResult<String> {
    let v: Value = serde_json::from_str(out).map_err(|e| format!("not JSON ({e}): {out}"))?;
    let spec = &v["hookSpecificOutput"];
    assert_eq!(spec["hookEventName"], event, "{out}");
    assert_eq!(
        v.as_object().ok_or("the output is not an object")?.len(),
        1,
        "{out}"
    );
    let context = spec["additionalContext"].as_str();
    Ok(context
        .ok_or("additionalContext is not a string")?
        .to_owned())
}

/// Every event, in a place where it does nothing.
fn every_event(command: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("SessionStart", json!({"source": "startup"})),
        ("UserPromptSubmit", json!({"prompt": "hi"})),
        (
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": command}}),
        ),
        (
            "PostToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": command}}),
        ),
        (
            "PostToolUseFailure",
            json!({"tool_name": "Bash", "tool_input": {"command": command}, "error": "Exit code 1"}),
        ),
        ("Stop", json!({})),
        ("SessionEnd", json!({"reason": "other"})),
        (
            "SubagentStart",
            json!({"agent_id": "a1", "agent_type": "general-purpose"}),
        ),
    ]
}

#[test]
fn hook_with_broken_config_is_silent() -> TestResult {
    let world = World::new(Some("name = [broken\n"))?;
    let sess = Sess::new("s-1")?;
    for (event, extra) in every_event(LAUNCH) {
        assert_eq!(world.hook_here(&sess, event, &extra)?, "", "{event}");
    }
    Ok(())
}

#[test]
fn hook_outside_project_is_silent() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    // The process runs in the repo here, so an empty or relative cwd must not fall back
    // to it.
    let rel = Path::new("src");
    for cwd in [world.outside.path(), Path::new(""), rel] {
        for (event, extra) in every_event(LAUNCH) {
            let call = Call {
                event,
                cwd,
                extra: &extra,
            };
            let out = world.hook_from(&sess, &call, world.repo.path())?;
            assert_eq!(stdout(&out)?, "", "{event} in {cwd:?}");
        }
    }
    assert_eq!(world.store().sessions()?, vec![]);
    assert!(!world.error_log().exists());
    Ok(())
}

#[test]
fn pretooluse_denies_service_launch_json_exact() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    assert_eq!(world.bash(&sess, LAUNCH)?, deny());
    assert_eq!(world.bash(&sess, "cd src/Api && dotnet watch")?, deny());
    Ok(())
}

#[test]
fn pretooluse_denial_has_real_line_breaks_and_the_variants_of_the_config() -> TestResult {
    let config = format!(
        "{CONFIG}\n[variants.testdb]\n\n[variants.testdb.services.api.env]\nDB = \"test\"\n"
    );
    let world = World::new(Some(&config))?;
    let sess = Sess::new("s-1")?;

    let out = world.bash(&sess, LAUNCH)?;

    assert_eq!(
        out,
        deny_with(
            "`timeshare up api --variant <name>`. Variants here: testdb. Other env: add \
`--env KEY=VALUE` (a new name makes an ad hoc variant).",
        )
    );
    let answer: Value = serde_json::from_str(&out)?;
    let reason = answer["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .ok_or("the reason is not a string")?;
    assert_eq!(reason.lines().count(), 5, "{reason}");
    assert!(
        !out.trim_end().contains('\n'),
        "the answer is one line of JSON"
    );
    Ok(())
}

#[test]
fn pretooluse_allows_dotnet_build() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    world.start(&sess)?;
    world.hook_here(&sess, "Stop", &json!({}))?;
    assert!(matches!(
        world.session(&sess)?.activity,
        Activity::Idle { .. }
    ));

    assert_eq!(world.bash(&sess, "dotnet build")?, "");
    assert!(
        matches!(world.session(&sess)?.activity, Activity::Active { .. }),
        "an allowed command records activity"
    );
    let other_tool = json!({"tool_name": "Write", "tool_input": {"command": LAUNCH}});
    assert_eq!(world.hook_here(&sess, "PreToolUse", &other_tool)?, "");
    Ok(())
}

#[test]
fn revive_message_on_first_post_tool_use_after_park() -> TestResult {
    let mut world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, &[key])?;
    world.put_event(&inst, EventKind::Crashed { code: Some(1) })?;
    world.hook_here(&sess, "Stop", &json!({}))?;
    world.idle_park_ms = Some(1);
    std::thread::sleep(Duration::from_millis(20));
    let bash = json!({"tool_name": "Bash", "tool_input": {"command": "ls"}});

    let post = world.hook_here(&sess, "PostToolUse", &bash)?;

    let context = context_of(&post, "PostToolUse")?;
    let lines: Vec<&str> = context.lines().collect();
    assert_eq!(lines[0], "[timeshare] instance api revived", "{context}");
    assert!(lines.len() > 1, "the events follow: {context}");
    world.idle_park_ms = None;
    assert_eq!(
        world.hook_here(&sess, "PostToolUse", &bash)?,
        "",
        "only once"
    );
    Ok(())
}

#[test]
fn revive_message_survives_pre_then_post_tool_use() -> TestResult {
    let mut world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    world.put_api(&sup, &[key])?;
    world.hook_here(&sess, "Stop", &json!({}))?;
    world.idle_park_ms = Some(1);
    std::thread::sleep(Duration::from_millis(20));
    let bash = json!({"tool_name": "Bash", "tool_input": {"command": "ls"}});

    let pre = world.hook_here(&sess, "PreToolUse", &bash)?;
    let post = world.hook_here(&sess, "PostToolUse", &bash)?;

    assert_eq!(
        context_of(&pre, "PreToolUse")?,
        "[timeshare] instance api revived"
    );
    assert_eq!(post, "", "the revive text is shown once");
    Ok(())
}

#[test]
fn event_flag_overrides_hook_event_name() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let input = json!({
        "session_id": sess.id,
        "cwd": world.root()?,
        "hook_event_name": "Stop",
        "tool_name": "Bash",
        "tool_input": {"command": LAUNCH},
    });
    let mut cmd = world.command(&bin(), &sess);
    cmd.args(["--event", "PreToolUse"]);

    let out = run_with(cmd, &input.to_string())?;

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out)?, deny());
    Ok(())
}

#[test]
fn hook_with_unknown_flag_exits_0() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    for args in [&["--bogus"][..], &["--event"], &["extra", "words"]] {
        let mut cmd = world.command(&bin(), &sess);
        cmd.args(args);
        let out = run_with(cmd, "{}")?;
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!(stdout(&out)?, "", "{args:?}");
        assert_eq!(stderr(&out), "", "{args:?}");
    }
    let log = fs::read_to_string(world.error_log())?;
    assert_eq!(log.lines().count(), 3, "{log}");
    Ok(())
}

#[test]
fn posttooluse_emits_events_once() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, &[key])?;
    world.put_event(&inst, EventKind::Crashed { code: Some(1) })?;

    let post = || {
        world.hook_here(
            &sess,
            "PostToolUse",
            &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
        )
    };
    let context = context_of(&post()?, "PostToolUse")?;
    assert!(context.starts_with("[timeshare] "), "{context}");
    assert!(context.contains("api"), "{context}");
    assert_eq!(post()?, "", "the second call is silent");
    Ok(())
}

/// A failed tool call is the first activity after a crash as often as a good one.
#[test]
fn a_failed_tool_call_emits_the_events_in_its_own_event() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, &[key])?;
    world.put_event(&inst, EventKind::Crashed { code: Some(1) })?;

    let failed = || {
        world.hook_here(
            &sess,
            "PostToolUseFailure",
            &json!({"tool_name": "Bash", "tool_input": {"command": "false"}, "error": "Exit code 1"}),
        )
    };
    let context = context_of(&failed()?, "PostToolUseFailure")?;
    assert!(context.contains("api"), "{context}");
    assert_eq!(failed()?, "", "the second call is silent");
    Ok(())
}

#[test]
fn events_reach_a_session_whose_cwd_has_no_config() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, &[key])?;
    world.put_event(&inst, EventKind::Crashed { code: Some(1) })?;

    let outside = |event: &str| -> TestResult<String> {
        stdout(&world.hook(
            &sess,
            event,
            world.outside.path(),
            &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
        )?)
    };
    let context = context_of(&outside("UserPromptSubmit")?, "UserPromptSubmit")?;
    assert!(context.contains("api"), "{context}");
    assert_eq!(outside("PostToolUse")?, "", "seen once");

    // A caller without a session record gets nothing (and no record).
    let stranger = Sess::new("s-2")?;
    let out = world.hook(
        &stranger,
        "PostToolUse",
        world.outside.path(),
        &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    )?;
    assert_eq!(stdout(&out)?, "");
    assert_eq!(world.store().sessions()?.len(), 1);
    Ok(())
}

#[test]
fn session_end_clear_keeps_claims() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, std::slice::from_ref(&key))?;

    let out = world.hook_here(&sess, "SessionEnd", &json!({"reason": "clear"}))?;

    assert_eq!(out, "");
    let after = world
        .store()
        .instance(&inst.id)?
        .ok_or("the instance is stored")?;
    assert_eq!(after.holders, inst.holders);
    assert!(matches!(
        world.session(&sess)?.activity,
        Activity::Idle { .. }
    ));
    Ok(())
}

#[test]
fn session_start_context_json() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sup = KillOnDrop::sleeper()?;
    world.put_api(&sup, &[])?;
    let sess = Sess::new("s-1")?;

    let out = world.hook_here(&sess, "SessionStart", &json!({"source": "startup"}))?;

    let context = context_of(&out, "SessionStart")?;
    let lines: Vec<&str> = context.lines().collect();
    assert_eq!(
        lines[0],
        "[timeshare] This project's dev servers run through timeshare. Services: api."
    );
    assert_eq!(lines[5], "[timeshare] Shared dev servers for this project:");
    assert!(
        lines[6].starts_with("timeshare: api running at http://localhost:20500 "),
        "{context}"
    );
    assert_eq!(world.session(&sess)?.session_id, SessionId("s-1".into()));
    Ok(())
}

#[test]
fn subagent_start_prints_context_with_its_event_name() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sup = KillOnDrop::sleeper()?;
    world.put_api(&sup, &[])?;
    let sess = Sess::new("s-1")?;
    let extra = json!({"agent_id": "a1", "agent_type": "general-purpose"});

    let out = world.hook_here(&sess, "SubagentStart", &extra)?;

    let context = context_of(&out, "SubagentStart")?;
    let lines: Vec<&str> = context.lines().collect();
    assert_eq!(
        lines[0],
        "[timeshare] This project's dev servers run through timeshare. Services: api."
    );
    assert!(!context.contains("Tell each subagent"), "{context}");
    assert_eq!(lines[4], "[timeshare] Shared dev servers for this project:");
    assert!(
        lines[5].starts_with("timeshare: api running at http://localhost:20500 "),
        "{context}"
    );
    assert_eq!(world.store().sessions()?, vec![], "no session record");
    Ok(())
}

#[test]
fn session_start_in_an_idle_project_prints_context() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;

    let out = world.hook_here(&sess, "SessionStart", &json!({"source": "startup"}))?;

    let context = context_of(&out, "SessionStart")?;
    assert!(
        context.starts_with(
            "[timeshare] This project's dev servers run through timeshare. Services: api.\n"
        ),
        "{context}"
    );
    assert!(context.contains("`timeshare up <service>`"), "{context}");
    assert!(!context.contains("Shared dev servers"), "{context}");
    Ok(())
}

#[test]
fn hook_with_bad_json_is_silent() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    for input in ["{not json", "", "[1, 2]"] {
        let out = world.raw(&sess, input)?;
        assert_eq!(out.status.code(), Some(0), "{input:?}");
        assert_eq!(stdout(&out)?, "", "{input:?}");
        assert_eq!(stderr(&out), "", "{input:?}");
    }
    Ok(())
}

#[test]
fn stdin_over_8_mib_is_silent_and_logged() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let big = json!({
        "session_id": sess.id,
        "cwd": world.root()?,
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": LAUNCH},
        "pad": "x".repeat(8 * 1024 * 1024),
    })
    .to_string();
    let mut child = world.command(&bin(), &sess).spawn()?;
    let mut pipe = child.stdin.take().ok_or("the child has no stdin pipe")?;
    // The hook stops reading at the cap, so the rest of the write may fail.
    support::written_or_closed(pipe.write_all(big.as_bytes()))?;
    drop(pipe);
    let out = child.wait_with_output()?;

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out)?, "", "not denied");
    let log = fs::read_to_string(world.error_log())?;
    assert!(log.contains(" unknown bad hook input: "), "{log}");
    Ok(())
}

#[test]
fn hook_error_is_logged_to_hook_errors_log() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    // A file where the sessions dir should be: every session read fails.
    fs::write(world.state.path().join("sessions"), "")?;
    // A log over 1 MiB is emptied before the line is added.
    fs::write(world.error_log(), "x".repeat(1024 * 1024 + 1))?;

    let out = world.hook_here(
        &sess,
        "PostToolUse",
        &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    )?;

    assert_eq!(out, "");
    let log = fs::read_to_string(world.error_log())?;
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.ends_with('\n'), "{log}");
    let mut words = log.split_whitespace();
    let time = words.next().ok_or("the log line has no time")?;
    assert!(humantime::parse_rfc3339(time).is_ok(), "{log}");
    assert_eq!(words.next(), Some("PostToolUse"), "{log}");
    assert!(words.next().is_some(), "the error text: {log}");

    world.raw(&sess, "{not json")?;
    let log = fs::read_to_string(world.error_log())?;
    assert_eq!(log.lines().count(), 2, "{log}");
    Ok(())
}

#[test]
fn post_tool_use_stores_cwd() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    assert_eq!(world.start(&sess)?.cwd, Some(world.root()?));

    world.hook(&sess, "PostToolUse", world.outside.path(), &json!({}))?;

    let stored = world.session(&sess)?;
    assert_eq!(stored.cwd.as_deref(), Some(world.outside.path()));
    assert_eq!(stored.working_dir(), Some(world.outside.path()));
    Ok(())
}

#[test]
fn session_start_without_a_config_starts_the_dir_over() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let outside = world.outside.path();
    let startup = json!({"source": "startup"});

    world.hook(&sess, "SessionStart", outside, &startup)?;
    assert_eq!(
        world.store().sessions()?,
        Vec::<Session>::new(),
        "an unknown session is not created"
    );

    world.start(&sess)?;
    for _ in 0..2 {
        let mut stored = world.session(&sess)?;
        stored.work_dir = Some(world.root()?);
        world.store().put_session(&stored)?;

        world.hook(&sess, "SessionStart", outside, &startup)?;

        let after = world.session(&sess)?;
        assert_eq!(after.work_dir, None);
        assert_eq!(after.cwd.as_deref(), Some(outside));
    }
    Ok(())
}

#[test]
fn guard_deny_does_not_record_activity() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, &[key])?;
    world.put_event(&inst, EventKind::Crashed { code: Some(1) })?;
    world.hook_here(&sess, "Stop", &json!({}))?;
    let idle = world.session(&sess)?;
    assert!(matches!(idle.activity, Activity::Idle { .. }));

    assert_eq!(world.bash(&sess, LAUNCH)?, deny());

    assert_eq!(world.session(&sess)?, idle, "no activity recorded");
    let after = world
        .store()
        .instance(&inst.id)?
        .ok_or("the instance is stored")?;
    assert_eq!(after.holders[0].event_cursor, 0, "no events read");
    Ok(())
}

#[test]
fn additional_context_is_capped_at_2000_chars_on_char_boundary() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let key = world.start(&sess)?.key;
    let sup = KillOnDrop::sleeper()?;
    let inst = world.put_api(&sup, &[key])?;
    world.put_event(
        &inst,
        EventKind::NoteChanged {
            note: Some("日".repeat(3000)),
        },
    )?;

    let out = world.hook_here(
        &sess,
        "PostToolUse",
        &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    )?;

    let context = context_of(&out, "PostToolUse")?;
    assert_eq!(context.chars().count(), 2000, "{context}");
    assert!(context.ends_with("日…"), "{context}");
    Ok(())
}

/// The hook outside any project, with no session record: process start, identity and
/// one session read. Release build, median of 50 runs.
#[test]
#[ignore = "release build; run with --ignored"]
fn hook_fast_path_under_20ms() -> TestResult {
    let status = Command::new(env!("CARGO"))
        .args(["build", "--release", "-q", "--bin", "timeshare"])
        .status()?;
    assert!(status.success());
    let exe = bin()
        .parent()
        .ok_or("the binary has no parent dir")?
        .parent()
        .ok_or("the profile dir has no parent")?
        .join("release/timeshare");
    let world = World::new(Some(CONFIG))?;
    let sess = Sess::new("s-1")?;
    let input = json!({
        "session_id": sess.id,
        "cwd": world.outside.path(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": LAUNCH},
    })
    .to_string();

    let mut times: Vec<Duration> = Vec::new();
    for _ in 0..50 {
        let started = Instant::now();
        let out = run_with(world.command(&exe, &sess), &input)?;
        let took = started.elapsed();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(stdout(&out)?, "");
        times.push(took);
    }
    times.sort();
    let median = times[times.len() / 2];
    eprintln!(
        "hook fast path: min {:?}, median {median:?}, p90 {:?}, max {:?}",
        times[0],
        times[times.len() * 9 / 10],
        times[times.len() - 1]
    );
    assert_eq!(world.store().sessions()?, vec![]);
    assert!(median < Duration::from_millis(20), "median {median:?}");
    Ok(())
}

/// The hook inside a project of 5000 tracked files, for a session that has a record: a
/// `PreToolUse` Bash call that the guard allows (config parse, guard check, activity).
/// Release build, median of 30 runs.
#[test]
#[ignore = "release build; run with --ignored"]
fn hook_in_project_under_20ms() -> TestResult {
    let status = Command::new(env!("CARGO"))
        .args(["build", "--release", "-q", "--bin", "timeshare"])
        .status()?;
    assert!(status.success());
    let exe = bin()
        .parent()
        .ok_or("the binary has no parent dir")?
        .parent()
        .ok_or("the profile dir has no parent")?
        .join("release/timeshare");
    let world = World::new(Some(CONFIG))?;
    let repo = world.root()?;
    for d in 0..50 {
        let dir = repo.join(format!("src/d{d:02}"));
        fs::create_dir_all(&dir)?;
        for f in 0..100 {
            fs::write(dir.join(format!("f{f:03}.txt")), format!("{d} {f}\n"))?;
        }
    }
    support::git_commit_all(&repo, "files")?;
    let sess = Sess::new("s-1")?;
    world.start(&sess)?;
    let input = json!({
        "session_id": sess.id,
        "cwd": repo,
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "ls -la"},
    })
    .to_string();

    // The guard really runs on this path.
    let launch = input.replace("ls -la", LAUNCH);
    assert_eq!(
        stdout(&run_with(world.command(&exe, &sess), &launch)?)?,
        deny()
    );

    let mut times: Vec<Duration> = Vec::new();
    for _ in 0..30 {
        let started = Instant::now();
        let out = run_with(world.command(&exe, &sess), &input)?;
        let took = started.elapsed();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(stdout(&out)?, "");
        times.push(took);
    }
    times.sort();
    let median = times[times.len() / 2];
    eprintln!(
        "hook in project: min {:?}, median {median:?}, p90 {:?}, max {:?}",
        times[0],
        times[times.len() * 9 / 10],
        times[times.len() - 1]
    );
    assert!(!world.error_log().exists(), "the hook logged an error");
    assert!(median < Duration::from_millis(20), "median {median:?}");
    Ok(())
}

#[test]
fn hook_skips_a_state_file_with_another_schema() -> TestResult {
    let world = World::new(Some(CONFIG))?;
    let sup = KillOnDrop::sleeper()?;
    world.put_api(&sup, &[])?;
    fs::write(
        world.state.path().join("instances/future.json"),
        r#"{"schema":3,"value":{}}"#,
    )?;
    let sess = Sess::new("s-1")?;

    let out = world.hook(
        &sess,
        "SessionStart",
        &world.root()?,
        &json!({"source": "startup"}),
    )?;
    assert_eq!(out.status.code(), Some(0));
    let context = context_of(&stdout(&out)?, "SessionStart")?;
    assert!(
        context.contains("timeshare: api running at http://localhost:20500 "),
        "{context}"
    );
    assert_eq!(world.bash(&sess, LAUNCH)?, deny());
    assert!(!world.error_log().exists());
    Ok(())
}
