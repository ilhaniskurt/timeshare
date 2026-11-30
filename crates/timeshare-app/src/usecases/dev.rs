//! `timeshare dev`: attach a human to a profile, follow a log, and detach with `dev down`.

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
use crate::usecases::take::Take;
use crate::usecases::up::{UpRequest, up};
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::{InstanceState, StopReason};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::time::Timestamp;

/// The profile `dev` uses when none is named.
pub(crate) const DEFAULT_PROFILE: &str = "default";

/// What `dev_attach` started or joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevSession {
    pub profile: String,
    /// Service, instance and URL, dependencies first.
    pub services: Vec<(ServiceName, InstanceId, String)>,
}

/// Starts or joins the services of `profile` (default `"default"`) as the human caller.
///
/// It runs `up` with the profile's services and mode, so resolution, readiness and every
/// `up` error (a fingerprint mismatch, for one) come back unchanged. A config without
/// any profile gives `"default"` all enabled services in mode `Here`. An agent session
/// is refused with `AgentSession` before anything is read. The human session is touched,
/// which renews the 12 hour claim expiry.
pub fn dev_attach(deps: &Deps, cwd: &Path, profile: Option<&str>) -> Result<DevSession, AppError> {
    let caller = human_caller(deps)?;
    let name = profile.unwrap_or(DEFAULT_PROFILE);
    let (loaded, _) = load_project(deps, cwd)?;
    let chosen = find_profile(&loaded, name)?;
    let req = UpRequest {
        cwd: cwd.to_path_buf(),
        services: chosen.services,
        mode: chosen.mode,
        shared_deps: false,
        take: Take::default(),
        note: None,
        hint: CallerHint::default(),
    };
    let report = up(deps, &req)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    Ok(DevSession {
        profile: name.to_owned(),
        services: report
            .services
            .into_iter()
            .map(|s| (s.service, s.instance, s.url))
            .collect(),
    })
}

/// Follows an instance's log from a byte offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailLog {
    id: InstanceId,
    offset: u64,
}

impl TailLog {
    /// The last `lines` lines, lossily decoded and newline-terminated, and a follower that
    /// continues after them. A line still being written may arrive split between the
    /// replay and the first poll.
    pub fn replay(deps: &Deps, id: &InstanceId, lines: usize) -> Result<(Vec<u8>, Self), AppError> {
        let follower = Self::from_end(deps, id)?;
        let mut bytes = Vec::new();
        for line in deps.logs.tail(id, lines)? {
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        Ok((bytes, follower))
    }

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
    let caller = human_caller(deps)?;
    let key = caller.key();
    let (loaded, project) = load_project(deps, cwd)?;
    let wanted: Option<BTreeSet<ServiceName>> = if all {
        None
    } else {
        let chosen = find_profile(&loaded, profile.unwrap_or(DEFAULT_PROFILE))?;
        Some(profile_services(&loaded, chosen).into_iter().collect())
    };

    // The mark comes first: a run that has not committed a layer yet stops before it claims.
    cancel_dev_runs(deps, &project, wanted.as_ref())?;

    let _lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let held: Vec<DownTarget> = project_instances(deps, &project)?
        .into_iter()
        .filter(|i| !i.state.is_stopped())
        .filter(|i| wanted.as_ref().is_none_or(|w| w.contains(&i.key.service)))
        .filter(|i| i.held_by(&key))
        .map(|i| DownTarget {
            service: i.key.service,
            instance: i.id,
        })
        .collect();

    // An instance whose supervisor is gone cannot act on a request; reap it instead.
    let reaped = reap_dead_supervisors(deps, &project)?;
    let mut report = DownReport::default();
    let mut processed = 0;
    let mut first_error = None;
    for target in held {
        let down = match down_one(deps, &caller, now, &target.instance, &reaped) {
            Ok(down) => down,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", target.instance.0));
                first_error.get_or_insert(e);
                continue;
            }
        };
        processed += 1;
        match down {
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
        _ => Ok(report),
    }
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
    /// Instances whose supervisor was asked to stop them, or that were reaped.
    pub stopped: Vec<DownTarget>,
    /// Instances that stay up, with the holders that remain.
    pub kept: Vec<(DownTarget, Vec<HolderLine>)>,
    /// Problems that did not fail the command.
    pub warnings: Vec<String>,
}

/// What [`down_one`] did with one instance.
enum Down {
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
    id: &InstanceId,
    reaped: &Reaped,
) -> Result<Down, AppError> {
    if reaped.removed.contains(id) {
        return Ok(Down::Stopped(Vec::new()));
    }
    if reaped.unsettled().any(|u| u == id) {
        let warning = format!("{} is still stopping; see timeshare doctor", id.0);
        return Ok(Down::Warned(warning));
    }
    let Some(mut inst) = deps.store.instance(id)? else {
        return Ok(Down::Gone);
    };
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

/// The caller of a `dev` command. An agent session, or a caller that is not a human, is
/// refused. The environment check comes first, so nothing else is read.
pub(super) fn human_caller(deps: &Deps) -> Result<CallerIdentity, AppError> {
    if deps.sessions.agent_session_detected() {
        return Err(AppError::AgentSession);
    }
    let caller = deps.sessions.resolve(&CallerHint::default())?;
    if caller.kind != HolderKind::Human {
        return Err(AppError::AgentSession);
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
