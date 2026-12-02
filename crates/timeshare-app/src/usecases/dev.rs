//! `timeshare dev down`, and the follower of a log.

use crate::config::Profile;
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::{CallerHint, CallerIdentity};
use crate::usecases::caller::{drop_claim, load_project, project_instances, touch_session};
use crate::usecases::claims_view::{
    HolderLine, Reaped, has_live_holder, holder_lines, reap_dead_supervisors,
};
use crate::usecases::dev_run::cancel_dev_runs;
use crate::usecases::stop::request_stop;
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{HolderKind, SessionKey};
use timeshare_domain::time::Timestamp;

/// The profile `dev` uses when none is named.
pub(crate) const DEFAULT_PROFILE: &str = "default";

/// Follows an instance's log from a byte offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailLog {
    id: InstanceId,
    offset: u64,
}

impl TailLog {
    /// A follower that starts at the current end of the log. Make it before reading a
    /// tail: a line written in between is then shown twice, not lost.
    pub fn from_end(deps: &Deps, id: &InstanceId) -> Result<Self, AppError> {
        Ok(Self {
            id: id.clone(),
            offset: deps.logs.end_offset(id)?,
        })
    }

    /// The raw bytes written since the last call. After a rotation the log is read again
    /// from the top.
    pub fn poll(&mut self, deps: &Deps) -> Result<Vec<u8>, AppError> {
        let (bytes, end) = deps.logs.read_from(&self.id, self.offset)?;
        self.offset = end;
        Ok(bytes)
    }
}

/// Ends the human claims of the caller on the services of `profile` (every human claim in
/// the project with `all`). An instance with no live holder left stops at once, without
/// a linger. Agent claims are never touched, and an instance that one of them holds is
/// reported as kept.
///
/// Without `all` only the services of the profile are in scope. An instance whose
/// supervisor is gone and that is reaped counts as stopped (as in `stop`); one that is
/// already stopping counts as stopped and gets no second request; a Stopped one is
/// skipped. An error on one instance becomes a warning (`"<instance>: <error>"`) and the
/// rest are still processed. The first error is returned only when no instance could be
/// processed at all.
pub fn dev_down(
    deps: &Deps,
    cwd: &Path,
    profile: Option<&str>,
    all: bool,
) -> Result<DownReport, AppError> {
    let caller = human_caller(deps, "leave", None)?;
    let key = caller.key();
    let (loaded, project) = load_project(deps, cwd)?;
    let wanted: Option<BTreeSet<ServiceName>> = if all {
        None
    } else {
        let chosen = find_profile(&loaded, profile.unwrap_or(DEFAULT_PROFILE))?;
        Some(profile_services(&loaded, chosen).into_iter().collect())
    };

    // The mark comes first: a run that has not committed a layer yet stops before it claims.
    let cancelled = cancel_dev_runs(deps, &project, wanted.as_ref())?;

    let _lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let held: Vec<DownTarget> = project_instances(deps, &project)?
        .into_iter()
        .filter(|i| !i.state.is_stopped())
        .filter(|i| wanted.as_ref().is_none_or(|w| w.contains(&i.key.service)))
        // `dev down` ends the claims on default instances; an instance in a variant is not one.
        .filter(|i| i.key.variant.is_none())
        .filter(|i| i.held_by(&key))
        .map(|i| DownTarget {
            service: i.key.service,
            instance: i.id,
        })
        .collect();

    let mut report = DownReport {
        cancelled,
        ..DownReport::default()
    };
    let outcome = down_each(deps, &project, held, &mut report, |inst| {
        down_one(deps, &caller, now, inst)
    });
    if let Some(wanted) = &wanted {
        report.still_held = still_held(deps, &loaded, &project, wanted, &key)?;
    }
    outcome.map(|()| report)
}

/// The dependencies, direct or indirect, of `wanted` that are out of scope and that `key`
/// still holds on a live instance.
fn still_held(
    deps: &Deps,
    loaded: &LoadedConfig,
    project: &ProjectId,
    wanted: &BTreeSet<ServiceName>,
    key: &SessionKey,
) -> Result<Vec<ServiceName>, AppError> {
    let mut outside = BTreeSet::new();
    let mut pending: Vec<&ServiceName> = wanted.iter().collect();
    while let Some(service) = pending.pop() {
        let Some(config) = loaded.config.services.get(service) else {
            continue;
        };
        for dep in &config.depends_on {
            if !wanted.contains(dep) && outside.insert(dep.clone()) {
                pending.push(dep);
            }
        }
    }
    let held: BTreeSet<ServiceName> = project_instances(deps, project)?
        .into_iter()
        .filter(|i| !i.state.is_stopped() && i.key.variant.is_none() && i.held_by(key))
        .map(|i| i.key.service)
        .collect();
    Ok(outside.intersection(&held).cloned().collect())
}

/// One instance that `dev down` handled, with the name of its service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownTarget {
    pub service: ServiceName,
    pub instance: InstanceId,
}

/// What `dev down` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DownReport {
    /// Ids of the dev runs that were asked to stop.
    pub cancelled: Vec<DevRunId>,
    /// Instances whose supervisor was asked to stop them, or that were reaped.
    pub stopped: Vec<DownTarget>,
    /// Instances that stay up, with the holders that remain.
    pub kept: Vec<(DownTarget, Vec<HolderLine>)>,
    /// Dependencies of the services in scope that are out of scope and that the caller
    /// still holds.
    pub still_held: Vec<ServiceName>,
    /// Problems that did not fail the command.
    pub warnings: Vec<String>,
}

/// What happened to one instance in [`down_each`].
pub(super) enum Down {
    /// Stopped, already stopping or reaped; with the warnings of the stop request.
    Stopped(Vec<String>),
    /// Other live holders remain.
    Kept(Vec<HolderLine>),
    /// Left alone, with the reason.
    Warned(String),
    /// Not in the store any more.
    Gone,
}

/// Ends the caller's claim on one instance, and stops it when no live holder is left.
fn down_one(
    deps: &Deps,
    caller: &CallerIdentity,
    now: Timestamp,
    mut inst: Instance,
) -> Result<Down, AppError> {
    drop_claim(deps, caller, &mut inst, now)?;
    if matches!(inst.state, InstanceState::Stopping { .. }) {
        return Ok(Down::Stopped(Vec::new()));
    }
    if has_live_holder(deps, &inst, now) {
        let lines = holder_lines(deps, &inst, Some(&caller.key()), now);
        return Ok(Down::Kept(lines));
    }
    request_stop(deps, &mut inst, StopReason::Requested).map(Down::Stopped)
}

/// Reaps the dead supervisors of `project`, then runs `down` on the stored instance of
/// each target and fills `report`. A reaped target counts as stopped and one that the
/// reap left unsettled gets a warning; `down` is not called for them. An error on one
/// target becomes a warning (`"<instance>: <error>"`) and the rest are still processed.
/// The first error is returned only when no target could be processed at all.
pub(super) fn down_each(
    deps: &Deps,
    project: &ProjectId,
    targets: Vec<DownTarget>,
    report: &mut DownReport,
    mut down: impl FnMut(Instance) -> Result<Down, AppError>,
) -> Result<(), AppError> {
    // An instance whose supervisor is gone cannot act on a request; reap it instead.
    let reaped = reap_dead_supervisors(deps, project)?;
    let mut processed = 0;
    let mut first_error = None;
    for target in targets {
        let done = match down_target(deps, &target.instance, &reaped, &mut down) {
            Ok(done) => done,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", target.instance.0));
                first_error.get_or_insert(e);
                continue;
            }
        };
        processed += 1;
        match done {
            Down::Stopped(warnings) => {
                report.stopped.push(target);
                report.warnings.extend(warnings);
            }
            Down::Kept(lines) => report.kept.push((target, lines)),
            Down::Warned(warning) => report.warnings.push(warning),
            Down::Gone => {}
        }
    }
    match first_error {
        Some(e) if processed == 0 => Err(e),
        _ => Ok(()),
    }
}

/// Runs `down` on the stored instance `id`, unless the reap already settled it.
fn down_target(
    deps: &Deps,
    id: &InstanceId,
    reaped: &Reaped,
    down: &mut impl FnMut(Instance) -> Result<Down, AppError>,
) -> Result<Down, AppError> {
    if reaped.removed.contains(id) {
        return Ok(Down::Stopped(Vec::new()));
    }
    if reaped.unsettled().any(|u| u == id) {
        let warning = format!("{} is still stopping; see timeshare doctor", id.0);
        return Ok(Down::Warned(warning));
    }
    match deps.store.instance(id)? {
        Some(inst) => down(inst),
        None => Ok(Down::Gone),
    }
}

/// The caller of a command that only a human may run (`dev` commands, `join_instance`,
/// `stop_many`).
/// An agent session, or a caller that is not a human, is refused with `AgentSession` and
/// `instead`, the command an agent uses. The environment check comes first, so nothing else
/// is read. Only a `label` (`--as`) reaches the resolver: a session id in the hint would
/// turn the human into an agent.
pub(super) fn human_caller(
    deps: &Deps,
    instead: &'static str,
    label: Option<&str>,
) -> Result<CallerIdentity, AppError> {
    if deps.sessions.agent_session_detected() {
        return Err(AppError::AgentSession { instead });
    }
    let hint = CallerHint {
        label: label.map(str::to_owned),
        ..CallerHint::default()
    };
    let caller = deps.sessions.resolve(&hint)?;
    if caller.kind != HolderKind::Human {
        return Err(AppError::AgentSession { instead });
    }
    Ok(caller)
}

/// The profile `name`. A config without any profile still has `"default"`: all enabled
/// services, mode `Here` (an empty service list means all enabled services in `up`).
pub(super) fn find_profile(loaded: &LoadedConfig, name: &str) -> Result<Profile, AppError> {
    let profiles = &loaded.config.profiles;
    match profiles.get(name) {
        Some(p) => Ok(p.clone()),
        None if name == DEFAULT_PROFILE && profiles.is_empty() => Ok(implicit_default()),
        None => Err(AppError::NotFound(format!("profile '{name}'"))),
    }
}

/// The `default` of a config without profiles: all enabled services, mode `Here`.
pub(super) fn implicit_default() -> Profile {
    Profile {
        services: Vec::new(),
        mode: Mode::Here,
    }
}

/// The services of `profile`; all enabled ones when it names none.
pub(super) fn profile_services(loaded: &LoadedConfig, profile: Profile) -> Vec<ServiceName> {
    if !profile.services.is_empty() {
        return profile.services;
    }
    loaded
        .config
        .services
        .values()
        .filter(|s| s.enabled)
        .map(|s| s.name.clone())
        .collect()
}
