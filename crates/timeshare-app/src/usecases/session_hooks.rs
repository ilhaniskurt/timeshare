//! The `SessionStart`, `SubagentStart` and `SessionEnd` hooks.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::git::GitError;
use crate::ports::session::CallerHint;
use crate::usecases::TAG;
use crate::usecases::caller::update_session;
use crate::usecases::leave::leave_all;
use crate::usecases::list::{Audience, ListRequest, context_block, intro_block, list_with_config};
use crate::usecases::sweep::sweep;
use std::path::Path;

/// The text a start hook gives an agent, in two parts: the caller cuts `instances` to fit
/// the harness and never cuts `intro`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartContext {
    /// What timeshare is for this project and how to use it; also a missing-git notice.
    pub intro: Option<String>,
    /// The instance lines of the project.
    pub instances: Option<String>,
}

/// Registers the session, sweeps, and returns the context for `cwd`. Without a config the
/// session is still registered and the context is empty.
pub fn session_start(deps: &Deps, cwd: &Path, hint: &CallerHint) -> Result<StartContext, AppError> {
    let Ok(caller) = deps.sessions.resolve(hint) else {
        return Ok(StartContext::default());
    };
    let now = deps.clock.now();
    update_session(deps, &caller, now, |s| {
        s.mark_active(now);
        s.start_in(cwd);
    })?;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the sweep is housekeeping that the next sweep repeats; its failure must not stop the session start"
    )]
    let _ = sweep(deps);
    match context_for(deps, cwd, hint, Audience::Main) {
        // A config being edited is not news. A missing git is: every timeshare tool fails
        // in this checkout until it is fixed. Only this error path pays the git call.
        Err(AppError::Config(_)) => Ok(StartContext {
            intro: match deps.git.checkout(cwd) {
                Err(e @ GitError::NotInstalled(_)) => Some(format!("{TAG} {e}.")),
                _ => None,
            },
            instances: None,
        }),
        other => other,
    }
}

/// The context for a subagent that starts in `cwd`. It writes no session record, sweeps
/// nothing and records nothing. A config that does not load gives an empty context: the main
/// session has the message about it already.
pub fn subagent_start(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
) -> Result<StartContext, AppError> {
    match context_for(deps, cwd, hint, Audience::Subagent) {
        Err(AppError::Config(_)) => Ok(StartContext::default()),
        other => other,
    }
}

fn context_for(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    audience: Audience,
) -> Result<StartContext, AppError> {
    let req = ListRequest::session_start(cwd.to_path_buf(), hint.clone());
    let (report, config) = list_with_config(deps, &req)?;
    Ok(StartContext {
        intro: config.and_then(|c| intro_block(&c, audience)),
        instances: context_block(&report),
    })
}

/// Why the harness ended a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// `/clear`: the conversation goes on under a new session id.
    Clear,
    Other,
}

/// `Clear` marks the session Idle; any other reason drops its claims. Never creates a
/// session, stops an instance or waits.
pub fn session_end(deps: &Deps, hint: &CallerHint, reason: EndReason) -> Result<(), AppError> {
    let Ok(caller) = deps.sessions.resolve(hint) else {
        return Ok(());
    };
    if deps.store.session(&caller.key())?.is_none() {
        return Ok(());
    }
    match reason {
        EndReason::Clear => {
            let now = deps.clock.now();
            update_session(deps, &caller, now, |s| s.mark_idle(now))?;
        }
        EndReason::Other => {
            leave_all(deps, &caller)?;
        }
    }
    Ok(())
}
