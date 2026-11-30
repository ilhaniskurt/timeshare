//! Supervisor requests written under the project lock, at most one per instance.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::process::SignalError;
use crate::ports::store::SupervisorRequest;
use std::collections::BTreeMap;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::{Instance, StopReason};
use timeshare_domain::process::ProcessIdentity;

/// Supervisor requests of one layer, at most one per instance (M-2).
#[derive(Default)]
pub(crate) struct Requests(BTreeMap<InstanceId, (SupervisorRequest, Option<ProcessIdentity>)>);

impl Requests {
    /// Queues `req` for `inst`. A Stop wins over a Restart; two Restarts merge `caps_off`.
    pub(crate) fn queue(&mut self, inst: &Instance, req: SupervisorRequest) {
        use SupervisorRequest::{Restart, Stop};
        let entry = self
            .0
            .entry(inst.id.clone())
            .or_insert_with(|| (req.clone(), inst.supervisor.clone()));
        match (&mut entry.0, req) {
            (Stop { .. }, _) => {}
            (old @ Restart { .. }, new @ Stop { .. }) => *old = new,
            (Restart { caps_off, .. }, Restart { caps_off: more, .. }) => caps_off.extend(more),
        }
    }

    /// The queued Stops and their reasons.
    pub(crate) fn stops(&self) -> Vec<(InstanceId, StopReason)> {
        self.0
            .iter()
            .filter_map(|(id, (req, _))| match req {
                SupervisorRequest::Stop { reason, .. } => Some((id.clone(), *reason)),
                SupervisorRequest::Restart { .. } => None,
            })
            .collect()
    }

    /// Writes every request and notifies its supervisor. One failure does not stop the
    /// others. A failed write gives `Err` (the first one). Failed notifies are returned.
    /// A supervisor that is gone (`Unproven`) is left for the next reap.
    pub(crate) fn send(self, deps: &Deps) -> Result<Vec<AppError>, AppError> {
        let mut write_error = None;
        let mut notify_errors = Vec::new();
        for (id, (req, supervisor)) in self.0 {
            if let Err(e) = deps.store.put_request(&id, &req) {
                write_error.get_or_insert_with(|| AppError::from(e));
                continue;
            }
            let Some(s) = supervisor else {
                continue;
            };
            match deps.signaller.notify_supervisor(&s) {
                Ok(()) | Err(SignalError::Unproven) => {}
                Err(e) => notify_errors.push(e.into()),
            }
        }
        write_error.map_or(Ok(notify_errors), Err)
    }
}
