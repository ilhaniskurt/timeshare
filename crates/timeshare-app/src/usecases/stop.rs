//! `stop`: leave an instance and, when no live holder is left, ask its supervisor to stop it.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::process::SignalError;
use crate::ports::session::CallerHint;
use crate::ports::store::SupervisorRequest;
use crate::usecases::caller::{
    check_services, drop_claim, load_project, named, pick_instance, project_instances,
    touch_session,
};
use crate::usecases::claims_view::{
    HolderLine, busy_unsettled, has_human_holder, has_live_holder, holder_lines,
    reap_dead_supervisors,
};
use crate::usecases::requests::Requests;
use std::path::{Path, PathBuf};
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::{Instance, InstanceEvent, StopReason};
use timeshare_domain::session::{HolderKind, SessionKey};

/// What `stop` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopReport {
    /// Instances whose supervisor was asked to stop them.
    pub stopped: Vec<InstanceId>,
    /// Instances that stay up, with the holders that remain.
    pub kept: Vec<(InstanceId, Vec<HolderLine>)>,
    /// Problems that did not fail the stop, such as a supervisor that could not be notified.
    pub warnings: Vec<String>,
}

/// What the caller asked `stop` for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopRequest {
    pub cwd: PathBuf,
    pub hint: CallerHint,
    pub service: ServiceName,
    /// Stop the instance in this variant.
    pub variant: Option<VariantName>,
    /// Stop it now, even with other holders.
    pub force: bool,
}

/// Stops the service of `req` for the caller, in its variant when it names one. The whole
/// command runs under the project lock.
///
/// Without `force` the caller leaves, and the instance stops only when no live holder is
/// left. With `force` the instance stops now; an agent may not force-stop an instance
/// that a live human holds. A running instance of a service that is no longer in the
/// config can still be stopped. Other claims stay in the file: the supervisor deletes the
/// instance when it has stopped.
pub fn stop(deps: &Deps, req: &StopRequest) -> Result<StopReport, AppError> {
    let (service, force) = (&req.service, req.force);
    let caller = deps.sessions.resolve(&req.hint)?;
    let key = caller.key();
    let (loaded, project) = load_project(deps, &req.cwd)?;
    let _lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    // A service removed from the config stays stoppable while an instance of it runs.
    let found =
        resolve_instance(deps, &project, req, &loaded.checkout.root, &key).map_err(|e| {
            check_services(&loaded, std::slice::from_ref(service))
                .err()
                .unwrap_or(e)
        })?;
    let id = found.id.clone();
    let mut report = StopReport::default();

    // An instance with no live supervisor cannot act on a request; reap it instead.
    let reaped = reap_dead_supervisors(deps, &project)?;
    if reaped.removed.contains(&id) {
        report.stopped.push(id);
        return Ok(report);
    }
    if reaped.unsettled().any(|u| *u == id) {
        let pending = reaped.pending.contains(&id);
        return Err(busy_unsettled(&found, &loaded.checkout.root, pending));
    }
    let mut inst = deps
        .store
        .instance(&id)?
        .ok_or_else(|| AppError::NotFound(format!("{} is already gone", id.0)))?;

    if force && caller.kind == HolderKind::Agent && has_human_holder(deps, &inst, now, &key) {
        return Err(AppError::Forbidden(format!(
            "{} is held by a human; agents cannot force-stop it",
            service.0
        )));
    }
    // The record of an older timeshare takes no write, so the claim stays in it; the holder
    // rules below count it as dropped, and a stop ends the instance with the record.
    let refused = match drop_claim(deps, &caller, &mut inst, now) {
        Err(e) if is_older_schema(&e) => Some(e),
        Err(e) => return Err(e),
        Ok(_) => None,
    };
    if !force && has_live_holder(deps, &inst, now) {
        if let Some(e) = refused {
            return Err(e);
        }
        let lines = holder_lines(deps, &inst, Some(&key), now);
        report.kept.push((id, lines));
        return Ok(report);
    }
    let reason = if force {
        StopReason::Forced
    } else {
        StopReason::Requested
    };
    report.warnings = request_stop(deps, &mut inst, reason)?;
    report.stopped.push(id);
    Ok(report)
}

/// The instance of the service of `req` in `project` that [`pick_instance`] picks.
fn resolve_instance(
    deps: &Deps,
    project: &ProjectId,
    req: &StopRequest,
    checkout: &Path,
    key: &SessionKey,
) -> Result<Instance, AppError> {
    let (service, variant) = (&req.service, req.variant.as_ref());
    let instances = project_instances(deps, project)?;
    pick_instance(&instances, service, checkout, Some(key), variant)
        .cloned()
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "no instance of {} to stop",
                named(service, variant)
            ))
        })
}

/// Whether `e` says that an instance record of an older schema was not written.
pub(crate) fn is_older_schema(e: &AppError) -> bool {
    matches!(e, AppError::StateSchema { found, ours } if found < ours)
}

/// Writes the Stop request, stores `inst` as Stopping, and notifies the supervisor.
/// Returns one warning for each notify that failed (other than for a supervisor that is
/// gone).
///
/// The store writes nothing for the record of an older timeshare, whose supervisor could not
/// read it. Then the supervisor gets SIGTERM, a full stop for it, and nothing is written:
/// [`terminate_older`].
pub(crate) fn request_stop(
    deps: &Deps,
    inst: &mut Instance,
    reason: StopReason,
) -> Result<Vec<String>, AppError> {
    let mut requests = Requests::default();
    requests.queue(
        inst,
        SupervisorRequest::Stop {
            generation: inst.generation.clone(),
            reason,
        },
    );
    let notify_errors = match requests.send(deps) {
        Err(e) if is_older_schema(&e) => return terminate_older(deps, inst, e),
        sent => sent?,
    };
    inst.apply(InstanceEvent::StopRequested(reason), deps.clock.now())?;
    deps.store.put_instance(inst)?;
    Ok(notify_errors
        .into_iter()
        .map(|e| format!("could not notify the supervisor of {}: {e}", inst.id.0))
        .collect())
}

/// Ends the instance of an older timeshare, whose record `refused`: SIGTERM to its supervisor,
/// which stops the child and deletes its own record. A supervisor that is not proven gets no
/// signal, and the caller gets `refused`.
fn terminate_older(
    deps: &Deps,
    inst: &Instance,
    refused: AppError,
) -> Result<Vec<String>, AppError> {
    let Some(supervisor) = &inst.supervisor else {
        return Err(refused);
    };
    match deps.signaller.terminate_supervisor(supervisor) {
        Ok(()) => Ok(Vec::new()),
        Err(SignalError::Unproven) => Err(refused),
        Err(e) => Err(e.into()),
    }
}
