//! `timeshare dev [profile]` and `timeshare dev down [profile | --all]`. CLI only: the
//! MCP server never offers `dev`.

use super::Ctx;
use super::up::up_error_text;
use crate::args::{DevAction, DevArgs};
use crate::compose;
use crate::dev::Viewer;
use crate::dev::render::{down_text, down_view};
use crate::output::{Done, error_text};
use std::io::IsTerminal;
use std::process::ExitCode;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev::{dev_attach, dev_down};

const AGENT_REFUSAL: &str =
    "timeshare dev is for the developer's terminal; agents use timeshare up\n";
const NO_JSON: &str = "dev has no JSON output; use dev down --json or ls --json";
const NO_TERMINAL: &str = "timeshare dev needs a terminal\n";

pub(super) fn run(ctx: &Ctx, args: DevArgs) -> Done {
    match args.action {
        Some(DevAction::Down { profile, all }) => down(ctx, profile.as_deref(), all),
        None => attach(ctx, args.profile.as_deref()),
    }
}

/// Starts or joins the profile, then hands the terminal to the viewer. The checks come
/// first, in this order: an agent session (exit 16), `--json` (exit 2), no terminal on
/// stdin (exit 1). None of them makes a claim.
fn attach(ctx: &Ctx, profile: Option<&str>) -> Done {
    if ctx.deps.sessions.agent_session_detected() {
        let refused = Err(AppError::AgentSession);
        return ctx.emit_with::<()>(&refused, |()| String::new(), |e| refusal_or(e, error_text));
    }
    if ctx.json {
        return ctx.emit_error(AppError::Usage(NO_JSON.into()));
    }
    if !std::io::stdin().is_terminal() {
        let e = AppError::Internal(NO_TERMINAL.trim_end().into());
        return ctx.emit_with::<()>(&Err(e), |()| String::new(), |_| NO_TERMINAL.to_owned());
    }
    match dev_attach(&ctx.deps, &ctx.cwd, profile) {
        Ok(session) => {
            let code = Viewer::new(ctx.deps.clone(), session, compose::terminal()).run();
            if code == ExitCode::SUCCESS {
                Done::OK
            } else {
                // The viewer printed why it failed; that failure has no code of its own.
                let error = Some(AppError::Internal(String::new()).code());
                Done { code, error }
            }
        }
        Err(e) => ctx.emit_with::<()>(
            &Err(e),
            |()| String::new(),
            |e| refusal_or(e, up_error_text),
        ),
    }
}

fn down(ctx: &Ctx, profile: Option<&str>, all: bool) -> Done {
    let result = dev_down(&ctx.deps, &ctx.cwd, profile, all).map(|r| down_view(&r));
    ctx.emit_with(&result, down_text, |e| refusal_or(e, error_text))
}

/// The agent refusal in its own words; any other error as `other` renders it.
fn refusal_or(e: &AppError, other: fn(&AppError) -> String) -> String {
    if matches!(e, AppError::AgentSession) {
        AGENT_REFUSAL.to_owned()
    } else {
        other(e)
    }
}
