//! The `SessionStart` and `SessionEnd` hooks.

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

/// Registers the session, sweeps, and returns the context for `cwd`: the intro of the
/// project, then the instance block. Without a config the session is still registered and
/// the result is `None`.
pub fn session_start(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
) -> Result<Option<String>, AppError> {
    let Ok(caller) = deps.sessions.resolve(hint) else {
        return Ok(None);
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
    let req = ListRequest::session_start(cwd.to_path_buf(), hint.clone());
    match list_with_config(deps, &req) {
        Ok((report, config)) => {
            let intro = config.and_then(|c| intro_block(&c, Audience::Main));
            Ok(join_blocks(intro, context_block(&report)))
        }
        // A config being edited is not news. A missing git is: every timeshare tool fails
        // in this checkout until it is fixed. Only this error path pays the git call.
        Err(AppError::Config(_)) => Ok(match deps.git.checkout(cwd) {
            Err(e @ GitError::NotInstalled(_)) => Some(format!("{TAG} {e}.")),
            _ => None,
        }),
        Err(e) => Err(e),
    }
}

fn join_blocks(intro: Option<String>, instances: Option<String>) -> Option<String> {
    match (intro, instances) {
        (Some(intro), Some(instances)) => Some(format!("{intro}\n{instances}")),
        (intro, instances) => intro.or(instances),
    }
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
