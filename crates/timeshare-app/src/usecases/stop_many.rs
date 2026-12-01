//! `stop --linger` and `stop --every`: stop many instances of a project at once, for a human.

use crate::deps::Deps;
use crate::error::AppError;
use crate::usecases::caller::{load_project, project_instances, touch_session};
use crate::usecases::claims_view::{HolderLine, has_live_holder, holder_lines};
use crate::usecases::dev::{Down, DownReport, DownTarget, down_each, human_caller};
use crate::usecases::stop::request_stop;
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_domain::ids::{Generation, InstanceId, ProjectId};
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
    /// Only these runs (the ones a prompt showed): a later run in the same slot has the same
    /// id and another generation. `None`: every match.
    pub only: Option<BTreeSet<(InstanceId, Generation)>>,
}

/// One instance that `stop_many` would stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub target: DownTarget,
    pub generation: Generation,
    pub holders: Vec<HolderLine>,
}

impl Preview {
    /// The entry of this run in `StopMany::only`.
    pub fn run(&self) -> (InstanceId, Generation) {
        (self.target.instance.clone(), self.generation.clone())
    }
}

/// What `stop_many` would stop, with the holders of each; read-only, no lock.
pub fn stop_many_preview(
    deps: &Deps,
    cwd: &Path,
    req: &StopMany,
) -> Result<Vec<Preview>, AppError> {
    let caller = human_caller(deps, INSTEAD, None)?;
    let key = caller.key();
    let (_, project) = load_project(deps, cwd)?;
    let now = deps.clock.now();
    Ok(project_instances(deps, &project)?
        .into_iter()
        .filter(|i| selected(deps, i, now, &key, req))
        .map(|i| {
            let holders = holder_lines(deps, &i, Some(&key), now);
            let generation = i.generation.clone();
            Preview {
                target: target(i),
                generation,
                holders,
            }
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

    let mut report = DownReport::default();
    down_each(deps, &project, targets, &mut report, |inst| {
        stop_one(deps, now, inst)
    })?;
    Ok(report)
}

fn stop_one(deps: &Deps, now: Timestamp, mut inst: Instance) -> Result<Down, AppError> {
    let reason = if has_live_holder(deps, &inst, now) {
        StopReason::Forced
    } else {
        StopReason::Requested
    };
    request_stop(deps, &mut inst, reason).map(Down::Stopped)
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
        && req.only.as_ref().is_none_or(|only| {
            only.iter()
                .any(|(id, generation)| *id == inst.id && *generation == inst.generation)
        })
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
