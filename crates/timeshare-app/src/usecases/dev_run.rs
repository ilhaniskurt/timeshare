//! A detached `dev up`: a record in the store that the starter fills while `up` runs, and
//! that the caller follows or cancels.

use crate::config::Profile;
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::CallerHint;
use crate::usecases::caller::{load_project, touch_session};
use crate::usecases::dev::{DEFAULT_PROFILE, find_profile, human_caller, profile_services};
use crate::usecases::take::Take;
use crate::usecases::up::{UpAction, UpRequest, up_with};
use crate::usecases::up_observer::{CommittedStep, UpObserver, UpOptions};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use timeshare_domain::dev_run::{
    DevRunEnd, DevRunFailure, DevRunId, DevRunLine, DevRunRecord, DevRunStep, DevRunVerb,
};
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::process::{ProbeResult, ProcessIdentity};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::time::Timestamp;

/// How often `follow_dev_run` reads the record.
const FOLLOW_POLL: Duration = Duration::from_millis(100);

/// A dev run that `begin_dev_run` started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevRun {
    pub project: ProjectId,
    pub id: DevRunId,
    /// The process the spawner started. The record has the starter's own identity later.
    pub starter: ProcessIdentity,
}

/// A profile as `dev` offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileView {
    pub name: String,
    pub services: Vec<ServiceName>,
    pub mode: Mode,
}

/// The profiles of the config: `default` first, then by name. A config with no profile
/// has the implicit `default`.
pub fn profiles(loaded: &LoadedConfig) -> Vec<ProfileView> {
    let declared = &loaded.config.profiles;
    let view = |name: &str, profile: Profile| ProfileView {
        name: name.to_owned(),
        mode: profile.mode,
        services: profile_services(loaded, profile),
    };
    let mut views = Vec::new();
    if declared.is_empty() {
        let implicit = Profile {
            services: Vec::new(),
            mode: Mode::Here,
        };
        views.push(view(DEFAULT_PROFILE, implicit));
    }
    if let Some(default) = declared.get(DEFAULT_PROFILE) {
        views.push(view(DEFAULT_PROFILE, default.clone()));
    }
    views.extend(
        declared
            .iter()
            .filter(|(name, _)| name.as_str() != DEFAULT_PROFILE)
            .map(|(name, profile)| view(name, profile.clone())),
    );
    views
}

/// Writes the record of a new dev run and starts its starter.
///
/// An agent session is refused first, before anything is read. Failed and cancelled runs of
/// this checkout, and those whose starter died, are deleted; a run that may still go on is
/// kept. The record is in the store before the spawn. A spawn that fails ends the record as
/// failed and returns the error.
pub fn begin_dev_run(deps: &Deps, cwd: &Path, profile: Option<&str>) -> Result<DevRun, AppError> {
    let caller = human_caller(deps)?;
    let name = profile.unwrap_or(DEFAULT_PROFILE);
    let (loaded, project) = load_project(deps, cwd)?;
    let chosen = find_profile(&loaded, name)?;
    let now = deps.clock.now();
    delete_finished_runs(deps, &project, &loaded.checkout.root, now)?;
    let record = DevRunRecord {
        id: deps.ids.dev_run(),
        project: project.clone(),
        checkout: loaded.checkout.root.clone(),
        cwd: cwd.to_path_buf(),
        profile: name.to_owned(),
        requested: profile_services(&loaded, chosen),
        label: caller.label,
        created_at: now,
        starter: None,
        history: Vec::new(),
        end: None,
    };
    deps.dev_runs.put(&record)?;
    match deps.spawner.spawn_dev_run(&project, &record.id) {
        Ok(starter) => Ok(DevRun {
            project,
            id: record.id,
            starter,
        }),
        Err(e) => {
            let e = AppError::from(e);
            end_after_spawn_failure(deps, record, &e)?;
            Err(e)
        }
    }
}

/// Deletes the failed and cancelled runs of `checkout`, and the unfinished ones whose
/// starter is gone.
fn delete_finished_runs(
    deps: &Deps,
    project: &ProjectId,
    checkout: &Path,
    now: Timestamp,
) -> Result<(), AppError> {
    for run in deps.dev_runs.list(project)? {
        let stale = match &run.end {
            Some((_, end)) => *end != DevRunEnd::Succeeded,
            None => starter_is_dead(deps, &run, None, now),
        };
        if run.checkout == checkout && stale {
            deps.dev_runs.delete(project, &run.id)?;
        }
    }
    Ok(())
}

/// The starter may have written steps already, so the stored record is the base.
fn end_after_spawn_failure(
    deps: &Deps,
    record: DevRunRecord,
    e: &AppError,
) -> Result<(), AppError> {
    let mut stored = deps
        .dev_runs
        .get(&record.project, &record.id)?
        .unwrap_or(record);
    stored.end = Some((deps.clock.now(), DevRunEnd::Failed(plain_failure(e))));
    deps.dev_runs.put(&stored)?;
    Ok(())
}

fn plain_failure(e: &AppError) -> DevRunFailure {
    DevRunFailure {
        code: e.code().to_owned(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        text: e.to_string(),
        hint_commands: e.hint_commands(),
    }
}

/// Whether the starter of the unfinished `run` is gone. `spawned` is the identity from the
/// spawn: it stands in until the record has its own, and proves death at once.
fn starter_is_dead(
    deps: &Deps,
    run: &DevRunRecord,
    spawned: Option<&ProcessIdentity>,
    now: Timestamp,
) -> bool {
    if run.end.is_some() {
        return false;
    }
    match (&run.starter, spawned) {
        (Some(own), _) => run.is_dead(Some(deps.identity.probe(own)), now),
        (None, Some(spawned)) => {
            matches!(
                deps.identity.probe(spawned),
                ProbeResult::Gone | ProbeResult::Different
            ) || run.is_dead(None, now)
        }
        (None, None) => run.is_dead(None, now),
    }
}

/// The starter's side of a dev run: runs the `up` that the record asks for, and writes
/// every step and the end into the record.
///
/// The starter's identity goes into the record first. Any error of the `up` ends the run:
/// `Cancelled` as cancelled, another as failed with what `failure` makes of it. The error is
/// returned too. A store error while the end is written is returned instead. A panic ends
/// nothing: the dead starter is what the follower sees.
pub fn execute_dev_run(
    deps: &Deps,
    project: &ProjectId,
    id: &DevRunId,
    failure: &dyn Fn(&AppError) -> DevRunFailure,
) -> Result<(), AppError> {
    let record = deps
        .dev_runs
        .get(project, id)?
        .ok_or_else(|| AppError::NotFound(format!("dev run '{}'", id.0)))?;
    let run = RunObserver::new(deps, record);
    let result = drive(deps, &run);
    let end = match &result {
        Ok(()) => DevRunEnd::Succeeded,
        Err(AppError::Cancelled) => DevRunEnd::Cancelled,
        Err(e) => DevRunEnd::Failed(failure(e)),
    };
    run.end(end)?;
    result
}

/// Records the identity, runs `up` for the record, and renews the human session.
fn drive(deps: &Deps, run: &RunObserver<'_>) -> Result<(), AppError> {
    let own = deps
        .identity
        .own()
        .ok_or_else(|| AppError::Internal("cannot read the identity of the starter".into()))?;
    let record = run.set_starter(own)?;
    let hint = CallerHint {
        label: Some(record.label),
        ..CallerHint::default()
    };
    let caller = deps.sessions.resolve(&hint)?;
    if caller.kind != HolderKind::Human {
        return Err(AppError::AgentSession);
    }
    let (loaded, _) = load_project(deps, &record.cwd)?;
    let chosen = find_profile(&loaded, &record.profile)?;
    let req = UpRequest {
        cwd: record.cwd,
        services: chosen.services,
        mode: chosen.mode,
        shared_deps: false,
        take: Take::default(),
        note: None,
        hint,
    };
    let options = UpOptions {
        observer: run,
        wait_on_join: true,
    };
    up_with(deps, &req, &options)?;
    touch_session(deps, &caller, deps.clock.now())?;
    Ok(())
}

/// Appends the steps of `up` to the record and stores it after each one.
struct RunObserver<'a> {
    deps: &'a Deps,
    state: RefCell<ObservedRun>,
}

struct ObservedRun {
    record: DevRunRecord,
    /// The instance and commit time of each committed service.
    committed: BTreeMap<ServiceName, (InstanceId, Timestamp)>,
}

impl<'a> RunObserver<'a> {
    fn new(deps: &'a Deps, record: DevRunRecord) -> Self {
        Self {
            deps,
            state: RefCell::new(ObservedRun {
                record,
                committed: BTreeMap::new(),
            }),
        }
    }

    /// Stores the identity, and returns the record as it is then.
    fn set_starter(&self, own: ProcessIdentity) -> Result<DevRunRecord, AppError> {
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

    fn end(&self, end: DevRunEnd) -> Result<(), AppError> {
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
        UpAction::RestartedCrashed | UpAction::Restarted => DevRunVerb::Restarted,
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

    fn cancelled(&self) -> Result<bool, AppError> {
        let state = self.state.borrow();
        let (project, id) = (&state.record.project, &state.record.id);
        Ok(self.deps.dev_runs.cancel_requested(project, id)?)
    }
}

/// The word for a step in a message.
const fn step_word(step: &DevRunStep) -> &'static str {
    match step {
        DevRunStep::Planned { .. } => "planned",
        DevRunStep::Committed { .. } => "committed",
        DevRunStep::Ready { .. } => "ready",
    }
}

/// Reports each step of the run once, in order, and returns the finished record.
///
/// The record is read every 100 ms. A step that arrives together with the end is reported
/// before the end is. A run whose starter died, or that has no record any more, is an
/// `Internal` error; the message of a dead starter names the last service and step.
pub fn follow_dev_run(
    deps: &Deps,
    run: &DevRun,
    on_line: &mut dyn FnMut(&DevRunLine),
) -> Result<DevRunRecord, AppError> {
    let mut seen = 0;
    loop {
        let record = read_run(deps, run)?;
        report_new(&record, &mut seen, on_line);
        if record.end.is_some() {
            return Ok(record);
        }
        if starter_is_dead(deps, &record, Some(&run.starter), deps.clock.now()) {
            // The starter may have written its end and exited after the read above.
            let last = read_run(deps, run)?;
            report_new(&last, &mut seen, on_line);
            if last.end.is_some() {
                return Ok(last);
            }
            return Err(dead_starter(&last));
        }
        deps.clock.sleep(FOLLOW_POLL);
    }
}

fn read_run(deps: &Deps, run: &DevRun) -> Result<DevRunRecord, AppError> {
    deps.dev_runs
        .get(&run.project, &run.id)?
        .ok_or_else(|| AppError::Internal(format!("dev run {} has no record any more", run.id.0)))
}

fn report_new(record: &DevRunRecord, seen: &mut usize, on_line: &mut dyn FnMut(&DevRunLine)) {
    for line in record.history.iter().skip(*seen) {
        on_line(line);
    }
    *seen = record.history.len();
}

fn dead_starter(record: &DevRunRecord) -> AppError {
    let after = record.history.last().map_or_else(
        || "before its first step".to_owned(),
        |line| format!("after {} {}", line.service.0, step_word(&line.step)),
    );
    AppError::Internal(format!(
        "the starter of dev run {} died {after}",
        record.id.0
    ))
}

/// Asks the unfinished runs of `project` to stop, and returns their ids. A run whose
/// starter is gone is skipped: nothing runs. With `services`, only a run that covers one of
/// them is asked; `None` asks every run.
///
/// It takes no lock. A caller sets the mark first, then takes the project lock and drops its
/// claims: a run that checks the mark under the lock cannot commit a claim after that.
pub fn cancel_dev_runs(
    deps: &Deps,
    project: &ProjectId,
    services: Option<&BTreeSet<ServiceName>>,
) -> Result<Vec<DevRunId>, AppError> {
    let now = deps.clock.now();
    let mut asked = Vec::new();
    for run in deps.dev_runs.list(project)? {
        let in_scope = services.is_none_or(|wanted| wanted.iter().any(|s| run.covers(s)));
        if run.end.is_none() && in_scope && !starter_is_dead(deps, &run, None, now) {
            deps.dev_runs.request_cancel(project, &run.id)?;
            asked.push(run.id);
        }
    }
    Ok(asked)
}
