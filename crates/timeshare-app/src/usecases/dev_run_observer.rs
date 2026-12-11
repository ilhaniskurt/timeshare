//! The observer of a dev run: it writes each step of `up` into the record.

use crate::deps::Deps;
use crate::error::AppError;
use crate::usecases::up::UpAction;
use crate::usecases::up_observer::{CommittedStep, UpObserver};
use std::cell::RefCell;
use std::collections::BTreeMap;
use timeshare_domain::dev_run::{DevRunEnd, DevRunLine, DevRunRecord, DevRunStep, DevRunVerb};
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::time::Timestamp;

/// Appends the steps of `up` to the record and stores it after each one.
pub(super) struct RunObserver<'a> {
    deps: &'a Deps,
    state: RefCell<ObservedRun>,
}

struct ObservedRun {
    record: DevRunRecord,
    /// The instance and commit time of each committed service.
    committed: BTreeMap<ServiceName, (InstanceId, Timestamp)>,
}

impl<'a> RunObserver<'a> {
    pub(super) fn new(deps: &'a Deps, record: DevRunRecord) -> Self {
        Self {
            deps,
            state: RefCell::new(ObservedRun {
                record,
                committed: BTreeMap::new(),
            }),
        }
    }

    /// Stores the identity, and returns the record as it is then.
    pub(super) fn set_starter(&self, own: ProcessIdentity) -> Result<DevRunRecord, AppError> {
        let mut state = self.state.borrow_mut();
        state.record.starter = Some(own);
        self.deps.dev_runs.put(&state.record)?;
        Ok(state.record.clone())
    }

    fn push(&self, lines: Vec<DevRunLine>) -> Result<(), AppError> {
        let mut state = self.state.borrow_mut();
        state.record.history.extend(lines);
        self.deps.dev_runs.put(&state.record)?;
        Ok(())
    }

    pub(super) fn end(&self, end: DevRunEnd) -> Result<(), AppError> {
        let mut state = self.state.borrow_mut();
        state.record.end = Some((self.deps.clock.now(), end));
        self.deps.dev_runs.put(&state.record)?;
        Ok(())
    }
}

/// How the run got the instance of an `up` action.
const fn verb_of(action: &UpAction) -> DevRunVerb {
    match action {
        UpAction::Joined | UpAction::JoinedDespiteMismatch { .. } => DevRunVerb::Joined,
        UpAction::Started => DevRunVerb::Started,
        UpAction::RestartedCrashed | UpAction::Restarted | UpAction::Reconnected { .. } => {
            DevRunVerb::Restarted
        }
    }
}

impl UpObserver for RunObserver<'_> {
    fn planned(&self, services: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        let lines = services
            .iter()
            .map(|(service, waits_for)| DevRunLine {
                service: service.clone(),
                step: DevRunStep::Planned {
                    waits_for: waits_for.clone(),
                },
            })
            .collect();
        self.push(lines)
    }

    fn committed(&self, step: &CommittedStep) -> Result<(), AppError> {
        let now = self.deps.clock.now();
        self.state
            .borrow_mut()
            .committed
            .insert(step.service.clone(), (step.instance.clone(), now));
        self.push(vec![DevRunLine {
            service: step.service.clone(),
            step: DevRunStep::Committed {
                instance: step.instance.clone(),
                url: step.url.clone(),
                branch: step.branch.clone(),
                verb: verb_of(&step.action),
                started_by: step.started_by.clone(),
            },
        }])
    }

    fn ready(&self, service: &ServiceName, outcome: ReadinessOutcome) -> Result<(), AppError> {
        let known = self.state.borrow().committed.get(service).cloned();
        let (instance, since) = known.ok_or_else(|| {
            AppError::Internal(format!("{} is ready but was never committed", service.0))
        })?;
        let waited = self.deps.clock.now().since(since);
        self.push(vec![DevRunLine {
            service: service.clone(),
            step: DevRunStep::Ready {
                instance,
                outcome,
                after_ms: u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
            },
        }])
    }

    fn waiting(&self, service: &ServiceName, waits_for: &[ServiceName]) -> Result<(), AppError> {
        self.push(vec![DevRunLine {
            service: service.clone(),
            step: DevRunStep::Waiting {
                waits_for: waits_for.to_vec(),
            },
        }])
    }

    fn cancelled(&self) -> Result<bool, AppError> {
        let state = self.state.borrow();
        let (project, id) = (&state.record.project, &state.record.id);
        Ok(self.deps.dev_runs.cancel_requested(project, id)?)
    }
}
