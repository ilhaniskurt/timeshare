//! `sweep`: tidy up what dead sessions and dead supervisors left behind.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::store::StoreError;
use crate::usecases::caller::{delete_session, emit_at, record_left};
use crate::usecases::claims_view::{Holder, holders, reap_dead_supervisors, session_liveness};
use std::collections::BTreeSet;
use std::time::Duration;
use timeshare_domain::dev_run::DevRunRecord;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::session::Liveness;
use timeshare_domain::telemetry::{Fact, ReapKind};
use timeshare_domain::time::Timestamp;

/// A log with no instance is deleted when it is older than this.
const LOG_MAX_AGE: Duration = Duration::from_hours(168);

/// A dev run record is deleted this long after its end, or after its creation when its
/// starter is dead.
const DEV_RUN_MAX_AGE: Duration = Duration::from_hours(1);

/// What `sweep` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub released_sessions: usize,
    /// Instances removed because their supervisor was dead.
    pub reaped: Vec<InstanceId>,
    /// Instances whose proven child was killed.
    pub killed_orphans: Vec<InstanceId>,
    /// Logs deleted: one per instance, whatever its rotated copies.
    pub deleted_files: usize,
    /// Dev run records deleted, each with its cancel mark.
    pub deleted_dev_runs: usize,
    /// Possible orphan groups and instances that could not be reaped.
    pub warnings: Vec<String>,
}

/// Reaps dead supervisors, drops the claims of released sessions and deletes those
/// sessions, deletes old logs and old dev run records and forgets expired bad ports.
///
/// Each project is locked on its own, never two at once. Dropping a claim stops nothing:
/// the supervisor's holder check lets an instance with no live holder linger.
pub fn sweep(deps: &Deps) -> Result<SweepReport, AppError> {
    let mut report = SweepReport::default();
    let projects: BTreeSet<ProjectId> = deps
        .store
        .instances()?
        .into_iter()
        .map(|i| i.key.project)
        .collect();
    for project in projects {
        let _lock = deps.lock.project(&project)?;
        let reaped = reap_dead_supervisors(deps, &project)?;
        record_reaps(deps, &project, reaped.removed.len(), reaped.killed.len());
        report.reaped.extend(reaped.removed);
        report.killed_orphans.extend(reaped.killed);
        report.warnings.extend(
            reaped
                .errors
                .into_iter()
                .map(|(id, e)| format!("could not reap {}: {e}", id.0)),
        );
        let unwritable = drop_released_claims(deps, &project)?;
        report.warnings.extend(unwritable);
    }
    report.released_sessions = delete_released_sessions(deps)?;
    report.deleted_files = delete_old_logs(deps)?;
    report.deleted_dev_runs = delete_old_dev_runs(deps, &mut report.warnings);
    {
        // The bad-port list is machine-global: it is written under the ports lock.
        let _ports = deps.lock.ports()?;
        deps.store.purge_bad_ports(deps.clock.now())?;
    }
    Ok(report)
}

/// With telemetry on, records one `Reaped` per removed instance and per killed orphan.
fn record_reaps(deps: &Deps, project: &ProjectId, dead: usize, orphans: usize) {
    let facts: Vec<Fact> = [(ReapKind::Dead, dead), (ReapKind::Orphan, orphans)]
        .into_iter()
        .flat_map(|(kind, n)| std::iter::repeat_n(Fact::Reaped { kind }, n))
        .collect();
    deps.record(project, &facts);
}

/// Removes the claims of Released holders from the project's instances. The caller holds
/// the project lock. A record that the store refuses to rewrite (`StoreError::Schema`: an
/// older timeshare may still run the instance) keeps its claims; each one is a warning.
fn drop_released_claims(deps: &Deps, project: &ProjectId) -> Result<Vec<String>, AppError> {
    let mut warnings = Vec::new();
    let now = deps.clock.now();
    for mut inst in deps.store.instances()? {
        if inst.key.project != *project || inst.state.is_stopped() {
            continue;
        }
        let released: Vec<Holder> = holders(deps, &inst, now)
            .into_iter()
            .filter(|h| h.liveness == Liveness::Released)
            .collect();
        if released.is_empty() {
            continue;
        }
        inst.holders
            .retain(|c| !released.iter().any(|gone| gone.claim.session == c.session));
        match deps.store.put_instance(&inst) {
            Ok(()) => {}
            Err(e @ StoreError::Schema { .. }) => {
                warnings.push(format!(
                    "could not drop the released claims of {}: {e}",
                    inst.id.0
                ));
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        for gone in &released {
            record_left(deps, &inst, &gone.claim, now);
        }
        for gone in released {
            let actor = Some((gone.claim.session, gone.session.label));
            emit_at(deps, &inst, actor, EventKind::HolderLeft, now)?;
        }
    }
    Ok(warnings)
}

/// Deletes every session that is Released now. Each is judged again under the sessions
/// lock, so a session that a command renewed meanwhile stays.
fn delete_released_sessions(deps: &Deps) -> Result<usize, AppError> {
    let mut deleted = 0;
    for session in deps.store.sessions()? {
        let now = deps.clock.now();
        let released = |s: &_| session_liveness(deps, s, now) == Liveness::Released;
        if delete_session(deps, &session.key, released)? {
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Deletes the logs older than [`LOG_MAX_AGE`] that no instance owns.
fn delete_old_logs(deps: &Deps) -> Result<usize, AppError> {
    let now = deps.clock.now();
    let mut deleted = 0;
    for (id, modified) in deps.logs.list()? {
        // Read the instance last, to shorten the window in which one starts with this id.
        if now.since(modified) > LOG_MAX_AGE && deps.store.instance(&id)?.is_none() {
            deps.logs.delete(&id, modified)?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Deletes the dev run records that ended, or whose starter died, at least
/// [`DEV_RUN_MAX_AGE`] ago, and returns how many. It takes no project lock: a record of a
/// starter that may run is never deleted, and a dead starter writes nothing more. A record
/// is read again right before its delete and goes only if it is still due.
///
/// A failure is a line in `warnings`, and the rest goes on: a dev run problem must not
/// stop the sweep or lose its report.
fn delete_old_dev_runs(deps: &Deps, warnings: &mut Vec<String>) -> usize {
    let now = deps.clock.now();
    let runs = match deps.dev_runs.list_all() {
        Ok(runs) => runs,
        Err(e) => {
            warnings.push(format!("could not list dev runs: {e}"));
            return 0;
        }
    };
    let mut deleted = 0;
    for run in runs.iter().filter(|run| dev_run_is_due(deps, run, now)) {
        match delete_if_still_due(deps, run, now) {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(e) => warnings.push(format!("could not delete dev run {}: {e}", run.id.0)),
        }
    }
    deleted
}

fn delete_if_still_due(
    deps: &Deps,
    listed: &DevRunRecord,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let (project, id) = (&listed.project, &listed.id);
    let due = deps
        .dev_runs
        .get(project, id)?
        .is_some_and(|run| dev_run_is_due(deps, &run, now));
    if due {
        deps.dev_runs.delete(project, id)?;
    }
    Ok(due)
}

/// Whether the run ended, or its starter died, at least [`DEV_RUN_MAX_AGE`] ago.
fn dev_run_is_due(deps: &Deps, run: &DevRunRecord, now: Timestamp) -> bool {
    dev_run_ended_at(deps, run, now).is_some_and(|at| now.since(at) >= DEV_RUN_MAX_AGE)
}

/// When the run ended; for an unfinished run with a dead starter, when it began. `None`
/// for a run that may still go on.
fn dev_run_ended_at(deps: &Deps, run: &DevRunRecord, now: Timestamp) -> Option<Timestamp> {
    if let Some((ended, _)) = &run.end {
        return Some(*ended);
    }
    let probe = run.starter.as_ref().map(|s| deps.identity.probe(s));
    run.is_dead(probe, now).then_some(run.created_at)
}
