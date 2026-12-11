//! Holder views shared by Up, List, Supervise and Sweep, and the dead-supervisor reaper.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::process::{ChildHandle, ProcessIdentityProbe, SignalError};
use crate::ports::store::StoreError;
use crate::usecases::caller::{emit_at, stop_events};
use std::path::Path;
use std::time::Duration;
use timeshare_domain::claim::Claim;
use timeshare_domain::ids::{InstanceId, ProjectId, SessionId};
use timeshare_domain::instance::{Instance, InstanceEvent, InstanceState, StopReason};
use timeshare_domain::process::{ProbeResult, may_signal};
use timeshare_domain::session::{
    Activity, AnchorStatus, HolderKind, Liveness, LivenessPolicy, Session, SessionKey, liveness,
};
use timeshare_domain::time::Timestamp;

/// One claim on an instance, with the session that holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub claim: Claim,
    pub session: Session,
    pub liveness: Liveness,
    /// The session could not be read; it then counts as Live.
    pub unreadable: bool,
}

impl Holder {
    pub fn is_live(&self) -> bool {
        self.liveness == Liveness::Live
    }

    /// The holder as one line; `caller` is the key of the one who asks.
    pub fn into_line(self, caller: Option<&SessionKey>) -> HolderLine {
        HolderLine {
            label: self.session.label,
            session_id: self.session.session_id.0,
            kind: self.session.kind,
            liveness: self.liveness,
            is_caller: caller == Some(&self.claim.session),
            note: self.claim.note.map(|n| n.as_str().to_owned()),
            mismatch: self.claim.mismatch,
        }
    }

    /// The time left of this holder's session; `None` for one that cannot be read.
    pub fn time_left(&self, policy: &LivenessPolicy, now: Timestamp) -> Option<TimeLeft> {
        if self.unreadable {
            return None;
        }
        time_left(policy, &self.session, self.liveness, now)
    }
}

/// How long a live session has before its state changes by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeLeft {
    /// A human session expires after a time with no command.
    HumanExpiry(Duration),
    /// An agent is kept from parking until its hold ends.
    Hold(Duration),
    /// An idle agent parks when its idle time reaches the limit.
    Park(Duration),
}

/// The time left of `s`, which has `liveness` at `now`: the expiry of a human, the end of
/// an agent's hold, or the time before an idle agent with an anchor parks. A session that
/// is not live, an active agent that has no hold, and an idle agent with no anchor and no
/// hold have none.
pub fn time_left(
    policy: &LivenessPolicy,
    s: &Session,
    liveness: Liveness,
    now: Timestamp,
) -> Option<TimeLeft> {
    if liveness != Liveness::Live {
        return None;
    }
    if s.kind == HolderKind::Human {
        let idle = now.since(s.last_command_at);
        return Some(TimeLeft::HumanExpiry(
            policy.human_idle_expiry.saturating_sub(idle),
        ));
    }
    if let Some(until) = s.hold_until.filter(|until| *until > now) {
        return Some(TimeLeft::Hold(until.since(now)));
    }
    // An agent with no anchor never parks: it expires by its TTL instead.
    match s.activity {
        Activity::Idle { since } if s.anchor.is_some() => Some(TimeLeft::Park(
            policy.idle_park.saturating_sub(now.since(since)),
        )),
        Activity::Idle { .. } | Activity::Active { .. } => None,
    }
}

/// Whether the anchor process of `s` is alive. A session without an anchor is `Unknown`.
pub fn anchor_status(identity: &dyn ProcessIdentityProbe, s: &Session) -> AnchorStatus {
    match s.anchor.as_ref().map(|a| identity.probe(a)) {
        Some(ProbeResult::Same) => AnchorStatus::Alive,
        Some(ProbeResult::Gone | ProbeResult::Different) => AnchorStatus::Dead,
        Some(ProbeResult::Unreadable) | None => AnchorStatus::Unknown,
    }
}

/// The liveness of `s` now, from its activity and its anchor process.
pub(crate) fn session_liveness(deps: &Deps, s: &Session, now: Timestamp) -> Liveness {
    let anchor = anchor_status(&*deps.identity, s);
    liveness(s, anchor, now, &deps.settings.liveness)
}

/// Every claim on `inst`, live or not, with its session. A missing session counts as
/// Released.
pub fn holders(deps: &Deps, inst: &Instance, now: Timestamp) -> Vec<Holder> {
    inst.holders
        .iter()
        .map(|claim| {
            let (session, liveness, unreadable) = match deps.store.session(&claim.session) {
                Ok(Some(s)) => {
                    let live = session_liveness(deps, &s, now);
                    (s, live, false)
                }
                Ok(None) => (placeholder(claim), Liveness::Released, false),
                // A session that cannot be read must not free the instance it holds.
                Err(_) => (placeholder(claim), Liveness::Live, true),
            };
            Holder {
                claim: claim.clone(),
                session,
                liveness,
                unreadable,
            }
        })
        .collect()
}

/// Whether a holder of `inst` is live.
pub fn has_live_holder(deps: &Deps, inst: &Instance, now: Timestamp) -> bool {
    holders(deps, inst, now).iter().any(Holder::is_live)
}

/// Whether a holder other than `except` is a live human, or may be one. A holder whose
/// session cannot be read counts as human, so that an agent's force fails closed.
pub(crate) fn has_human_holder(
    deps: &Deps,
    inst: &Instance,
    now: Timestamp,
    except: &SessionKey,
) -> bool {
    holders(deps, inst, now)
        .iter()
        .filter(|h| h.claim.session != *except)
        .any(|h| h.unreadable || (h.session.kind == HolderKind::Human && h.is_live()))
}

/// A stand-in for a session whose file cannot be found or read.
fn placeholder(claim: &Claim) -> Session {
    let (session_id, kind) = match &claim.session {
        SessionKey::Id(id) => (id.clone(), HolderKind::Agent),
        SessionKey::Human { uid } => (SessionId(format!("user:{uid}")), HolderKind::Human),
        SessionKey::Anchor { pid, .. } => (SessionId(format!("anchor:{pid}")), HolderKind::Agent),
    };
    Session {
        key: claim.session.clone(),
        label: session_id.0.clone(),
        session_id,
        kind,
        anchor: None,
        activity: Activity::Idle { since: claim.since },
        hold_until: None,
        last_command_at: claim.since,
        cwd: None,
        work_dir: None,
        called_up: false,
    }
}

/// One holder of an instance, ready to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HolderLine {
    pub label: String,
    pub session_id: String,
    pub kind: HolderKind,
    pub liveness: Liveness,
    pub note: Option<String>,
    pub mismatch: Option<Vec<String>>,
    pub is_caller: bool,
}

/// One line per claim on `inst`: the caller's own claim first (marked `is_caller`), then
/// the others in stored order.
pub fn holder_lines(
    deps: &Deps,
    inst: &Instance,
    caller: Option<&SessionKey>,
    now: Timestamp,
) -> Vec<HolderLine> {
    let mut lines: Vec<HolderLine> = holders(deps, inst, now)
        .into_iter()
        .map(|h| h.into_line(caller))
        .collect();
    // The sort is stable, so the others keep their stored order.
    lines.sort_by_key(|l| !l.is_caller);
    lines
}

/// How long a new Starting record may have no supervisor before the reaper counts it as
/// dead: the time `up` and the new supervisor need to record one.
const SUPERVISOR_GRACE: Duration = Duration::from_secs(10);

/// The `ls` and `doctor` warning for a pending record whose group still has members.
pub(crate) fn orphan_warning(inst: &Instance) -> Option<String> {
    inst.orphan_since?;
    let pgid = inst.child_pgid?;
    Some(format!(
        "possible orphan group {pgid} (instance {})",
        inst.id.0
    ))
}

/// The Busy text for an instance whose dead supervisor left a group that is not empty.
/// `here` is true when the instance is in the caller's checkout.
pub(crate) fn waiting_for_group(service: &str, pgid: u32, here: bool) -> String {
    let place = if here { " in this checkout" } else { "" };
    format!("{service}{place} is waiting for process group {pgid} to exit; see timeshare doctor")
}

/// The Busy error for `inst`, whose dead supervisor is not settled yet. `pending` is true
/// when its process group still has members; `checkout` is the caller's checkout.
pub(crate) fn busy_unsettled(inst: &Instance, checkout: &Path, pending: bool) -> AppError {
    AppError::Busy(match inst.child_pgid {
        Some(pgid) if pending => {
            let here = inst.key.checkout == checkout;
            waiting_for_group(&inst.key.service.0, pgid, here)
        }
        _ => format!("{} is still stopping", inst.id.0),
    })
}

/// What [`reap_dead_supervisors`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reaped {
    pub removed: Vec<InstanceId>,
    /// The supervisor is dead and the leader is gone or just killed, but the recorded
    /// process group is not proven empty. The record stays and nothing is signalled,
    /// because the identity of the group's members is unproven. It is never removed while
    /// the group has members, so the orphan
    /// stays findable: `ls` and `doctor` show `possible orphan group <pgid>`, and `up` on
    /// that slot answers Busy. It goes once the group is empty. A record whose leader
    /// still probes Same stays too: it is killed again on every pass.
    pub pending: Vec<InstanceId>,
    /// Left in place because the signal failed.
    pub errors: Vec<(InstanceId, String)>,
    /// Instances whose proven child was sent SIGKILL.
    pub killed: Vec<InstanceId>,
}

impl Reaped {
    /// Pending and failed instances: their supervisor is dead but they are not removed.
    pub(crate) fn unsettled(&self) -> impl Iterator<Item = &InstanceId> {
        self.pending
            .iter()
            .chain(self.errors.iter().map(|(id, _)| id))
    }
}

/// Writes the first `orphan_since` stamp of `inst`, and no later one. The store may refuse
/// to rewrite the record of an older timeshare (`StoreError::Schema`): that is returned as
/// the reason, and the record goes once its group is empty (a delete is allowed).
fn stamp_orphan(
    deps: &Deps,
    inst: &mut Instance,
    now: Timestamp,
) -> Result<Option<String>, AppError> {
    if inst.orphan_since.is_some() {
        return Ok(None);
    }
    inst.orphan_since = Some(now);
    match deps.store.put_instance(inst) {
        Ok(()) => Ok(None),
        Err(e @ StoreError::Schema { .. }) => Ok(Some(e.to_string())),
        Err(e) => Err(e.into()),
    }
}

/// Removes every instance of `project` whose supervisor is not proven alive.
///
/// The child is killed only when its identity is proven; otherwise no process is touched.
/// A group that still has members keeps its record (`pending`): the first such
/// pass stamps `orphan_since`, and the record is removed only when the group is empty. A
/// failed signal, or a record that the store refuses to rewrite (an older schema), is recorded
/// and the next instance is reaped. The caller holds the project
/// lock.
pub fn reap_dead_supervisors(deps: &Deps, project: &ProjectId) -> Result<Reaped, AppError> {
    let now = deps.clock.now();
    let mut reaped = Reaped::default();
    for mut inst in deps.store.instances()? {
        if inst.key.project != *project || inst.state.is_stopped() {
            continue;
        }
        let supervised = inst
            .supervisor
            .as_ref()
            .is_some_and(|s| may_signal(deps.identity.probe(s)));
        // A fresh Starting record without a supervisor: `up` has not recorded the spawned
        // supervisor yet, and the supervisor has not recorded itself yet.
        let booting = inst.state == InstanceState::Starting
            && inst.supervisor.is_none()
            && now.since(inst.started_at) < SUPERVISOR_GRACE;
        if supervised || booting {
            continue;
        }
        if let (Some(child), Some(pgid)) = (inst.child.clone(), inst.child_pgid)
            && may_signal(deps.identity.probe(&child))
        {
            let handle = ChildHandle {
                identity: child,
                pgid,
            };
            match deps.signaller.kill_group(&handle) {
                Ok(()) => reaped.killed.push(inst.id.clone()),
                // The child went away between the probe and the signal.
                Err(SignalError::Unproven) => {}
                Err(e) => {
                    reaped.errors.push((inst.id, e.to_string()));
                    continue;
                }
            }
        }
        if let Some(pgid) = inst.child_pgid
            && !deps.signaller.group_empty(pgid)
        {
            if let Some(refusal) = stamp_orphan(deps, &mut inst, now)? {
                reaped.errors.push((inst.id, refusal));
                continue;
            }
            reaped.pending.push(inst.id);
            continue;
        }
        for ev in [
            InstanceEvent::StopRequested(StopReason::Swept),
            InstanceEvent::GroupEmpty,
        ] {
            inst.apply(ev, now)?;
        }
        deps.store.delete_instance(&inst.id)?;
        for kind in stop_events(&inst, StopReason::Swept) {
            emit_at(deps, &inst, None, kind, now)?;
        }
        reaped.removed.push(inst.id);
    }
    Ok(reaped)
}
