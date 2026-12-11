//! `timeshare __hook`: the one entry point of every Claude Code hook.
//!
//! It runs before every Bash command and after every tool call, so it must be fast and
//! must never break a session: every error and every panic gives no output and exit 0,
//! with one line in `<state dir>/hook-errors.log`. The only output that changes what
//! Claude Code does is the guard's deliberate deny.

use crate::compose::{self, CallerMode, EnvSnapshot};
use crate::output::write_stdout;
use crate::project_dir::has_config;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::usecases::activity::{ActivityKind, record_activity, track_activity};
use timeshare_app::usecases::events::{events, events_text};
use timeshare_app::usecases::guard::guard_command;
use timeshare_app::usecases::session_hooks::{
    EndReason, StartContext, session_end, session_start, subagent_start,
};
use timeshare_domain::guard::is_timeshare_up;
use timeshare_domain::session::HolderKind;
use timeshare_domain::telemetry::Fact;

/// The most additionalContext the hook prints, in chars (Claude Code allows 10,000).
const CONTEXT_CAP: usize = 2000;
/// A larger error log is emptied before the next line.
const ERROR_LOG_CAP: u64 = 1024 * 1024;
/// The most stdin the hook reads.
const STDIN_CAP: u64 = 8 * 1024 * 1024;

/// The hook input fields timeshare reads; the others are ignored.
#[derive(Debug, Default, Deserialize)]
struct HookPayload {
    session_id: Option<String>,
    cwd: Option<PathBuf>,
    hook_event_name: Option<String>,
    reason: Option<String>,
    source: Option<String>,
    tool_name: Option<String>,
    tool_input: Option<Value>,
    /// Set when the hook runs for a subagent.
    agent_id: Option<String>,
    #[expect(dead_code, reason = "no counter or text reads the agent type yet")]
    agent_type: Option<String>,
}

impl HookPayload {
    /// Whether the hook fired inside a subagent.
    fn in_subagent(&self) -> bool {
        self.agent_id.as_deref().is_some_and(|id| !id.is_empty())
    }

    /// Whether the tool call is `up`: the MCP tool of a timeshare server, or a Bash command
    /// with a `timeshare up` call.
    fn is_up_call(&self) -> bool {
        let Some(tool) = self.tool_name.as_deref() else {
            return false;
        };
        if tool == "Bash" {
            return bash_command(self).is_some_and(is_timeshare_up);
        }
        tool.strip_prefix("mcp__")
            .and_then(|rest| rest.strip_suffix("__up"))
            .is_some_and(|server| server.contains("timeshare"))
    }
}

/// The hook events timeshare acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookEvent {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    /// A tool call that failed: an MCP error result, or a Bash exit code other than 0.
    PostToolUseFailure,
    Stop,
    SessionEnd,
    SubagentStart,
}

impl HookEvent {
    const ALL: [Self; 8] = [
        Self::SessionStart,
        Self::UserPromptSubmit,
        Self::PreToolUse,
        Self::PostToolUse,
        Self::PostToolUseFailure,
        Self::Stop,
        Self::SessionEnd,
        Self::SubagentStart,
    ];

    /// The event with this Claude Code name; `None` for an event timeshare ignores.
    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|event| event.name() == name)
    }

    /// The name Claude Code gives the event.
    const fn name(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::Stop => "Stop",
            Self::SessionEnd => "SessionEnd",
            Self::SubagentStart => "SubagentStart",
        }
    }
}

/// Reads one hook JSON object from stdin and dispatches it. Always exits 0.
pub(crate) fn run(event: Option<String>) -> ExitCode {
    guarded(|| handle(event))
}

/// A `__hook` argv that does not parse: no output, one log line, exit 0.
pub(crate) fn bad_argv(why: &str) -> ExitCode {
    guarded(|| {
        let state = compose::state_dir(&EnvSnapshot::capture());
        log_error(&state, "unknown", &format!("bad hook arguments: {why}"));
    })
}

/// Runs `f` with panics silenced and caught, then exits 0 whatever happened.
fn guarded(f: impl FnOnce()) -> ExitCode {
    std::panic::set_hook(Box::new(|_| {}));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a hook never fails (R72): a panic in `f` is caught here so that the exit code stays 0"
    )]
    let _ = catch_unwind(AssertUnwindSafe(f));
    ExitCode::SUCCESS
}

fn handle(event: Option<String>) {
    let state = compose::state_dir(&EnvSnapshot::capture());
    let mut name = event.clone().unwrap_or_else(|| "unknown".into());
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut text = String::new();
        // A larger input is cut, so it fails to parse.
        std::io::stdin()
            .take(STDIN_CAP)
            .read_to_string(&mut text)
            .map_err(|e| format!("cannot read stdin: {e}"))?;
        let input: HookPayload =
            serde_json::from_str(&text).map_err(|e| format!("bad hook input: {e}"))?;
        if let Some(n) = event.or_else(|| input.hook_event_name.clone()) {
            name = n;
        }
        // An event timeshare does not know costs nothing: no adapter is built for it.
        let Some(event) = HookEvent::parse(&name) else {
            return Ok(None);
        };
        dispatch(event, &input, &state).map_err(|e| e.to_string())
    }));
    let result = outcome.unwrap_or_else(|panic| Err(format!("panic: {}", panic_text(&panic))));
    match result {
        Ok(Some(out)) => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a hook never fails (R72): when the harness closed stdout, no one reads the context block"
            )]
            let _ = write_stdout(format!("{out}\n").as_bytes());
        }
        Ok(None) => {}
        Err(why) => log_error(&state, &name, &why),
    }
}

/// Runs the use cases of `event` and returns the JSON to print, if any.
fn dispatch(
    event: HookEvent,
    input: &HookPayload,
    state: &Path,
) -> Result<Option<String>, AppError> {
    // An empty or relative cwd is no cwd: there is then no project.
    let cwd = input.cwd.as_deref().filter(|c| c.is_absolute());
    let deps = compose::deps_for(CallerMode::Hook, None);
    let hint = CallerHint {
        explicit_session: None,
        hook_session: input.session_id.clone(),
        label: None,
    };
    let project = cwd.filter(|c| has_config(c));
    // The hook does not resolve a project id, so these facts count globally.
    let count = |fact: Fact| deps.record_outside_project(&[fact]);
    let active = || record_activity(&deps, &hint, ActivityKind::Active, cwd);
    // The revive message and the unseen events, for any caller with a session record,
    // whatever the cwd: the instances it holds may be in another project. A caller
    // without a record costs one session read.
    let news = |kind: ActivityKind| -> Result<Option<String>, AppError> {
        let Some(tracked) = track_activity(&deps, &hint, kind, cwd)? else {
            return Ok(None);
        };
        let unseen = unseen_context(&deps, &hint)?;
        let text: Vec<String> = tracked.revived.into_iter().chain(unseen).collect();
        Ok((!text.is_empty()).then(|| context(event, &text.join("\n"))))
    };
    match event {
        HookEvent::SessionStart => match project {
            Some(cwd) => {
                let started = session_start(&deps, cwd, &hint)?;
                // resume, clear and compact re-fire for a session already seen.
                if input.source.as_deref().is_none_or(|s| s == "startup") {
                    count(Fact::SessionSeen {
                        caller: HolderKind::Agent,
                    });
                }
                Ok(start_context(event, started))
            }
            None => news(ActivityKind::Start),
        },
        HookEvent::SubagentStart => match project {
            Some(cwd) => Ok(start_context(event, subagent_start(&deps, cwd, &hint)?)),
            None => Ok(None),
        },
        HookEvent::UserPromptSubmit => news(ActivityKind::Active),
        // A failed `up` is still an `up` that the subagent called.
        HookEvent::PostToolUse | HookEvent::PostToolUseFailure => {
            // Counted before the activity, so that a failure there loses nothing.
            if input.in_subagent() && input.is_up_call() {
                count(Fact::SubagentUp);
            }
            news(ActivityKind::Active)
        }
        HookEvent::PreToolUse => {
            if input.tool_name.as_deref() == Some("Bash")
                && let Some(command) = bash_command(input)
                && let Some(cwd) = project
            {
                match guard_command(&deps, cwd, command) {
                    Ok(Some(denial)) => {
                        count(Fact::GuardDenied {
                            shape: denial.shape,
                            subagent: input.in_subagent(),
                        });
                        return Ok(Some(deny(&denial.reason)));
                    }
                    Ok(None) => {}
                    // A guard that fails never denies; the activity still counts.
                    Err(e) => log_error(state, event.name(), &e.to_string()),
                }
            }
            // The first activity after a park comes here for a Bash call, so this is
            // where the revive text must be shown.
            Ok(active()?.map(|text| context(event, &text)))
        }
        HookEvent::Stop => {
            record_activity(&deps, &hint, ActivityKind::Idle, cwd)?;
            Ok(None)
        }
        HookEvent::SessionEnd => {
            session_end(&deps, &hint, end_reason(input.reason.as_deref()))?;
            Ok(None)
        }
    }
}

/// The reason of a `SessionEnd` hook: only `clear` keeps the session.
fn end_reason(reason: Option<&str>) -> EndReason {
    match reason {
        Some("clear") => EndReason::Clear,
        _ => EndReason::Other,
    }
}

/// The text of the caller's unseen events (moves their cursors), if any.
fn unseen_context(deps: &Deps, hint: &CallerHint) -> Result<Option<String>, AppError> {
    let evs = events(deps, hint, true)?;
    if evs.is_empty() {
        return Ok(None);
    }
    Ok(events_text(deps, &evs))
}

fn bash_command(input: &HookPayload) -> Option<&str> {
    input.tool_input.as_ref()?.get("command")?.as_str()
}

fn context(event: HookEvent, text: &str) -> String {
    context_json(event, &cap(text, CONTEXT_CAP))
}

/// The context of a start hook, or `None` when it is empty. `CONTEXT_CAP` cuts the instance
/// lines only: the intro is static and always complete.
fn start_context(event: HookEvent, parts: StartContext) -> Option<String> {
    let instances = parts.instances.map(|text| cap(&text, CONTEXT_CAP));
    let text = [parts.intro, instances]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then(|| context_json(event, &text))
}

fn context_json(event: HookEvent, text: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event.name(),
            "additionalContext": text,
        }
    })
    .to_string()
}

fn deny(reason: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": HookEvent::PreToolUse.name(),
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
    .to_string()
}

/// `text` cut to at most `max` chars; a cut text ends with `…`.
fn cap(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown".into())
}

/// Appends `<rfc3339 time> <event> <why>` to `<state>/hook-errors.log`, after emptying a
/// log over 1 MiB. Failures here are dropped: there is nowhere left to report them.
#[expect(
    clippy::let_underscore_must_use,
    reason = "this log is the hook's last place to report (R72); when it cannot be written, nowhere is left"
)]
fn log_error(state: &Path, event: &str, why: &str) {
    let path = state.join("hook-errors.log");
    let _ = fs::create_dir_all(state);
    if fs::metadata(&path).is_ok_and(|m| m.len() > ERROR_LOG_CAP) {
        // Two hooks can both empty the log, and one can drop a line that another
        // just appended. That race is accepted for a diagnostic log.
        let _ = fs::write(&path, "");
    }
    let time = humantime::format_rfc3339_seconds(SystemTime::now());
    let why = why.replace(['\n', '\r'], " ");
    let line = format!("{time} {event} {why}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    #[test]
    fn every_event_parses_from_its_name_and_others_do_not() {
        for event in HookEvent::ALL {
            assert_eq!(HookEvent::parse(event.name()), Some(event));
        }
        for other in ["", "unknown", "Notification", "sessionstart", "PreToolUse "] {
            assert_eq!(HookEvent::parse(other), None, "{other:?}");
        }
    }

    #[test]
    fn only_clear_is_a_clear() {
        assert_eq!(end_reason(Some("clear")), EndReason::Clear);
        for other in [
            Some("logout"),
            Some("other"),
            Some("prompt_input_exit"),
            Some(""),
            None,
        ] {
            assert_eq!(end_reason(other), EndReason::Other);
        }
    }

    #[test]
    fn cap_counts_chars_and_marks_the_cut() {
        assert_eq!(cap("abc", 3), "abc");
        assert_eq!(cap("abcd", 3), "ab…");
        assert_eq!(cap("日本語です", 4), "日本語…");
        assert_eq!(cap("", 3), "");
    }

    fn additional_context(out: Option<String>) -> TestResult<String> {
        let json: Value = serde_json::from_str(&out.ok_or("no output")?)?;
        Ok(json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .ok_or("no additionalContext")?
            .to_owned())
    }

    #[test]
    fn the_cap_of_a_start_hook_cuts_the_instance_block_only() -> TestResult {
        let intro = format!("[timeshare] intro\n{}", "i".repeat(CONTEXT_CAP));
        let parts = StartContext {
            intro: Some(intro.clone()),
            instances: Some(format!("head\n{}", "x".repeat(CONTEXT_CAP))),
        };

        let out = additional_context(start_context(HookEvent::SessionStart, parts))?;

        assert!(
            out.starts_with(&format!("{intro}\nhead\n")),
            "the intro is complete"
        );
        assert_eq!(out.chars().count() - intro.chars().count() - 1, CONTEXT_CAP);
        assert!(out.ends_with('…'));
        Ok(())
    }

    #[test]
    fn an_intro_over_the_cap_without_instances_is_not_cut() -> TestResult {
        let intro = "i".repeat(CONTEXT_CAP + 500);
        let parts = StartContext {
            intro: Some(intro.clone()),
            instances: None,
        };

        let out = additional_context(start_context(HookEvent::SessionStart, parts))?;

        assert_eq!(out, intro);
        Ok(())
    }

    #[test]
    fn an_empty_start_context_prints_nothing() {
        assert_eq!(
            start_context(HookEvent::SessionStart, StartContext::default()),
            None
        );
    }
}
