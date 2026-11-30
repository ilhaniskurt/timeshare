//! `timeshare view`: the fullscreen viewer. Humans only, and it needs a terminal. The checks
//! come before the first frame and are cheap: the environment, the argv and the search for
//! `timeshare.toml`. Nothing is read from the state dir here.

use super::Ctx;
use crate::output::{Done, error_text};
use crate::project_dir::has_config;
use std::io::{IsTerminal, stdin, stdout};
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::ports::session::CallerHint;
use timeshare_domain::session::HolderKind;

/// What an agent uses to look at the project.
const INSTEAD: &str = "ls";

pub(super) fn run(ctx: &Ctx) -> Done {
    if let Some(refusal) = refusal(ctx) {
        return ctx.emit_with::<()>(
            &Err(refusal),
            |()| String::new(),
            |e| {
                if let AppError::Internal(message) = e {
                    format!("timeshare {message}\n")
                } else {
                    error_text(e)
                }
            },
        );
    }
    Done {
        code: crate::view::run(ctx.deps.clone(), ctx.cwd.clone()),
        error: None,
    }
}

/// The caller is an agent: the environment says so, or the session resolves to one (an
/// explicit session id is an agent's). This reads the process tree and the environment only.
fn is_agent(ctx: &Ctx) -> bool {
    ctx.deps.sessions.agent_session_detected()
        || ctx
            .deps
            .sessions
            .resolve(&CallerHint::default())
            .is_ok_and(|caller| caller.kind != HolderKind::Human)
}

/// Why the viewer does not open, in the order of the checks: an agent session, `--json`,
/// no project, no terminal.
fn refusal(ctx: &Ctx) -> Option<AppError> {
    if is_agent(ctx) {
        return Some(AppError::AgentSession { instead: INSTEAD });
    }
    if ctx.json {
        return Some(AppError::Usage(
            "`view` is a screen for people and has no --json form".into(),
        ));
    }
    if !has_config(&ctx.cwd) {
        return Some(AppError::Config(ConfigError::message(
            "no timeshare.toml".into(),
        )));
    }
    if !(stdin().is_terminal() && stdout().is_terminal()) {
        return Some(AppError::Internal("view needs a terminal".into()));
    }
    None
}
