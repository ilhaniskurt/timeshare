//! What a caller can watch and cancel while `up` runs.

use crate::error::AppError;
use crate::usecases::up::UpAction;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::ReadinessOutcome;

/// The warning of a service that listens but does not answer yet.
pub const LISTENING_WARNING: &str = "listening but not answering yet";

/// One service after its layer is committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedStep {
    pub service: ServiceName,
    pub instance: InstanceId,
    pub url: String,
    pub branch: Option<String>,
    pub action: UpAction,
    /// The label of the session that started a joined instance. None otherwise.
    pub started_by: Option<String>,
}

/// Called by `up_with` as it runs. An error from a method ends the `up` with that error.
pub trait UpObserver {
    /// Every service in start order, with the services of this plan it waits for.
    /// Called once, under the first project lock.
    fn planned(&self, services: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError>;
    fn committed(&self, step: &CommittedStep) -> Result<(), AppError>;
    /// Called once per service, when its readiness is known.
    fn ready(&self, service: &ServiceName, outcome: ReadinessOutcome) -> Result<(), AppError>;
    /// Called once per instance of the wait, at the first poll that finds it held for other
    /// builds. `waits_for` has the services of its blockers, deduplicated, in name order.
    fn waiting(&self, service: &ServiceName, waits_for: &[ServiceName]) -> Result<(), AppError>;
    /// Whether the caller wants `up` to stop. Checked under the project lock before each
    /// layer is committed, and on each turn of the readiness wait.
    fn cancelled(&self) -> Result<bool, AppError>;
}

/// Observes nothing and is never cancelled.
pub struct Silent;

impl UpObserver for Silent {
    fn planned(&self, _services: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        Ok(())
    }
    fn committed(&self, _step: &CommittedStep) -> Result<(), AppError> {
        Ok(())
    }
    fn ready(&self, _service: &ServiceName, _outcome: ReadinessOutcome) -> Result<(), AppError> {
        Ok(())
    }
    fn waiting(&self, _service: &ServiceName, _waits_for: &[ServiceName]) -> Result<(), AppError> {
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}

/// How `up_with` differs from a plain `up`.
pub struct UpOptions<'a> {
    pub observer: &'a dyn UpObserver,
    /// Wait for a joined instance that is still starting, as for one this `up` started.
    pub wait_on_join: bool,
}
