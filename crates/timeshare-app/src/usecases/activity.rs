//! `record_activity`: the prompt and stop hooks tell timeshare whether a session is busy.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::ports::session::CallerIdentity;
use crate::usecases::TAG;
use crate::usecases::caller::{rename, update_session};
use crate::usecases::claims_view::session_liveness;
use crate::usecases::list::up_command_of;
use std::path::Path;
use std::time::Duration;
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::session::{Activity, Liveness, Session, SessionKey};
use timeshare_domain::time::Timestamp;

/// An Active session touched less than this long ago is not written again by an Active
/// hook. The renewal stays correct, because the TTLs are minutes.
const ACTIVE_REFRESH: Duration = Duration::from_secs(5);

/// What the hook saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    /// A prompt was submitted or a tool ran.
    Active,
    /// The agent stopped and waits for the user.
    Idle,
    /// A session started: like `Active`, and its directory starts over.
    Start,
}

/// Marks the caller's session Active or Idle and returns the message to show when a
/// Parked session became Active again: one line per claim it still holds. Only an
/// instance that still runs is "revived"; the others say what to run.
///
/// A caller with no session record gets `Ok(None)` after one read. Activity never
/// creates a session, and the `SessionStart` hook does. Hook-reported activity also
/// refreshes the session id, so an anchor-keyed session survives `/clear`.
pub fn record_activity(
    deps: &Deps,
    hint: &CallerHint,
    kind: ActivityKind,
    cwd: Option<&Path>,
) -> Result<Option<String>, AppError> {
    Ok(track_activity(deps, hint, kind, cwd)?.and_then(|r| r.revived))
}

/// Records `dir` as the working directory of the caller's session, which wins over the
/// hook `cwd` until a hook reports another directory. A caller with no session record
/// gets nothing: a sweep may have deleted it while `up` waited.
pub fn record_work_dir(deps: &Deps, hint: &CallerHint, dir: &Path) -> Result<(), AppError> {
    let caller = deps.sessions.resolve(hint)?;
    let _lock = deps.lock.sessions()?;
    let Some(mut session) = deps.store.session(&caller.key())? else {
        return Ok(());
    };
    if session.work_dir.as_deref() != Some(dir) {
        session.work_dir = Some(dir.to_path_buf());
        deps.store.put_session(&session)?;
    }
    Ok(())
}

/// Renews the session `key` when it is live now: its last command moves to the time under
/// the sessions lock, which is also the time of the liveness check. Returns whether it
/// renewed. A missing session, and one that is parked or released, stay as they are, so
/// that a renewal never brings back a session that a sweep may delete.
pub(crate) fn renew_live_session(deps: &Deps, key: &SessionKey) -> Result<bool, AppError> {
    let _lock = deps.lock.sessions()?;
    let Some(mut session) = deps.store.session(key)? else {
        return Ok(false);
    };
    let now = deps.clock.now();
    if session_liveness(deps, &session, now) != Liveness::Live {
        return Ok(false);
    }
    session.touch(now);
    deps.store.put_session(&session)?;
    Ok(true)
}

/// What [`track_activity`] did for a caller that has a session record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tracked {
    /// The revive message, as [`record_activity`] returns it.
    pub revived: Option<String>,
}

/// [`record_activity`], and `None` when the caller has no session record (one read).
/// A `cwd` that differs from the stored one is written even inside the refresh window.
pub fn track_activity(
    deps: &Deps,
    hint: &CallerHint,
    kind: ActivityKind,
    cwd: Option<&Path>,
) -> Result<Option<Tracked>, AppError> {
    let Ok(caller) = deps.sessions.resolve(hint) else {
        return Ok(None);
    };
    let key = caller.key();
    let Some(before) = deps.store.session(&key)? else {
        return Ok(None);
    };
    let now = deps.clock.now();
    if kind == ActivityKind::Active && fresh_active(&before, &caller, now, cwd) {
        return Ok(Some(Tracked::default()));
    }
    let was_parked = session_liveness(deps, &before, now) == Liveness::Parked;
    update_session(deps, &caller, now, |s| {
        match kind {
            ActivityKind::Active | ActivityKind::Start => s.mark_active(now),
            ActivityKind::Idle => s.mark_idle(now),
        }
        match (kind, cwd) {
            (_, None) => {}
            (ActivityKind::Start, Some(dir)) => s.start_in(dir),
            (_, Some(dir)) => s.set_cwd(dir),
        }
    })?;
    if !(was_parked && kind != ActivityKind::Idle) {
        return Ok(Some(Tracked::default()));
    }
    // A claim on an instance that is already deleted names no service, so it is skipped.
    let mut lines: Vec<String> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| i.held_by(&key))
        .map(|i| {
            let name = instance_name(&i);
            match i.state {
                InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting => {
                    format!("instance {name} revived")
                }
                InstanceState::Crashed => {
                    format!("instance {name} crashed; run: {}", start_command(&i))
                }
                InstanceState::Stopping { .. } => {
                    format!(
                        "instance {name} is stopping; run: {} in a moment",
                        start_command(&i)
                    )
                }
                InstanceState::Stopped { .. } => {
                    format!("instance {name} stopped; run: {}", start_command(&i))
                }
            }
        })
        .collect();
    lines.sort();
    Ok(Some(Tracked {
        revived: (!lines.is_empty()).then(|| format!("{TAG} {}", lines.join("\n"))),
    }))
}

fn instance_name(i: &Instance) -> String {
    match &i.key.variant {
        Some(variant) => format!("{} (variant {})", i.key.service.0, variant.0),
        None => i.key.service.0.clone(),
    }
}

/// The command that starts `i` again. An ad hoc variant needs its env, so the text has `--env …`
/// and never a value.
fn start_command(i: &Instance) -> String {
    let command = up_command_of(&i.key);
    if i.variant_origin.is_adhoc() {
        format!("{command} --env …")
    } else {
        command
    }
}

/// Whether marking `s` Active at `now` would only move `since` and `last_command_at` of a
/// session that is Active and was touched less than [`ACTIVE_REFRESH`] ago, with the same `cwd`.
fn fresh_active(s: &Session, caller: &CallerIdentity, now: Timestamp, cwd: Option<&Path>) -> bool {
    let Activity::Active { since } = s.activity else {
        return false;
    };
    if now.since(since) >= ACTIVE_REFRESH || now.since(s.last_command_at) >= ACTIVE_REFRESH {
        return false;
    }
    if cwd.is_some_and(|dir| s.cwd.as_deref() != Some(dir)) {
        return false;
    }
    let mut renamed = s.clone();
    rename(&mut renamed, caller);
    renamed == *s
}
