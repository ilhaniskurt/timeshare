//! `leave`: drop the caller's claims. Without `now` it stops nothing and writes no request;
//! the supervisor's holder check lets an instance with no live holder linger. With `now`,
//! each instance that the call left and that no live holder uses is stopped through the
//! step of `stop` and `dev down` (`dev::down_each`).

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::{CallerHint, CallerIdentity};
use crate::usecases::caller::{
    check_services, drop_claim, load_project, project_instances, touch_session,
};
use crate::usecases::claims_view::{has_live_holder, holder_lines};
use crate::usecases::dev::{Down, DownReport, DownTarget, down_each};
use crate::usecases::stop::request_stop;
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::{Instance, StopReason};
use timeshare_domain::session::Liveness;
use timeshare_domain::time::Timestamp;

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

/// A left instance that `now` did not stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub id: InstanceId,
    /// The labels of the live holders that keep it up.
    pub holders: Vec<String>,
    /// Why the stop did not happen, when no live holder is the reason.
    pub reason: Option<String>,
}

/// An instance that the call left, that no live holder uses, and that waits out its linger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lingering {
    pub id: InstanceId,
    pub port: u16,
    /// When the linger ends and the supervisor stops the instance.
    pub until: Timestamp,
}

/// What `leave` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaveReport {
    /// The instances whose claim of the caller was removed.
    pub left: Vec<InstanceId>,
    /// With `now`: left instances with no live holder that were stopped (or were already
    /// stopping, or were reaped).
    pub stopped: Vec<InstanceId>,
    /// With `now`: left instances that stay up, with the labels of the live holders, or
    /// with the reason when the stop did not happen.
    pub kept: Vec<Kept>,
    /// Without `now`: left instances with no live holder that linger.
    pub lingering: Vec<Lingering>,
    /// Problems that did not fail the call, such as a supervisor that could not be notified.
    pub warnings: Vec<String>,
}

/// Removes the caller's claims and returns the instances it left. A service the caller
/// does not hold is skipped. Each project is locked on its own, never two at once.
pub fn leave(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    target: Target,
) -> Result<Vec<InstanceId>, AppError> {
    leave_then(deps, cwd, hint, target, Then::Nothing).map(|r| r.left)
}

/// Like [`leave`], and says what became of each instance it left. With `now`, each of them
/// that no live holder uses is stopped by the stop step of `stop`; without it, those that
/// linger are listed.
pub fn leave_report(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    target: Target,
    now: bool,
) -> Result<LeaveReport, AppError> {
    leave_then(deps, cwd, hint, target, Then::of(now))
}

fn leave_then(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    target: Target,
    then: Then,
) -> Result<LeaveReport, AppError> {
    let caller = deps.sessions.resolve(hint)?;
    touch_session(deps, &caller, deps.clock.now())?;
    match target {
        Target::All => leave_every_project(deps, &caller, then),
        Target::ProjectId(project) => {
            let _lock = deps.lock.project(&project)?;
            leave_project(deps, &caller, &project, &Scope::default(), then)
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
            let scope = Scope {
                services: Some(&names),
                variant: variant.as_ref(),
            };
            leave_project(deps, &caller, &project, &scope, then)
        }
    }
}

/// What `leave` does once the claims are gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    /// Nothing more: the viewer and the hook of a session end.
    Nothing,
    /// List the instances that linger.
    ListLingering,
    /// Stop the instances that no live holder uses.
    StopUnheld,
}

impl Then {
    const fn of(now: bool) -> Self {
        if now {
            Self::StopUnheld
        } else {
            Self::ListLingering
        }
    }
}

/// The instances of a project that `leave` acts on.
#[derive(Default)]
struct Scope<'a> {
    /// Only these services; every service without it.
    services: Option<&'a [ServiceName]>,
    variant: Option<&'a VariantName>,
}

/// Removes every claim of `caller`, in every project, and returns the instances left.
/// It does not touch the caller's session.
pub(crate) fn leave_all(deps: &Deps, caller: &CallerIdentity) -> Result<Vec<InstanceId>, AppError> {
    leave_every_project(deps, caller, Then::Nothing).map(|r| r.left)
}

fn leave_every_project(
    deps: &Deps,
    caller: &CallerIdentity,
    then: Then,
) -> Result<LeaveReport, AppError> {
    let key = caller.key();
    let held: BTreeSet<ProjectId> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| i.held_by(&key))
        .map(|i| i.key.project)
        .collect();
    let mut report = LeaveReport::default();
    for project in held {
        let _lock = deps.lock.project(&project)?;
        report.absorb(leave_project(
            deps,
            caller,
            &project,
            &Scope::default(),
            then,
        )?);
    }
    Ok(report)
}

/// Whether `inst` is in `variant`; without a variant every instance is.
fn in_variant(inst: &Instance, variant: Option<&VariantName>) -> bool {
    variant.is_none_or(|v| inst.key.variant.as_ref() == Some(v))
}

/// Runs under the project lock. It reads the instances again, so a claim that went away
/// since the scan is not reported; what happens next (`then`) reads each instance again
/// too, after the claim is removed and under the same lock.
fn leave_project(
    deps: &Deps,
    caller: &CallerIdentity,
    project: &ProjectId,
    scope: &Scope<'_>,
    then: Then,
) -> Result<LeaveReport, AppError> {
    let at = deps.clock.now();
    let mut targets = Vec::new();
    for mut inst in deps.store.instances()? {
        let wanted = inst.key.project == *project
            && scope
                .services
                .is_none_or(|names| names.contains(&inst.key.service))
            && in_variant(&inst, scope.variant);
        if wanted && drop_claim(deps, caller, &mut inst, at)? {
            targets.push(DownTarget {
                service: inst.key.service,
                instance: inst.id,
            });
        }
    }
    let mut report = LeaveReport {
        left: targets.iter().map(|t| t.instance.clone()).collect(),
        ..LeaveReport::default()
    };
    match then {
        Then::Nothing => {}
        Then::ListLingering => report.lingering = lingering(deps, &report.left, at)?,
        Then::StopUnheld => stop_unheld(deps, project, targets, at, &mut report),
    }
    Ok(report)
}

/// The instances of `ids` that no live holder uses and that wait out a linger. An instance
/// with no linger is stopped by the supervisor at its next check, so it does not linger.
fn lingering(deps: &Deps, ids: &[InstanceId], at: Timestamp) -> Result<Vec<Lingering>, AppError> {
    let mut lingering = Vec::new();
    for id in ids {
        let Some(inst) = deps.store.instance(id)? else {
            continue;
        };
        if inst.state.is_leaving() || inst.linger.is_zero() || has_live_holder(deps, &inst, at) {
            continue;
        }
        lingering.push(Lingering {
            id: inst.id,
            port: inst.port,
            until: inst.linger_since.unwrap_or(at).plus(inst.linger),
        });
    }
    Ok(lingering)
}

/// Stops each of `targets` that no live holder uses, through the step of `dev down`: the
/// reap of dead supervisors, then `request_stop`. A target that does not stop is named in
/// `kept` with the reason, and the call does not fail.
fn stop_unheld(
    deps: &Deps,
    project: &ProjectId,
    targets: Vec<DownTarget>,
    at: Timestamp,
    report: &mut LeaveReport,
) {
    let mut down = DownReport::default();
    let failure = down_each(deps, project, targets.clone(), &mut down, |inst| {
        stop_if_unheld(deps, at, inst)
    })
    .err();
    report.stopped = down.stopped.iter().map(|t| t.instance.clone()).collect();
    report.kept = down
        .kept
        .into_iter()
        .map(|(target, lines)| {
            let live = lines.into_iter().filter(|l| l.liveness == Liveness::Live);
            Kept {
                id: target.instance,
                holders: live.map(|l| l.label).collect(),
                reason: None,
            }
        })
        .collect();
    report.warnings = down.warnings;
    for target in targets {
        let id = target.instance;
        let settled = report.stopped.contains(&id) || report.kept.iter().any(|k| k.id == id);
        if settled {
            continue;
        }
        let reason = report.warnings.iter().find(|w| names_instance(w, &id));
        let reason = match (reason, &failure) {
            (Some(w), _) => w.clone(),
            (None, Some(e)) => {
                let w = format!("{}: {e}", id.0);
                report.warnings.push(w.clone());
                w
            }
            // Gone since the claim was removed: nothing is left to stop.
            (None, None) => continue,
        };
        report.kept.push(Kept {
            id,
            holders: Vec::new(),
            reason: Some(reason),
        });
    }
}

/// Whether the warning `w` is about `id` (`<id>: <error>` or `<id> is ...`).
fn names_instance(w: &str, id: &InstanceId) -> bool {
    w.strip_prefix(id.0.as_str())
        .is_some_and(|rest| rest.starts_with(':') || rest.starts_with(' '))
}

/// Stops the stored instance `inst`, read again under the lock, when no live holder is
/// left. An instance that is already stopping counts as stopped and gets no second request.
fn stop_if_unheld(deps: &Deps, at: Timestamp, mut inst: Instance) -> Result<Down, AppError> {
    if inst.state.is_stopped() {
        return Ok(Down::Gone);
    }
    if inst.state.is_leaving() {
        return Ok(Down::Stopped(Vec::new()));
    }
    if has_live_holder(deps, &inst, at) {
        return Ok(Down::Kept(holder_lines(deps, &inst, None, at)));
    }
    request_stop(deps, &mut inst, StopReason::Requested).map(Down::Stopped)
}

impl LeaveReport {
    fn absorb(&mut self, other: Self) {
        self.left.extend(other.left);
        self.stopped.extend(other.stopped);
        self.kept.extend(other.kept);
        self.lingering.extend(other.lingering);
        self.warnings.extend(other.warnings);
    }
}
