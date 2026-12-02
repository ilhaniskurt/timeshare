//! `leave`: drop the caller's claims. It never stops anything and writes no request;
//! the supervisor's holder check lets an instance with no live holder linger.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::{CallerHint, CallerIdentity};
use crate::usecases::caller::{
    check_services, drop_claim, load_project, project_instances, touch_session,
};
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::Instance;

/// Which claims `leave` drops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// These services of the project of `cwd`: every instance of them, or with `variant`
    /// only the instances in that variant.
    Services {
        names: Vec<ServiceName>,
        variant: Option<VariantName>,
    },
    /// Every claim of the caller, in every project.
    All,
    /// Every claim of the caller in the project with this id, also on a service that the
    /// config no longer lists. The config is not loaded and `cwd` is not read, so a
    /// `timeshare.toml` that has changed or broken since the caller read it does not change
    /// the target.
    ProjectId(ProjectId),
}

/// Removes the caller's claims and returns the instances it left. A service the caller
/// does not hold is skipped. Each project is locked on its own, never two at once.
pub fn leave(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    target: Target,
) -> Result<Vec<InstanceId>, AppError> {
    let caller = deps.sessions.resolve(hint)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    match target {
        Target::All => leave_all(deps, &caller),
        Target::ProjectId(project) => {
            let _lock = deps.lock.project(&project)?;
            leave_project(deps, &caller, &project, None, None)
        }
        Target::Services { names, variant } => {
            let (loaded, project) = load_project(deps, cwd)?;
            // A held service stays leavable after the config stops listing it.
            let key = caller.key();
            let held: BTreeSet<ServiceName> = project_instances(deps, &project)?
                .into_iter()
                .filter(|i| i.held_by(&key) && in_variant(i, variant.as_ref()))
                .map(|i| i.key.service)
                .collect();
            let unheld: Vec<ServiceName> = names
                .iter()
                .filter(|n| !held.contains(n))
                .cloned()
                .collect();
            check_services(&loaded, &unheld)?;
            let _lock = deps.lock.project(&project)?;
            leave_project(deps, &caller, &project, Some(&names), variant.as_ref())
        }
    }
}

/// Removes every claim of `caller`, in every project, and returns the instances left.
/// It does not touch the caller's session.
pub(crate) fn leave_all(deps: &Deps, caller: &CallerIdentity) -> Result<Vec<InstanceId>, AppError> {
    let key = caller.key();
    let held: BTreeSet<ProjectId> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| i.held_by(&key))
        .map(|i| i.key.project)
        .collect();
    let mut left = Vec::new();
    for project in held {
        let _lock = deps.lock.project(&project)?;
        left.extend(leave_project(deps, caller, &project, None, None)?);
    }
    Ok(left)
}

/// Whether `inst` is in `variant`; without a variant every instance is.
fn in_variant(inst: &Instance, variant: Option<&VariantName>) -> bool {
    variant.is_none_or(|v| inst.key.variant.as_ref() == Some(v))
}

/// Runs under the project lock. It reads the instances again, so a claim that went away
/// since the scan is not reported.
fn leave_project(
    deps: &Deps,
    caller: &CallerIdentity,
    project: &ProjectId,
    services: Option<&[ServiceName]>,
    variant: Option<&VariantName>,
) -> Result<Vec<InstanceId>, AppError> {
    let now = deps.clock.now();
    let mut left = Vec::new();
    for mut inst in deps.store.instances()? {
        let wanted = inst.key.project == *project
            && services.is_none_or(|names| names.contains(&inst.key.service))
            && in_variant(&inst, variant);
        if !wanted {
            continue;
        }
        if drop_claim(deps, caller, &mut inst, now)? {
            left.push(inst.id);
        }
    }
    Ok(left)
}
