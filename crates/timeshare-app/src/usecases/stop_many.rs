//! `stop --linger` and `stop --every`: stop many instances of a project at once, for a human.

use crate::deps::Deps;
use crate::error::AppError;
use crate::usecases::caller::{load_project, project_instances, touch_session};
use crate::usecases::claims_view::{
    HolderLine, Reaped, has_live_holder, holder_lines, reap_dead_supervisors,
};
use crate::usecases::dev::{DownReport, DownTarget, human_caller};
use crate::usecases::stop::request_stop;
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::instance::{Instance, StopReason};
use timeshare_domain::session::SessionKey;
use timeshare_domain::time::Timestamp;

/// The command an agent uses instead.
const INSTEAD: &str = "stop <service>";

/// Which instances of the project `stop_many` selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The instances that no live session holds.
    Lingering,
    /// Every instance, held or not.
    Every,
}

/// What `stop_many` stops. Instances that are stopping or stopped are never selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopMany {
    pub pick: Pick,
    /// Only the instances that the caller started.
    pub owned: bool,
    /// Only these instances (the ones a prompt showed). `None`: every match.
    pub only: Option<BTreeSet<InstanceId>>,
}

/// What `stop_many` would stop, with the holders of each; read-only, no lock.
pub fn stop_many_preview(
    deps: &Deps,
    cwd: &Path,
    req: &StopMany,
) -> Result<Vec<(DownTarget, Vec<HolderLine>)>, AppError> {
    let caller = human_caller(deps, INSTEAD, None)?;
    let key = caller.key();
    let (_, project) = load_project(deps, cwd)?;
    let now = deps.clock.now();
    Ok(project_instances(deps, &project)?
        .into_iter()
        .filter(|i| selected(deps, i, now, &key, req))
        .map(|i| {
            let lines = holder_lines(deps, &i, Some(&key), now);
            (target(i), lines)
        })
        .collect())
}

/// Stops the instances of the project that `req` selects, under the project lock. Only a
/// human may call it. An instance with a live holder is stopped as Forced, one without as
/// Requested. Other claims stay in the file: the supervisor deletes the instance when it
/// has stopped.
///
/// `project: None` loads the project of `cwd`; `Some` acts on that id and reads no config.
///
/// An instance whose supervisor is gone and that is reaped counts as stopped. An error on
/// one instance becomes a warning (`"<instance>: <error>"`) and the rest are still
/// processed; the first error is returned only when no instance could be processed.
pub fn stop_many(
    deps: &Deps,
    cwd: &Path,
    project: Option<&ProjectId>,
    req: &StopMany,
) -> Result<DownReport, AppError> {
    let caller = human_caller(deps, INSTEAD, None)?;
    let key = caller.key();
    let project = match project {
        Some(project) => project.clone(),
        None => load_project(deps, cwd)?.1,
    };
    let _lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let targets: Vec<DownTarget> = project_instances(deps, &project)?
        .into_iter()
        .filter(|i| selected(deps, i, now, &key, req))
        .map(target)
        .collect();

    // An instance whose supervisor is gone cannot act on a request; reap it instead.
    let reaped = reap_dead_supervisors(deps, &project)?;
    let mut report = DownReport::default();
    let mut processed = 0;
    let mut first_error = None;
    for target in targets {
        let stop = match stop_one(deps, now, &target.instance, &reaped) {
            Ok(stop) => stop,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", target.instance.0));
                first_error.get_or_insert(e);
                continue;
            }
        };
        processed += 1;
        match stop {
            Stop::Stopped(warnings) => {
                report.stopped.push(target);
                report.warnings.extend(warnings);
            }
            Stop::Warned(warning) => report.warnings.push(warning),
            Stop::Gone => {}
        }
    }
    match first_error {
        Some(e) if processed == 0 => Err(e),
        _ => Ok(report),
    }
}

/// What [`stop_one`] did with one instance.
enum Stop {
    Stopped(Vec<String>),
    Warned(String),
    Gone,
}

fn stop_one(
    deps: &Deps,
    now: Timestamp,
    id: &InstanceId,
    reaped: &Reaped,
) -> Result<Stop, AppError> {
    if reaped.removed.contains(id) {
        return Ok(Stop::Stopped(Vec::new()));
    }
    if reaped.unsettled().any(|u| u == id) {
        let warning = format!("{} is still stopping; see timeshare doctor", id.0);
        return Ok(Stop::Warned(warning));
    }
    let Some(mut inst) = deps.store.instance(id)? else {
        return Ok(Stop::Gone);
    };
    let reason = if has_live_holder(deps, &inst, now) {
        StopReason::Forced
    } else {
        StopReason::Requested
    };
    request_stop(deps, &mut inst, reason).map(Stop::Stopped)
}

fn selected(
    deps: &Deps,
    inst: &Instance,
    now: Timestamp,
    caller: &SessionKey,
    req: &StopMany,
) -> bool {
    !inst.state.is_leaving()
        && (!req.owned || inst.starter.as_ref() == Some(caller))
        && req.only.as_ref().is_none_or(|only| only.contains(&inst.id))
        && match req.pick {
            Pick::Lingering => !has_live_holder(deps, inst, now),
            Pick::Every => true,
        }
}

fn target(inst: Instance) -> DownTarget {
    DownTarget {
        service: inst.key.service,
        instance: inst.id,
    }
}
