//! What a command prints: the JSON envelope, or human text on stdout and errors on stderr.
//!
//! Every write goes through [`write_stdout`] or [`write_stderr`]: a reader that went away
//! (a closed pipe) is not a panic, and the command keeps its own exit code. Any other
//! write error fails the command.

use crate::term::live::drawing;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use timeshare_app::error::AppError;
use timeshare_domain::dev_run::DevRunFailure;

/// What a command did: its exit code and the code of the error it printed, if any.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Done {
    pub code: ExitCode,
    /// What telemetry records as the error of the command.
    pub error: Option<&'static str>,
}

impl Done {
    pub(crate) const OK: Self = Self {
        code: ExitCode::SUCCESS,
        error: None,
    };

    /// The outcome of a command that printed `err`.
    pub(crate) fn failed(err: &AppError) -> Self {
        Self {
            code: ExitCode::from(err.exit_code()),
            error: Some(err.code()),
        }
    }

    fn of(err: Option<&AppError>) -> Self {
        err.map_or(Self::OK, Self::failed)
    }
}

fn encode<T: Serialize>(data: &T) -> Result<Value, AppError> {
    serde_json::to_value(data)
        .map_err(|e| AppError::Internal(format!("cannot encode the result: {e}")))
}

/// The envelope of a failure, as the codes and texts name it.
fn failure_envelope(
    data: &Value,
    code: &str,
    exit_code: u8,
    message: &str,
    hints: &[String],
) -> Value {
    json!({
        "ok": false,
        "code": code,
        "exit_code": exit_code,
        "data": data,
        "error": { "message": message, "hint_commands": hints },
    })
}

fn envelope_of(data: &Value, err: Option<&AppError>) -> (Value, Done) {
    let env = match err {
        None => json!({
            "ok": true,
            "code": "ok",
            "exit_code": 0,
            "data": data,
            "error": null,
        }),
        Some(e) => {
            let mut env = failure_envelope(
                data,
                e.code(),
                e.exit_code(),
                &e.to_string(),
                &e.hint_commands(),
            );
            if let AppError::Readiness { released, .. } = e
                && !released.is_empty()
            {
                env["error"]["released"] = json!(released);
            }
            env
        }
    };
    (env, Done::of(err))
}

/// The `--json` envelope of `result`, with the outcome it states. Data that cannot be
/// encoded is an internal error.
pub(crate) fn envelope<T: Serialize>(result: &Result<T, AppError>) -> (Value, Done) {
    let data = match result {
        Ok(data) => encode(data),
        Err(e) => Err(e.clone()),
    };
    match data {
        Ok(data) => envelope_of(&data, None),
        Err(e) => envelope_of(&Value::Null, Some(&e)),
    }
}

/// The envelope of a report that also carries a failure: both `data` and `error`.
pub(crate) fn failed_report_envelope<T: Serialize>(data: &T, err: &AppError) -> (Value, Done) {
    match encode(data) {
        Ok(data) => envelope_of(&data, Some(err)),
        Err(e) => envelope_of(&Value::Null, Some(&e)),
    }
}

/// Prints `result` (the envelope with `json`, else `human` text or the error) and returns
/// what it printed. Human text that is empty prints nothing.
pub(crate) fn emit<T: Serialize>(
    json: bool,
    result: &Result<T, AppError>,
    human: impl Fn(&T) -> String,
) -> Done {
    emit_with(json, result, human, error_text)
}

/// [`emit`], with `error_human` rendering a human error in place of [`error_text`].
pub(crate) fn emit_with<T: Serialize>(
    json: bool,
    result: &Result<T, AppError>,
    human: impl Fn(&T) -> String,
    error_human: impl Fn(&AppError) -> String,
) -> Done {
    if json {
        let (env, done) = envelope(result);
        return finish(write_stdout(format!("{env}\n").as_bytes()), done);
    }
    let written = match result {
        Ok(data) => {
            let text = human(data);
            if text.is_empty() {
                Ok(())
            } else {
                write_stdout(format!("{text}\n").as_bytes())
            }
        }
        Err(e) => write_stderr(error_human(e).as_bytes()),
    };
    finish(written, Done::of(result.as_ref().err()))
}

/// Prints a report that also carries a failure and returns the failure. With `json`, the
/// envelope has both `data` and `error`. Else the `human` text goes to stdout.
pub(crate) fn emit_failed_report<T: Serialize>(
    json: bool,
    data: &T,
    err: &AppError,
    human: impl Fn(&T) -> String,
) -> Done {
    if json {
        let (env, done) = failed_report_envelope(data, err);
        return finish(write_stdout(format!("{env}\n").as_bytes()), done);
    }
    let written = write_stdout(format!("{}\n", human(data)).as_bytes());
    finish(written, Done::failed(err))
}

/// Prints the recorded failure of a dev run and returns its exit code. With `json`, the
/// envelope has the recorded code, exit code, message and hints, and `data`. Else the
/// recorded text goes to stderr, or `rich` (the same failure for a terminal) when there is
/// one. `data` that cannot be encoded is an internal error.
pub(crate) fn emit_recorded_failure<T: Serialize>(
    json: bool,
    data: &T,
    failure: &DevRunFailure,
    rich: Option<&str>,
) -> Done {
    let done = Done {
        code: ExitCode::from(failure.exit_code),
        error: Some(AppError::static_code(&failure.code)),
    };
    if json {
        let (env, done) = match encode(data) {
            Ok(data) => {
                let (code, exit) = (failure.code.as_str(), failure.exit_code);
                let env =
                    failure_envelope(&data, code, exit, &failure.message, &failure.hint_commands);
                (env, done)
            }
            Err(e) => envelope_of(&Value::Null, Some(&e)),
        };
        return finish(write_stdout(format!("{env}\n").as_bytes()), done);
    }
    let text = rich.map_or_else(
        || format!("{}\n", failure.text.trim_end_matches('\n')),
        str::to_owned,
    );
    finish(write_stderr(text.as_bytes()), done)
}

/// A reader that went away (a closed pipe) changes nothing: the outcome is the
/// command's. Any other write error is reported on stderr and fails the command.
pub(crate) fn finish(written: io::Result<()>, done: Done) -> Done {
    match written {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
            say(&format!("timeshare: cannot write the output: {e}\n"));
            let failed = Done::failed(&AppError::Internal(String::new()));
            Done {
                code: if done.code == ExitCode::SUCCESS {
                    failed.code
                } else {
                    done.code
                },
                error: done.error.or(failed.error),
            }
        }
        _ => done,
    }
}

/// Writes and flushes `bytes` on stdout. `Err` with `BrokenPipe` means the reader is gone.
pub(crate) fn write_stdout(bytes: &[u8]) -> io::Result<()> {
    // A live area is on stderr: a stdout that is not a terminal is another stream.
    debug_assert!(
        !drawing() || !io::stdout().is_terminal(),
        "a write while a live area is drawn breaks it"
    );
    let mut out = io::stdout().lock();
    out.write_all(bytes).and_then(|()| out.flush())
}

/// Writes `bytes` on stderr.
pub(crate) fn write_stderr(bytes: &[u8]) -> io::Result<()> {
    debug_assert!(!drawing(), "a write while a live area is drawn breaks it");
    io::stderr().lock().write_all(bytes)
}

/// One line of progress on stdout, flushed at once. A reader that went away (a closed
/// pipe) is not an error: the run goes on without it. Any other write error is returned.
pub(crate) fn print_line(text: &str) -> io::Result<()> {
    match write_stdout(format!("{text}\n").as_bytes()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e),
        _ => Ok(()),
    }
}

/// A line for the user on stderr, so that stdout stays the command's output.
#[expect(
    clippy::let_underscore_must_use,
    reason = "stderr is the last channel to the user; when it is closed, no one is left to tell"
)]
pub(crate) fn say(text: &str) {
    let _ = write_stderr(text.as_bytes());
}

/// `timeshare: <message>` and one `  try: <hint>` line per hint.
pub(crate) fn error_text(e: &AppError) -> String {
    let mut lines = vec![format!("timeshare: {e}")];
    lines.extend(hint_lines(e));
    lines_text(&lines)
}

/// One `  try: <hint>` line per hint command of `e`.
pub(crate) fn hint_lines(e: &AppError) -> Vec<String> {
    e.hint_commands()
        .iter()
        .map(|hint| format!("  try: {hint}"))
        .collect()
}

/// `lines`, each ended by a newline.
pub(crate) fn lines_text(lines: &[String]) -> String {
    format!("{}\n", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn error_text_lists_hints() {
        let e = AppError::NotFound("no web".into());
        assert_eq!(error_text(&e), "timeshare: no web\n");
        let (env, done) = envelope::<()>(&Err(AppError::Busy("wait".into())));
        assert_eq!(done.error, Some("busy"));
        assert_eq!(env["exit_code"], 18);
        assert_eq!(env["code"], "busy");
        assert_eq!(env["error"]["message"], "wait");
    }

    #[test]
    fn a_readiness_error_lists_what_it_released() {
        use timeshare_app::error::Released;
        use timeshare_domain::ids::{InstanceId, ServiceName};
        use timeshare_domain::instance::ReadinessOutcome;
        use timeshare_domain::time::Timestamp;
        let failed = |released| AppError::Readiness {
            service: ServiceName("web".into()),
            outcome: ReadinessOutcome::TimedOut,
            log_tail: Vec::new(),
            released,
        };
        let released = vec![Released {
            service: ServiceName("api".into()),
            instance: InstanceId("demo.api.0".into()),
            stops_at: Some(Timestamp(5)),
            failed: true,
        }];

        let (env, _) = envelope::<()>(&Err(failed(released)));
        assert_eq!(
            env["error"]["released"],
            json!([{"service": "api", "instance": "demo.api.0", "stops_at": 5}])
        );
        let (env, _) = envelope::<()>(&Err(failed(Vec::new())));
        assert_eq!(env["error"].get("released"), None);
    }

    #[test]
    fn ok_envelope_carries_data() {
        let (env, done) = envelope(&Ok(json!({"a": 1})));
        assert_eq!(done, Done::OK);
        assert_eq!(
            env,
            json!({"ok": true, "code": "ok", "exit_code": 0, "data": {"a": 1}, "error": null})
        );
    }

    #[test]
    fn unencodable_data_is_internal() {
        // JSON object keys must be strings.
        let data = BTreeMap::from([((1u8, 2u8), 3u8)]);
        let (env, done) = envelope(&Ok(data));
        assert_eq!(done.error, Some("internal"));
        assert_eq!(env["ok"], false);
        assert_eq!(env["code"], "internal");
        assert_eq!(env["exit_code"], 1);
        assert!(env["data"].is_null());
    }
}
