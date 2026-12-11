//! A detached `dev up`: a record in the store that the starter fills while `up` runs, and
//! that the caller follows or cancels.

use crate::config::Profile;
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::{CallerHint, CallerIdentity};
use crate::usecases::caller::{load_project, touch_session};
use crate::usecases::dev::{
    DEFAULT_PROFILE, find_profile, human_caller, implicit_default, profile_services,
};
use crate::usecases::dev_run_observer::RunObserver;
use crate::usecases::take::Take;
use crate::usecases::up::{UpRequest, up_with};
use crate::usecases::up_observer::{UpObserver, UpOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use timeshare_domain::dev_run::{
    DevRunEnd, DevRunFailure, DevRunId, DevRunLine, DevRunRecord, DevRunStep,
};
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::process::{ProbeResult, ProcessIdentity};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::time::Timestamp;

/// How often `follow_dev_run` reads the record.
const FOLLOW_POLL: Duration = Duration::from_millis(100);

/// How long a run that failed or was cancelled stays after its end, for a follower to read.
const END_KEPT: Duration = Duration::from_secs(10);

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
        views.push(view(DEFAULT_PROFILE, implicit_default()));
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
/// this checkout, and unfinished ones whose recorded starter is proven gone, are deleted;
/// any other run is kept (an unfinished run without a starter identity too, whatever its
/// age: sweep removes it later). `requested` is the dependency closure of the profile, so
/// a cancel by service finds the run before its steps are planned. The record is in the
/// store before the spawn. A spawn that fails ends the record as failed and returns the
/// spawn error, even when that end cannot be written.
pub fn begin_dev_run(
    deps: &Deps,
    cwd: &Path,
    profile: Option<&str>,
    hint: &CallerHint,
) -> Result<DevRun, AppError> {
    let caller = human_caller(deps, "up", hint.label.as_deref())?;
    let name = profile.unwrap_or(DEFAULT_PROFILE);
    let (loaded, project) = load_project(deps, cwd)?;
    let chosen = find_profile(&loaded, name)?;
    let now = deps.clock.now();
    delete_finished_runs(deps, &project, &loaded.checkout.root)?;
    let record = DevRunRecord {
        id: deps.ids.dev_run(),
        project: project.clone(),
        checkout: loaded.checkout.root.clone(),
        cwd: cwd.to_path_buf(),
        profile: name.to_owned(),
        requested: dependency_closure(&loaded, profile_services(&loaded, chosen)),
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
        Err(e) => Err(spawn_failed(deps, record, AppError::from(e))),
    }
}

/// `services` and everything they depend on, by name.
fn dependency_closure(loaded: &LoadedConfig, services: Vec<ServiceName>) -> Vec<ServiceName> {
    let mut all: BTreeSet<ServiceName> = BTreeSet::new();
    let mut pending = services;
    while let Some(service) = pending.pop() {
        if all.insert(service.clone())
            && let Some(config) = loaded.config.services.get(&service)
        {
            pending.extend(config.depends_on.iter().cloned());
        }
    }
    all.into_iter().collect()
}

/// Deletes the failed and cancelled runs of `checkout` that ended more than `END_KEPT` ago
/// (a follower can still read the end of a younger one), and the unfinished ones whose
/// recorded starter is proven gone.
fn delete_finished_runs(deps: &Deps, project: &ProjectId, checkout: &Path) -> Result<(), AppError> {
    let now = deps.clock.now();
    for run in deps.dev_runs.list(project)? {
        let stale = match &run.end {
            Some((at, end)) => *end != DevRunEnd::Succeeded && now.since(*at) > END_KEPT,
            None => starter_is_proven_gone(deps, &run),
        };
        if run.checkout == checkout && stale {
            deps.dev_runs.delete(project, &run.id)?;
        }
    }
    Ok(())
}

/// Ends the record of a run whose spawn failed, and returns `e`: it stays the error to
/// report even when the end cannot be written.
fn spawn_failed(deps: &Deps, record: DevRunRecord, e: AppError) -> AppError {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the spawn error is the one to report; a store error while the end is written has no other place to go"
    )]
    let _ = end_after_spawn_failure(deps, record, &e);
    e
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

/// How the starter of an unfinished run is gone.
#[derive(Clone, Copy)]
enum Death {
    /// The process is proven gone or another one.
    Gone,
    /// No identity was written within the grace, and the process is not proven gone.
    NotStarted,
}

/// Whether the recorded starter of the unfinished `run` is proven gone or another process.
/// A run without a recorded starter is never proven gone, whatever its age.
fn starter_is_proven_gone(deps: &Deps, run: &DevRunRecord) -> bool {
    run.end.is_none()
        && run.starter.as_ref().is_some_and(|own| {
            matches!(
                deps.identity.probe(own),
                ProbeResult::Gone | ProbeResult::Different
            )
        })
}

/// Whether, and how, the starter of the unfinished `run` is gone for a follower. `spawned`
/// is the identity from the spawn: it stands in until the record has its own. The 10 s
/// grace for a missing identity counts here, not for a cancel or a delete, and only when
/// the probe cannot prove the starter alive: a live starter may wait longer than that for
/// the project lock.
fn death_of(
    deps: &Deps,
    run: &DevRunRecord,
    spawned: &ProcessIdentity,
    now: Timestamp,
) -> Option<Death> {
    if run.end.is_some() {
        return None;
    }
    let known = run.starter.as_ref().unwrap_or(spawned);
    match deps.identity.probe(known) {
        ProbeResult::Gone | ProbeResult::Different => Some(Death::Gone),
        ProbeResult::Same => None,
        ProbeResult::Unreadable => {
            (run.starter.is_none() && run.is_dead(None, now)).then_some(Death::NotStarted)
        }
    }
}

/// The starter's side of a dev run: runs the `up` that the record asks for, and writes
/// every step and the end into the record.
///
/// Nothing is written before the run is admitted. The caller must be a human: an agent
/// session, another kind of caller (`AgentSession`) or an identity error is refused without
/// a lock. Then, under the project lock, the record is read again and must have no end
/// (`Usage`) and no starter (`Busy`, whether that starter is alive or not: a run is
/// started once), and the identity of this process is stored before the lock is dropped.
/// Anyone can run `__dev-up` by hand, and two calls can race: a refused call must not
/// touch the record of a run that is live.
///
/// Any error of the `up` ends the run:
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
    let (hint, caller) = admit(deps, &record)?;
    let (run, started) = claim(deps, project, id)?;
    let result = started.and_then(|record| drive(deps, &run, record, hint, &caller));
    let end = match &result {
        Ok(()) => DevRunEnd::Succeeded,
        Err(AppError::Cancelled) => DevRunEnd::Cancelled,
        Err(e) => DevRunEnd::Failed(failure(e)),
    };
    run.end(end)?;
    result
}

/// The caller of the run, resolved under the label of the record. It reads and never
/// writes.
fn admit(deps: &Deps, record: &DevRunRecord) -> Result<(CallerHint, CallerIdentity), AppError> {
    if deps.sessions.agent_session_detected() {
        return Err(AppError::AgentSession { instead: "up" });
    }
    let hint = CallerHint {
        label: Some(record.label.clone()),
        ..CallerHint::default()
    };
    let caller = deps.sessions.resolve(&hint)?;
    if caller.kind != HolderKind::Human {
        return Err(AppError::AgentSession { instead: "up" });
    }
    Ok((hint, caller))
}

/// Takes the run: under the project lock, reads the record again, refuses a run with an end
/// or a starter without a write, and stores the identity of this process. A refusal comes
/// back as the error. The second value is the record with the starter, or why it could not
/// be stored: the run is ended with that error.
fn claim<'a>(
    deps: &'a Deps,
    project: &ProjectId,
    id: &DevRunId,
) -> Result<(RunObserver<'a>, Result<DevRunRecord, AppError>), AppError> {
    let _guard = deps.lock.project(project)?;
    let record = deps
        .dev_runs
        .get(project, id)?
        .ok_or_else(|| AppError::NotFound(format!("dev run '{}'", id.0)))?;
    if record.end.is_some() {
        return Err(AppError::Usage(format!(
            "dev run {} has ended already",
            id.0
        )));
    }
    if record.starter.is_some() {
        return Err(AppError::Busy(format!("dev run {} has a starter", id.0)));
    }
    let run = RunObserver::new(deps, record);
    let started = deps
        .identity
        .own()
        .ok_or_else(|| AppError::Internal("cannot read the identity of the starter".into()))
        .and_then(|own| run.set_starter(own));
    Ok((run, started))
}

/// Runs `up` for `record`, which has the identity of this process, and renews the human
/// session.
fn drive(
    deps: &Deps,
    run: &RunObserver<'_>,
    record: DevRunRecord,
    hint: CallerHint,
    caller: &CallerIdentity,
) -> Result<(), AppError> {
    if run.cancelled()? {
        return Err(AppError::Cancelled);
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
        variant: None,
        env: BTreeMap::new(),
        start_order: BTreeMap::new(),
        no_deps: false,
        hint,
    };
    let options = UpOptions {
        observer: run,
        wait_on_join: true,
    };
    up_with(deps, &req, &options)?;
    touch_session(deps, caller, deps.clock.now())?;
    Ok(())
}

/// The word for a step in a message.
const fn step_word(step: &DevRunStep) -> &'static str {
    match step {
        DevRunStep::Planned { .. } => "planned",
        DevRunStep::Waiting { .. } => "waiting",
        DevRunStep::Committed { .. } => "committed",
        DevRunStep::Ready { .. } => "ready",
    }
}

/// Reports each step of the run once, in order, and returns the finished record.
///
/// The record is read every 100 ms. A step that arrives together with the end is reported
/// before the end is. A run whose starter died, or that has no record any more, is an
/// `Internal` error; the message of a dead starter names the last service and step. A
/// starter that is proven alive is followed without a bound, and one that cannot be probed
/// and has written no identity within 10 s is an error too.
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
        if let Some(death) = death_of(deps, &record, &run.starter, deps.clock.now()) {
            // The starter may have written its end and exited after the read above.
            let last = read_run(deps, run)?;
            report_new(&last, &mut seen, on_line);
            if last.end.is_some() {
                return Ok(last);
            }
            // A starter that wrote its identity since the first read is not late any more.
            let started_since = matches!(death, Death::NotStarted) && last.starter.is_some();
            if !started_since {
                return Err(dead_starter(&last, death));
            }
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

fn dead_starter(record: &DevRunRecord, death: Death) -> AppError {
    let id = &record.id.0;
    let message = match death {
        Death::NotStarted => format!("the starter of dev run {id} has not started within 10 s"),
        Death::Gone => {
            let after = record.history.last().map_or_else(
                || "before its first step".to_owned(),
                |line| format!("after {} {}", line.service.0, step_word(&line.step)),
            );
            format!("the starter of dev run {id} died {after}")
        }
    };
    AppError::Internal(message)
}

/// Asks the unfinished runs of `project` to stop, and returns their ids. A run whose
/// recorded starter is proven gone is skipped: nothing runs. A run without a recorded
/// starter is asked, whatever its age. With `services`, only a run that covers one of them
/// is asked; `None` asks every run.
///
/// It takes no lock. A caller sets the mark first, then takes the project lock and drops its
/// claims: a run that checks the mark under the lock cannot commit a claim after that.
pub fn cancel_dev_runs(
    deps: &Deps,
    project: &ProjectId,
    services: Option<&BTreeSet<ServiceName>>,
) -> Result<Vec<DevRunId>, AppError> {
    let mut asked = Vec::new();
    for run in deps.dev_runs.list(project)? {
        let in_scope = services.is_none_or(|wanted| wanted.iter().any(|s| run.covers(s)));
        if run.end.is_none() && in_scope && !starter_is_proven_gone(deps, &run) {
            deps.dev_runs.request_cancel(project, &run.id)?;
            asked.push(run.id);
        }
    }
    Ok(asked)
}
