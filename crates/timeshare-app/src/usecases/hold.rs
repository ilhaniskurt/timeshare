//! `hold`: keep the caller's session from parking for a while.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::usecases::caller::update_session;
use std::time::Duration;
use timeshare_domain::time::Timestamp;

/// Sets `hold_until` on the caller's session (made if it is missing) and returns it.
/// A hold that is too long is refused before anything is written.
///
/// Sessions are global and no project is involved, so this takes only the sessions lock
/// (inside `update_session`), and no project lock.
pub fn hold(deps: &Deps, hint: &CallerHint, d: Duration) -> Result<Timestamp, AppError> {
    let caller = deps.sessions.resolve(hint)?;
    deps.settings
        .liveness
        .check_hold(d)
        .map_err(|e| AppError::Usage(e.to_string()))?;
    let now = deps.clock.now();
    update_session(deps, &caller, now, |session| session.hold(d, now))?;
    Ok(now.plus(d))
}
