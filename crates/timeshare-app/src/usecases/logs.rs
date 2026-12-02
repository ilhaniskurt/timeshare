//! `logs`: the tail of an instance's log.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::usecases::caller::{
    check_services, load_project, named, pick_instance, project_instances,
};
use std::path::{Path, PathBuf};
use timeshare_domain::ids::{InstanceId, ServiceName, VariantName};

/// What the caller asked `logs` for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogsRequest {
    pub cwd: PathBuf,
    pub hint: CallerHint,
    pub service: ServiceName,
    /// Read the log of the instance in this variant.
    pub variant: Option<VariantName>,
    /// How many lines, from the end.
    pub lines: usize,
    /// Keep ANSI escape sequences.
    pub raw: bool,
}

/// The last lines of the log of the service (the instance [`log_target`] picks).
/// ANSI escape sequences are removed unless `raw`.
pub fn logs(deps: &Deps, req: &LogsRequest) -> Result<Vec<String>, AppError> {
    let id = log_target(
        deps,
        &req.cwd,
        &req.hint,
        &req.service,
        req.variant.as_ref(),
    )?;
    tail_of(deps, &id, req.lines, req.raw)
}

/// The last `lines` lines of the log of instance `id`, stripped of ANSI unless `raw`.
pub fn tail_of(
    deps: &Deps,
    id: &InstanceId,
    lines: usize,
    raw: bool,
) -> Result<Vec<String>, AppError> {
    let tail = deps.logs.tail(id, lines)?;
    if raw {
        return Ok(tail);
    }
    Ok(tail.iter().map(strip_ansi_escapes::strip_str).collect())
}

/// The instance whose log `logs` reads: the one the caller holds, else this checkout's
/// ordinal 0 with no variant.
pub fn log_target(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    service: &ServiceName,
    variant: Option<&VariantName>,
) -> Result<InstanceId, AppError> {
    let (loaded, project) = load_project(deps, cwd)?;
    check_services(&loaded, std::slice::from_ref(service))?;
    // A caller that cannot be identified holds nothing; reading a log does not need one.
    let key = deps.sessions.resolve(hint).ok().map(|c| c.key());
    let instances = project_instances(deps, &project)?;
    pick_instance(
        &instances,
        service,
        &loaded.checkout.root,
        key.as_ref(),
        variant,
    )
    .map(|i| i.id.clone())
    .ok_or_else(|| {
        AppError::NotFound(format!(
            "no instance of {} to read",
            named(service, variant)
        ))
    })
}
