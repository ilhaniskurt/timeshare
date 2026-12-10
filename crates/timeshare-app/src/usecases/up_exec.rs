//! Execution for `up`: commits each layer under the project lock, then waits for it.

use crate::config::{ProjectConfig, ServiceConfig, Variant};
use crate::deps::{Deps, Settings};
use crate::error::{AppError, Released};
use crate::ports::config::LoadedConfig;
use crate::ports::lock::LockGuard;
use crate::ports::session::CallerIdentity;
use crate::ports::store::SupervisorRequest;
use crate::usecases::caller::{drop_claim, emit};
use crate::usecases::claims_view::{has_live_holder, holder_lines};
use crate::usecases::launch::{allocate_port, launch_plan, service_in};
use crate::usecases::requests::Requests;
use crate::usecases::up::{ServiceReport, UpAction, UpReport};
use crate::usecases::up_observer::{CommittedStep, LISTENING_WARNING, UpOptions};
use crate::usecases::up_plan::{
    PlannedAction, PlannedService, PlannedTake, UpCtx, UpPlan, plan_layer, primary_slot,
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use timeshare_domain::capability::{Grant, TakePlan, VictimAction};
use timeshare_domain::claim::{Claim, Note};
use timeshare_domain::event::EventKind;
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::{CapabilityName, InstanceId, InstanceKey, ProjectId, ServiceName};
use timeshare_domain::instance::{
    Blocker, Hold, Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason,
    VariantOrigin, local_url,
};
use timeshare_domain::process::may_signal;
use timeshare_domain::session::{HolderKind, SessionKey};
use timeshare_domain::start_order::{blocks, hold_until};
use timeshare_domain::telemetry::Fact;
use timeshare_domain::time::Timestamp;

const POLL: Duration = Duration::from_millis(250);
/// Extra time on top of a readiness timeout: before `up` gives up, and in a hold.
const GRACE: Duration = Duration::from_secs(5);
const LOG_TAIL: usize = 20;

/// Everything one execution needs about the caller and the project.
pub(super) struct Exec<'a> {
    pub(super) deps: &'a Deps,
    pub(super) loaded: &'a LoadedConfig,
    pub(super) project: ProjectId,
    pub(super) key: SessionKey,
    pub(super) label: String,
    /// The kind of the caller: it sets the linger of an instance this call starts.
    pub(super) kind: HolderKind,
    pub(super) note: Option<Note>,
    pub(super) options: &'a UpOptions<'a>,
    /// The start order of every service of the config that has one.
    pub(super) orders: &'a BTreeMap<ServiceName, u16>,
}

impl Exec<'_> {
    /// Fails with `Cancelled` when the observer wants `up` to stop.
    fn check_cancelled(&self) -> Result<(), AppError> {
        if self.options.observer.cancelled()? {
            return Err(AppError::Cancelled);
        }
        Ok(())
    }

    /// The caller as the actor of an event.
    pub(super) fn actor(&self) -> (SessionKey, String) {
        (self.key.clone(), self.label.clone())
    }
}

/// One service after its layer is committed.
pub(super) struct Committed {
    pub(super) service: ServiceName,
    pub(super) instance: InstanceId,
    pub(super) action: UpAction,
    pub(super) stale: Option<Vec<String>>,
    /// Started or restarted: wait this long for readiness. None for a join, unless it
    /// waits for an instance that is still starting.
    pub(super) wait: Option<Duration>,
    /// This run added the caller's claim to the instance (it did not hold it before).
    pub(super) new_claim: bool,
}

/// Runs `plan` layer by layer. `guard` is the project lock taken for planning; it covers
/// the first layer. Each later layer takes the lock again and is planned again.
/// Started layers stay running when a later layer fails.
pub(super) fn execute_plan(
    cx: &UpCtx<'_>,
    plan: UpPlan,
    guard: LockGuard,
) -> Result<UpReport, AppError> {
    let UpCtx { deps, caller, .. } = *cx;
    let ex = Exec {
        deps,
        loaded: cx.loaded,
        project: plan.project.clone(),
        key: caller.key(),
        label: caller.label.clone(),
        kind: caller.kind,
        note: plan.note.clone(),
        options: cx.options,
        orders: &plan.orders,
    };
    let order: Vec<Vec<ServiceName>> = plan
        .layers
        .iter()
        .map(|l| l.iter().map(|p| p.service.clone()).collect())
        .collect();
    // Later layers are planned again, takes included.
    let first_layer = plan.layers.into_iter().next().unwrap_or_default();
    let first_takes = plan
        .takes
        .into_iter()
        .filter(|t| first_layer.iter().any(|p| p.service == t.service))
        .collect();
    let mut first = Some((first_layer, first_takes, plan.global_evictions));
    let mut guard = Some(guard);
    let mut services = Vec::new();
    let mut claimed: Vec<(ServiceName, InstanceId)> = Vec::new();
    announce_plan(cx, &order)?;
    for layer in order {
        let lock = match guard.take() {
            Some(g) => g,
            None => deps.lock.project(&ex.project)?,
        };
        // After the lock and before the commit: a cancel that sets its mark and then
        // takes this lock cannot be followed by a claim.
        ex.check_cancelled()?;
        let (planned, takes, global) = if let Some(first) = first.take() {
            first
        } else {
            let (planned, takes) = plan_layer(cx, &plan.requested, layer, &lock)?;
            (planned, takes, Vec::new())
        };
        record_resolved(&ex, caller.kind, &planned);
        let committed = commit_layer(&ex, &planned, &takes, &global)?;
        let added = committed.iter().filter(|c| c.new_claim);
        claimed.extend(added.map(|c| (c.service.clone(), c.instance.clone())));
        record_takes(ex.deps, &ex.project, gained_takes(&takes));
        let announced = snapshot(&ex, &committed)?;
        drop(lock);
        announce_committed(&ex, &announced)?;
        let settled = wait_settled(&ex, &committed)?;
        if let Some(err) = first_failure(&ex, &committed, &settled)? {
            let up = services
                .iter()
                .map(|s: &ServiceReport| s.service.clone())
                .chain(
                    committed
                        .iter()
                        .filter(|c| !failed(&settled, c))
                        .map(|c| c.service.clone()),
                )
                .collect();
            let keep = kept_services(&ex.loaded.config, &plan.requested, &up);
            return Err(release_unneeded(&ex, caller, &keep, &claimed, err));
        }
        for c in committed {
            services.push(report(&ex, c, &settled)?);
        }
    }
    Ok(UpReport { services })
}

/// Tells the observer every service in start order with the services of the plan it waits for.
fn announce_plan(cx: &UpCtx<'_>, order: &[Vec<ServiceName>]) -> Result<(), AppError> {
    let services = &cx.loaded.config.services;
    let all: Vec<&ServiceName> = order.iter().flatten().collect();
    let planned: Vec<(ServiceName, Vec<ServiceName>)> = all
        .iter()
        .map(|name| {
            let waits_for = services[*name]
                .depends_on
                .iter()
                .filter(|dep| all.contains(dep))
                .cloned()
                .collect();
            ((*name).clone(), waits_for)
        })
        .collect();
    cx.options.observer.planned(&planned)
}

/// What the observer is told about one committed service.
pub(super) struct Announced {
    step: CommittedStep,
    /// Set when there is nothing to wait for and the outcome is known.
    ready: Option<ReadinessOutcome>,
}

/// Reads what the observer is told about `committed`. Runs under the project lock, so
/// that an instance deleted after the unlock cannot fail the `up`.
pub(super) fn snapshot(ex: &Exec<'_>, committed: &[Committed]) -> Result<Vec<Announced>, AppError> {
    committed
        .iter()
        .map(|c| {
            let inst = load(ex, &c.instance)?;
            let joined = matches!(
                c.action,
                UpAction::Joined | UpAction::JoinedDespiteMismatch { .. }
            );
            let ready = inst
                .readiness
                .filter(|_| c.wait.is_none() && inst.state == InstanceState::Ready);
            let step = CommittedStep {
                service: c.service.clone(),
                instance: c.instance.clone(),
                url: inst.url,
                branch: inst.branch,
                action: c.action.clone(),
                started_by: inst.starter_label.filter(|_| joined),
            };
            Ok(Announced { step, ready })
        })
        .collect()
}

/// Tells the observer about each committed service, and ready when it is known at once.
pub(super) fn announce_committed(ex: &Exec<'_>, announced: &[Announced]) -> Result<(), AppError> {
    let observer = ex.options.observer;
    for a in announced {
        observer.committed(&a.step)?;
        if let Some(outcome) = a.ready {
            observer.ready(&a.step.service, outcome)?;
        }
    }
    Ok(())
}

/// Records how each planned service resolved.
fn record_resolved(ex: &Exec<'_>, caller: HolderKind, planned: &[PlannedService]) {
    let facts: Vec<Fact> = planned
        .iter()
        .map(PlannedService::outcome)
        .map(|outcome| Fact::Resolved { caller, outcome })
        .collect();
    ex.deps.record(&ex.project, &facts);
}

/// How many of `takes` gain a grant. A capability the requester already holds is not
/// an overtake.
pub(super) fn gained_takes(takes: &[PlannedTake]) -> usize {
    takes
        .iter()
        .filter(|t| t.plan != TakePlan::AlreadyHeld)
        .count()
}

/// Records `granted` granted `--take` requests.
pub(super) fn record_takes(deps: &Deps, project: &ProjectId, granted: usize) {
    deps.record(project, &vec![Fact::Take { granted: true }; granted]);
}

/// Commits one layer under the project lock. `global` are the global-limit victims.
///
/// The victim requests are written first, so that no new instance takes a slot whose
/// request is not written. When a later step fails, the queued restarts are still
/// sent, then the error is returned. A failed notify does not stop the commit. The first
/// one is returned at the end.
fn commit_layer(
    ex: &Exec<'_>,
    planned: &[PlannedService],
    takes: &[PlannedTake],
    global: &[(ProjectId, InstanceId)],
) -> Result<Vec<Committed>, AppError> {
    let mut notify_errors = free_slots(ex, planned, takes, global)?;
    let mut own = Requests::default();
    let result = commit_services(ex, planned, takes, &mut own);
    let sent = own.send(ex.deps);
    let committed = result?;
    notify_errors.extend(sent?);
    match notify_errors.into_iter().next() {
        Some(e) => Err(e),
        None => Ok(committed),
    }
}

/// Writes the requests of the capacity and take victims. Then it stores each Stop victim
/// of this project as Stopping, so that no later command joins it, stores the capability
/// of each relaunched victim as off, and emits `CapabilityTaken`.
/// A `global` victim in another project only gets its Stop request: that project's lock
/// is not held, so its supervisor writes the state. Such a victim that is gone, Stopping
/// or Stopped by now has freed its slot already and is skipped.
/// Returns the notify errors.
pub(super) fn free_slots(
    ex: &Exec<'_>,
    planned: &[PlannedService],
    takes: &[PlannedTake],
    global: &[(ProjectId, InstanceId)],
) -> Result<Vec<AppError>, AppError> {
    let mut victims = Requests::default();
    let mut elsewhere = Requests::default();
    let own = planned.iter().flat_map(PlannedService::evictions).chain(
        global
            .iter()
            .filter(|(p, _)| *p == ex.project)
            .map(|(_, id)| id),
    );
    for victim in own {
        let inst = load(ex, victim)?;
        victims.queue(&inst, evict(&inst));
    }
    for (_, victim) in global.iter().filter(|(p, _)| *p != ex.project) {
        let leaving = |i: &Instance| i.state.is_leaving();
        if let Some(inst) = ex.deps.store.instance(victim)?.filter(|i| !leaving(i)) {
            elsewhere.queue(&inst, evict(&inst));
        }
    }
    let mut take_victims = Vec::new();
    let mut relaunched = Vec::new();
    for t in takes {
        let TakePlan::Evict { victim, action } = &t.plan else {
            continue;
        };
        let inst = load(ex, victim)?;
        let req = match action {
            VictimAction::RelaunchWithout => {
                relaunched.push((victim.clone(), t.cap.clone()));
                restart_request(ex, &inst, BTreeSet::from([t.cap.clone()]))
            }
            VictimAction::Stop => SupervisorRequest::Stop {
                generation: inst.generation.clone(),
                reason: StopReason::CapabilityEvicted,
            },
        };
        victims.queue(&inst, req);
        take_victims.push((inst, t));
    }
    let stops = victims.stops();
    let mut notify_errors = elsewhere.send(ex.deps)?;
    notify_errors.extend(victims.send(ex.deps)?);
    for (id, reason) in stops {
        let mut inst = load(ex, &id)?;
        inst.apply(InstanceEvent::StopRequested(reason), ex.deps.clock.now())?;
        ex.deps.store.put_instance(&inst)?;
    }
    // The store must never show more grants than the limit.
    for (id, cap) in relaunched {
        let mut inst = load(ex, &id)?;
        inst.capabilities.insert(cap, Grant::off());
        ex.deps.store.put_instance(&inst)?;
    }
    for (inst, t) in take_victims {
        let kind = EventKind::CapabilityTaken {
            cap: t.cap.clone(),
            to: t.requester.clone(),
        };
        emit(ex.deps, &inst, Some(ex.actor()), kind)?;
    }
    Ok(notify_errors)
}

/// What a join did: it relaunched the instance (`reconnect`), or joined it, despite a
/// mismatch in `despite`.
fn join_action(despite: Option<&[String]>, reconnect: bool) -> UpAction {
    let despite = despite.map(<[String]>::to_vec);
    match (reconnect, despite) {
        (true, despite) => UpAction::Reconnected { despite },
        (false, Some(groups)) => UpAction::JoinedDespiteMismatch { groups },
        (false, None) => UpAction::Joined,
    }
}

/// Joins, restarts and starts the layer's services. Restart requests go to `requests`.
fn commit_services(
    ex: &Exec<'_>,
    planned: &[PlannedService],
    takes: &[PlannedTake],
    requests: &mut Requests,
) -> Result<Vec<Committed>, AppError> {
    let mut committed = Vec::new();
    // Lowest number first, services with no number before them; equals keep their order.
    let mut by_order: Vec<&PlannedService> = planned.iter().collect();
    by_order.sort_by_key(|p| ex.orders.get(&p.service));
    for p in by_order {
        let svc = &ex.loaded.config.services[&p.service];
        let new_claim;
        let (instance, action, stale, wait) = match &p.action {
            PlannedAction::Join {
                instance,
                despite,
                stale,
                reconnect,
                ..
            } => {
                new_claim = join(ex, instance, despite.clone())?;
                let action = join_action(despite.as_deref(), *reconnect);
                let wait = if *reconnect {
                    Some(reconnect_join(ex, instance, svc, requests)?)
                } else {
                    join_wait(ex, instance, svc)?
                };
                (instance.clone(), action, stale.clone(), wait)
            }
            PlannedAction::RestartCrashed { instance, no_deps } => {
                new_claim = restart_crashed(ex, instance, *no_deps, requests)?;
                let wait = launch_plan(ex.deps, &ex.loaded.config, svc)?.ready.timeout;
                (
                    instance.clone(),
                    UpAction::RestartedCrashed,
                    None,
                    Some(wait),
                )
            }
            PlannedAction::Start {
                key,
                caller_fp,
                grants,
                env,
                no_deps,
                ..
            } => {
                let with = StartWith {
                    caller_fp,
                    grants,
                    env,
                    no_deps: *no_deps,
                };
                let wait = start(ex, svc, key, &with)?;
                new_claim = true;
                (key.id(), UpAction::Started, None, Some(wait))
            }
        };
        committed.push(Committed {
            service: p.service.clone(),
            instance,
            action,
            stale,
            wait,
            new_claim,
        });
    }
    // The report keeps the order of the plan, whatever the order of the commits was.
    committed.sort_by_key(|c| planned.iter().position(|p| p.service == c.service));
    for t in takes {
        let gained = t.plan != TakePlan::AlreadyHeld;
        // A started instance got its grant at start; an existing one relaunches with it.
        if gained
            && let Some(c) = committed
                .iter_mut()
                .find(|c| c.instance == t.requester && c.action != UpAction::Started)
        {
            c.wait = Some(grant_existing(ex, t, requests)?);
        }
    }
    Ok(committed)
}

/// Turns the taken capability on for a joined or restarted instance and asks its
/// supervisor to relaunch it. Returns the readiness timeout.
fn grant_existing(
    ex: &Exec<'_>,
    t: &PlannedTake,
    requests: &mut Requests,
) -> Result<Duration, AppError> {
    let mut inst = load(ex, &t.requester)?;
    let grant = Grant::on(ex.deps.clock.now());
    inst.capabilities.insert(t.cap.clone(), grant);
    let kind = EventKind::CapabilityGranted { cap: t.cap.clone() };
    let svc = &ex.loaded.config.services[&t.service];
    relaunch(ex, &mut inst, svc, Some(kind), requests)
}

/// Joins an instance that runs without dependencies and relaunches it with them: the
/// readiness is forgotten, `no_deps` is cleared, and a restart request is queued.
/// Returns the readiness timeout.
fn reconnect_join(
    ex: &Exec<'_>,
    id: &InstanceId,
    svc: &ServiceConfig,
    requests: &mut Requests,
) -> Result<Duration, AppError> {
    let mut inst = load(ex, id)?;
    inst.no_deps = false;
    relaunch(ex, &mut inst, svc, None, requests)
}

/// Stores `inst` as restarting, emits `event` and queues a restart request for its
/// supervisor. Returns the readiness timeout.
fn relaunch(
    ex: &Exec<'_>,
    inst: &mut Instance,
    svc: &ServiceConfig,
    event: Option<EventKind>,
    requests: &mut Requests,
) -> Result<Duration, AppError> {
    begin_restart(ex, inst)?;
    ex.deps.store.put_instance(inst)?;
    if let Some(kind) = event {
        emit(ex.deps, inst, Some(ex.actor()), kind)?;
    }
    requests.queue(inst, restart_request(ex, inst, BTreeSet::new()));
    Ok(launch_plan(ex.deps, &ex.loaded.config, svc)?.ready.timeout)
}

/// Makes `inst` count as building from its commit, as `restart` does, so that later commits
/// of the same `up` and other sessions see it as a blocker: the state is Restarting with no
/// readiness (the old outcome must not count as the restart's), and an instance with another
/// start order than a building one gets its own hold.
fn begin_restart(ex: &Exec<'_>, inst: &mut Instance) -> Result<(), AppError> {
    let now = ex.deps.clock.now();
    if inst.accepts(&InstanceEvent::RestartRequested) {
        inst.apply(InstanceEvent::RestartRequested, now)?;
    }
    inst.forget_readiness();
    if inst.hold.is_none() {
        inst.hold = hold_for(ex, &inst.key, now)?;
    }
    Ok(())
}

pub(super) fn restart_request(
    ex: &Exec<'_>,
    inst: &Instance,
    caps_off: BTreeSet<CapabilityName>,
) -> SupervisorRequest {
    SupervisorRequest::Restart {
        generation: inst.generation.clone(),
        caps_off,
        by: Some(ex.key.clone()),
        note: ex.note.as_ref().map(|n| n.as_str().to_owned()),
    }
}

fn evict(inst: &Instance) -> SupervisorRequest {
    SupervisorRequest::Stop {
        generation: inst.generation.clone(),
        reason: StopReason::Evicted,
    }
}

pub(super) fn load(ex: &Exec<'_>, id: &InstanceId) -> Result<Instance, AppError> {
    ex.deps
        .store
        .instance(id)?
        .ok_or_else(|| AppError::Internal(format!("instance {} disappeared", id.0)))
}

/// Adds the caller's claim to `inst` and returns true. When the caller already holds
/// `inst`, only a given note replaces the old one, and it returns false.
fn add_claim(
    ex: &Exec<'_>,
    inst: &mut Instance,
    mismatch: Option<Vec<String>>,
) -> Result<bool, AppError> {
    if let Some(claim) = inst.holders.iter_mut().find(|c| c.session == ex.key) {
        if ex.note.is_some() {
            claim.note.clone_from(&ex.note);
        }
        return Ok(false);
    }
    inst.holders.push(Claim {
        session: ex.key.clone(),
        since: ex.deps.clock.now(),
        note: ex.note.clone(),
        mismatch,
        event_cursor: ex.deps.events.last_seq()?,
        rss_at_join: None,
    });
    Ok(true)
}

/// Adds the caller's claim to `id` and returns whether it is new. With telemetry on, a new
/// claim on a ready instance stores the group's RSS, and every new claim records `Joined`.
pub(super) fn join(
    ex: &Exec<'_>,
    id: &InstanceId,
    despite: Option<Vec<String>>,
) -> Result<bool, AppError> {
    let mut inst = load(ex, id)?;
    let added = add_claim(ex, &mut inst, despite)?;
    let telemetry = ex.deps.telemetry.as_ref().filter(|_| added);
    if let Some(t) = telemetry
        && inst.state == InstanceState::Ready
        && let Some(pgid) = inst.child_pgid
        && let Some(usage) = t.probe.sample_group(pgid)
        && let Some(claim) = inst.holders.last_mut()
    {
        claim.rss_at_join = Some(usage.rss_bytes);
    }
    ex.deps.store.put_instance(&inst)?;
    if added {
        emit(ex.deps, &inst, Some(ex.actor()), EventKind::HolderJoined)?;
    }
    if let Some(t) = telemetry {
        let fact = Fact::Joined {
            saved_cold_ms: inst.cold_ms,
            saved_cpu_ms: inst.cold_cpu_ms,
        };
        t.record(ex.deps.clock.now(), Some(&ex.project), &fact);
    }
    Ok(added)
}

/// How long a join waits for the joined instance: only with `wait_on_join`, and only
/// while it is starting or restarting, or ready with no outcome (a relaunch is queued).
fn join_wait(
    ex: &Exec<'_>,
    id: &InstanceId,
    svc: &ServiceConfig,
) -> Result<Option<Duration>, AppError> {
    if !ex.options.wait_on_join {
        return Ok(None);
    }
    let inst = load(ex, id)?;
    let settling = match inst.state {
        InstanceState::Starting | InstanceState::Restarting => true,
        InstanceState::Ready => inst.readiness.is_none(),
        InstanceState::Stopping { .. } | InstanceState::Stopped { .. } | InstanceState::Crashed => {
            false
        }
    };
    if !settling {
        return Ok(None);
    }
    Ok(Some(
        launch_plan(ex.deps, &ex.loaded.config, svc)?.ready.timeout,
    ))
}

fn restart_crashed(
    ex: &Exec<'_>,
    id: &InstanceId,
    no_deps: bool,
    requests: &mut Requests,
) -> Result<bool, AppError> {
    let mut inst = load(ex, id)?;
    inst.no_deps = no_deps;
    let added = add_claim(ex, &mut inst, None)?;
    begin_restart(ex, &mut inst)?;
    ex.deps.store.put_instance(&inst)?;
    if added {
        emit(ex.deps, &inst, Some(ex.actor()), EventKind::HolderJoined)?;
    }
    requests.queue(&inst, restart_request(ex, &inst, BTreeSet::new()));
    Ok(added)
}

/// What the plan decided for a start, besides the key of the instance.
#[derive(Clone, Copy)]
struct StartWith<'a> {
    caller_fp: &'a Fingerprint,
    grants: &'a BTreeMap<CapabilityName, bool>,
    env: &'a BTreeMap<String, String>,
    no_deps: bool,
}

/// The hold of a new instance of `key`: it waits for each instance of its checkout that is
/// still building and has another start order, until the last of their timeouts is over.
fn hold_for(ex: &Exec<'_>, key: &InstanceKey, now: Timestamp) -> Result<Option<Hold>, AppError> {
    let Some(order) = ex.orders.get(&key.service).copied() else {
        return Ok(None);
    };
    let mut waits_for = Vec::new();
    let mut timings = Vec::new();
    for other in ex.deps.store.instances()? {
        let Some(svc) = ex.loaded.config.services.get(&other.key.service) else {
            continue;
        };
        let other_order = ex.orders.get(&other.key.service).copied();
        if !blocks(key, order, &other, other_order) {
            continue;
        }
        let timeout = launch_plan(ex.deps, &ex.loaded.config, svc)?.ready.timeout;
        timings.push((other.hold.as_ref().map(|h| h.until), timeout));
        waits_for.push(Blocker {
            instance: other.id,
            generation: other.generation,
            service: other.key.service,
        });
    }
    Ok((!waits_for.is_empty()).then(|| Hold {
        waits_for,
        until: hold_until(now, &timings, GRACE),
    }))
}

/// Writes the new instance and spawns its supervisor. The victims of `max_instances`
/// already have their requests. Returns the readiness timeout.
fn start(
    ex: &Exec<'_>,
    svc: &ServiceConfig,
    key: &InstanceKey,
    with: &StartWith<'_>,
) -> Result<Duration, AppError> {
    let StartWith {
        caller_fp,
        grants,
        env,
        no_deps,
    } = *with;
    let deps = ex.deps;
    let checkout = &ex.loaded.checkout;
    let is_primary = primary_slot(ex.loaded, key);
    let plan = launch_plan(deps, &ex.loaded.config, svc)?;
    let adhoc = key
        .variant
        .as_ref()
        .is_some_and(|v| !ex.loaded.config.variants.contains_key(v));
    let (applied, _) = service_in(&ex.loaded.config, svc, key.variant.as_ref(), adhoc)?;
    let linger = new_linger(ex, svc, key);
    let now = deps.clock.now();
    let (port, ports_lock) = allocate_port(deps, svc, is_primary, now, &ex.project)?;
    let scheme = svc.scheme.clone().unwrap_or_else(|| "http".into());
    let id = key.id();
    let mut inst = Instance {
        id: id.clone(),
        key: key.clone(),
        generation: deps.ids.generation(),
        state: InstanceState::Starting,
        port,
        url: local_url(&scheme, port),
        scheme,
        branch: checkout.branch.clone(),
        worktree: !checkout.is_primary,
        is_primary,
        head_at_start: checkout.head.clone(),
        dirty_at_start: checkout.dirty,
        fingerprint_at_start: caller_fp.clone(),
        fingerprint_at_ready: None,
        config_hash: Some(applied.launch_hash()),
        reload: plan.reload,
        last_ready_at: None,
        readiness: None,
        log_path: deps.logs.path(&id),
        supervisor: None,
        child: None,
        child_pgid: None,
        capabilities: grants
            .iter()
            .map(|(cap, on)| {
                let grant = if *on { Grant::on(now) } else { Grant::off() };
                (cap.clone(), grant)
            })
            .collect(),
        holders: Vec::new(),
        started_at: now,
        linger,
        linger_since: None,
        exit_code: None,
        orphan_since: None,
        starter: Some(ex.key.clone()),
        starter_label: Some(ex.label.clone()),
        cold_ms: None,
        cold_cpu_ms: None,
        env_overrides: env.clone(),
        variant_origin: VariantOrigin::of(adhoc),
        hold: None,
        no_deps,
        missing_deps: Vec::new(),
    };
    inst.hold = hold_for(ex, key, now)?;
    add_claim(ex, &mut inst, None)?;
    deps.store.put_instance(&inst)?;
    drop(ports_lock);
    emit(deps, &inst, Some(ex.actor()), EventKind::Started)?;
    for (cap, _) in grants.iter().filter(|(_, on)| **on) {
        let kind = EventKind::CapabilityGranted { cap: cap.clone() };
        emit(deps, &inst, Some(ex.actor()), kind)?;
    }
    // The supervisor also records itself when it boots (it waits for the project lock),
    // so a `up` that dies here leaves no healthy instance without a supervisor.
    inst.supervisor = Some(deps.spawner.spawn_supervisor(&id)?);
    deps.store.put_instance(&inst)?;
    Ok(plan.ready.timeout)
}

/// The linger of the instance that `ex` starts for `key`. A variant that the config does not
/// name (an ad hoc one) has no linger.
fn new_linger(ex: &Exec<'_>, svc: &ServiceConfig, key: &InstanceKey) -> Duration {
    let variant = key.variant.as_ref().map(|v| {
        ex.loaded
            .config
            .variants
            .get(v)
            .cloned()
            .unwrap_or_default()
    });
    linger_for(svc, variant.as_ref(), ex.kind, &ex.deps.settings)
}

/// The linger of a new instance. A variant instance takes the linger of its variant, else
/// `agent_linger`; the `linger` of the service does not apply to it. Any other instance takes
/// the linger of its service, else `agent_linger` when an agent started it, else
/// `default_linger`. An ad hoc variant has no linger of its own.
fn linger_for(
    svc: &ServiceConfig,
    variant: Option<&Variant>,
    starter: HolderKind,
    settings: &Settings,
) -> Duration {
    match (variant, starter) {
        (Some(v), _) => v.linger.unwrap_or(settings.agent_linger),
        (None, HolderKind::Agent) => svc.linger.unwrap_or(settings.agent_linger),
        (None, HolderKind::Human) => svc.linger.unwrap_or(settings.default_linger),
    }
}

/// What `wait_ready` found out about each instance.
#[derive(Default)]
pub(super) struct Settled {
    outcomes: BTreeMap<InstanceId, ReadinessOutcome>,
    /// The services of the blockers at the first poll that saw the instance held.
    waited_for: BTreeMap<InstanceId, Vec<ServiceName>>,
    /// When the deadline of an instance began: its first poll with no hold.
    began: BTreeMap<InstanceId, Timestamp>,
    /// Instances that were deleted during the wait.
    gone: BTreeSet<InstanceId>,
}

/// The hold of an instance that waits for its first launch: only while it is starting or
/// restarting.
fn active_hold(inst: &Instance) -> Option<&Hold> {
    inst.hold.as_ref().filter(|_| {
        matches!(
            inst.state,
            InstanceState::Starting | InstanceState::Restarting
        )
    })
}

/// [`wait_settled`], then the first failure in layer order as an error.
pub(super) fn wait_ready(ex: &Exec<'_>, committed: &[Committed]) -> Result<Settled, AppError> {
    let settled = wait_settled(ex, committed)?;
    match first_failure(ex, committed, &settled)? {
        Some(err) => Err(err),
        None => Ok(settled),
    }
}

/// Polls until every instance with a wait has a readiness outcome or its deadline
/// (timeout + 5 s) passes. The deadline of an instance counts from the first poll that
/// sees it with no hold, or from `Hold.until` when the hold outlives its limit (its
/// supervisor would have launched by then); it never times out while `now < until`. Fails with `Cancelled` on a
/// turn where the observer cancels. A `TimedOut` or Exited outcome is no error here.
/// An instance that is deleted during the wait counts as Exited with no log tail. A joined
/// instance that is stopping, stopped or crashed with no outcome counts as Exited at once.
fn wait_settled(ex: &Exec<'_>, committed: &[Committed]) -> Result<Settled, AppError> {
    let deps = ex.deps;
    let begin = deps.clock.now();
    let mut settled = Settled::default();
    loop {
        ex.check_cancelled()?;
        let now = deps.clock.now();
        for c in committed {
            poll_one(ex, c, (begin, now), &mut settled)?;
        }
        if committed
            .iter()
            .all(|c| c.wait.is_none() || settled.outcomes.contains_key(&c.instance))
        {
            break;
        }
        deps.clock.sleep(POLL);
    }
    Ok(settled)
}

/// Whether `c` settled as `TimedOut` or Exited.
fn failed(settled: &Settled, c: &Committed) -> bool {
    matches!(
        settled.outcomes.get(&c.instance),
        Some(ReadinessOutcome::TimedOut | ReadinessOutcome::Exited { .. })
    )
}

/// The first service of `committed`, in layer order, that did not come up, as the error.
fn first_failure(
    ex: &Exec<'_>,
    committed: &[Committed],
    settled: &Settled,
) -> Result<Option<AppError>, AppError> {
    for c in committed.iter().filter(|c| failed(settled, c)) {
        let Some(outcome) = settled.outcomes.get(&c.instance).copied() else {
            continue;
        };
        let log_tail = if settled.gone.contains(&c.instance) {
            Vec::new()
        } else {
            ex.deps.logs.tail(&c.instance, LOG_TAIL)?
        };
        return Ok(Some(AppError::Readiness {
            service: c.service.clone(),
            outcome,
            log_tail,
            released: Vec::new(),
        }));
    }
    Ok(None)
}

/// The services whose claim a failed run keeps: the named ones, and what a named service
/// that came up (`up`) needs, directly or through other services.
fn kept_services(
    config: &ProjectConfig,
    requested: &[ServiceName],
    up: &BTreeSet<ServiceName>,
) -> BTreeSet<ServiceName> {
    let mut keep: BTreeSet<ServiceName> = requested.iter().cloned().collect();
    let mut open: Vec<&ServiceName> = requested.iter().filter(|s| up.contains(*s)).collect();
    while let Some(name) = open.pop() {
        for dep in config.services.get(name).iter().flat_map(|s| &s.depends_on) {
            if keep.insert(dep.clone()) {
                open.push(dep);
            }
        }
    }
    keep
}

/// Removes the caller's claim from each service in `claimed` that is not in `keep`, and
/// lists them in `err`, which is returned. The instances keep running.
///
/// This is best effort: the readiness failure is the error of the call, so a lock or store
/// failure here only leaves a claim in place, as the call did before.
fn release_unneeded(
    ex: &Exec<'_>,
    caller: &CallerIdentity,
    keep: &BTreeSet<ServiceName>,
    claimed: &[(ServiceName, InstanceId)],
    mut err: AppError,
) -> AppError {
    let AppError::Readiness { released, .. } = &mut err else {
        return err;
    };
    let Ok(_lock) = ex.deps.lock.project(&ex.project) else {
        return err;
    };
    let now = ex.deps.clock.now();
    for (service, id) in claimed {
        if keep.contains(service) {
            continue;
        }
        let Ok(Some(mut inst)) = ex.deps.store.instance(id) else {
            continue;
        };
        if !matches!(drop_claim(ex.deps, caller, &mut inst, now), Ok(true)) {
            continue;
        }
        // A dependency that failed itself does not stay up: no stop time, and no claim that
        // it stays.
        let child_runs = inst
            .child
            .as_ref()
            .is_some_and(|c| may_signal(ex.deps.identity.probe(c)));
        let failed = inst.state == InstanceState::Crashed
            || matches!(inst.readiness, Some(ReadinessOutcome::Exited { .. }))
            || (inst.readiness == Some(ReadinessOutcome::TimedOut) && !child_runs);
        let stops_at =
            (!failed && !has_live_holder(ex.deps, &inst, now)).then(|| now.plus(inst.linger));
        released.push(Released {
            service: service.clone(),
            instance: id.clone(),
            stops_at,
            failed,
        });
    }
    err
}

/// A join that is not waited for still tells the observer, once, that the joined instance
/// is held, and the report names its blockers: the service starts by itself.
fn note_joined_hold(ex: &Exec<'_>, c: &Committed, settled: &mut Settled) -> Result<(), AppError> {
    if c.action != UpAction::Joined || settled.waited_for.contains_key(&c.instance) {
        return Ok(());
    }
    let Some(inst) = ex.deps.store.instance(&c.instance)? else {
        return Ok(());
    };
    if let Some(hold) = active_hold(&inst) {
        let blockers = hold.services();
        ex.options.observer.waiting(&c.service, &blockers)?;
        settled.waited_for.insert(c.instance.clone(), blockers);
    }
    Ok(())
}

/// One turn of the wait for `c`: settles it, or tells the observer that it is held, or
/// times it out. `begin` and `now` are the start of the wait and the time of this poll.
fn poll_one(
    ex: &Exec<'_>,
    c: &Committed,
    (begin, now): (Timestamp, Timestamp),
    settled: &mut Settled,
) -> Result<(), AppError> {
    let Some(wait) = c.wait else {
        return note_joined_hold(ex, c, settled);
    };
    if settled.outcomes.contains_key(&c.instance) {
        return Ok(());
    }
    let Some(inst) = ex.deps.store.instance(&c.instance)? else {
        settled.gone.insert(c.instance.clone());
        return settle(ex, settled, c, ReadinessOutcome::Exited { code: None });
    };
    let outcome = inst.readiness.filter(|r| {
        inst.state == InstanceState::Ready
            || matches!(
                r,
                ReadinessOutcome::TimedOut | ReadinessOutcome::Exited { .. }
            )
    });
    // A joined instance that goes down while it settles will not become ready.
    let went_down = c.action == UpAction::Joined
        && matches!(
            inst.state,
            InstanceState::Stopping { .. } | InstanceState::Stopped { .. } | InstanceState::Crashed
        );
    if let Some(outcome) = outcome {
        return settle(ex, settled, c, outcome);
    }
    if went_down {
        let outcome = ReadinessOutcome::Exited {
            code: inst.exit_code,
        };
        return settle(ex, settled, c, outcome);
    }
    let hold = active_hold(&inst);
    if let Some(hold) = hold.filter(|h| now < h.until) {
        if !settled.waited_for.contains_key(&c.instance) {
            let blockers = hold.services();
            ex.options.observer.waiting(&c.service, &blockers)?;
            settled.waited_for.insert(c.instance.clone(), blockers);
        }
        return Ok(());
    }
    let held_before = settled.waited_for.contains_key(&c.instance);
    let from = *settled
        .began
        .entry(c.instance.clone())
        .or_insert_with(|| match hold {
            Some(h) => h.until,
            None if held_before => now,
            None => begin,
        });
    if now >= from.plus(wait + GRACE) {
        return settle(ex, settled, c, ReadinessOutcome::TimedOut);
    }
    Ok(())
}

/// Stores the outcome of `c` and tells the observer.
fn settle(
    ex: &Exec<'_>,
    settled: &mut Settled,
    c: &Committed,
    outcome: ReadinessOutcome,
) -> Result<(), AppError> {
    settled.outcomes.insert(c.instance.clone(), outcome);
    ex.options.observer.ready(&c.service, outcome)
}

pub(super) fn report(
    ex: &Exec<'_>,
    c: Committed,
    settled: &Settled,
) -> Result<ServiceReport, AppError> {
    let inst = load(ex, &c.instance)?;
    let readiness = settled
        .outcomes
        .get(&c.instance)
        .copied()
        .or(inst.readiness);
    let waited_for = settled
        .waited_for
        .get(&c.instance)
        .cloned()
        .unwrap_or_default();
    let warnings = match readiness {
        Some(ReadinessOutcome::Listening) => vec![LISTENING_WARNING.to_owned()],
        _ => Vec::new(),
    };
    let capabilities: BTreeMap<CapabilityName, bool> = inst
        .capabilities
        .iter()
        .map(|(cap, g)| (cap.clone(), g.on))
        .collect();
    Ok(ServiceReport {
        service: c.service,
        holders: holder_lines(ex.deps, &inst, Some(&ex.key), ex.deps.clock.now()),
        instance: inst.id,
        url: inst.url,
        port: inst.port,
        action: c.action,
        variant: inst.key.variant,
        readiness,
        capabilities,
        stale: c.stale,
        warnings,
        waited_for,
        without: inst.missing_deps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: Duration = Duration::from_mins(2);
    const HUMAN: Duration = Duration::from_mins(10);

    fn settings() -> Settings {
        Settings {
            default_linger: HUMAN,
            agent_linger: AGENT,
            ..Settings::default()
        }
    }

    fn service(linger: Option<Duration>) -> ServiceConfig {
        ServiceConfig {
            linger,
            ..ServiceConfig::new("web", "fake")
        }
    }

    fn variant(linger: Option<Duration>) -> Variant {
        Variant {
            linger,
            ..Variant::default()
        }
    }

    #[test]
    fn the_defaults_are_two_minutes_for_an_agent_and_ten_for_a_human() {
        let defaults = Settings::default();
        assert_eq!(defaults.agent_linger, AGENT);
        assert_eq!(defaults.default_linger, HUMAN);
    }

    #[test]
    fn a_variant_linger_wins_for_any_starter() {
        let own = Duration::from_secs(30);
        for starter in [HolderKind::Agent, HolderKind::Human] {
            let got = linger_for(
                &service(None),
                Some(&variant(Some(own))),
                starter,
                &settings(),
            );
            assert_eq!(got, own);
        }
    }

    #[test]
    fn a_variant_without_linger_takes_the_agent_linger_for_any_starter() {
        for starter in [HolderKind::Agent, HolderKind::Human] {
            let got = linger_for(&service(None), Some(&variant(None)), starter, &settings());
            assert_eq!(got, AGENT);
        }
    }

    #[test]
    fn service_linger_does_not_apply_to_a_variant_instance() {
        let svc = service(Some(Duration::from_secs(45)));
        let got = linger_for(&svc, Some(&variant(None)), HolderKind::Human, &settings());
        assert_eq!(got, AGENT);
    }

    #[test]
    fn a_service_linger_wins_for_any_starter() {
        let own = Duration::from_secs(45);
        for starter in [HolderKind::Agent, HolderKind::Human] {
            let got = linger_for(&service(Some(own)), None, starter, &settings());
            assert_eq!(got, own);
        }
    }

    #[test]
    fn an_agent_starter_without_any_linger_takes_the_agent_linger() {
        let got = linger_for(&service(None), None, HolderKind::Agent, &settings());
        assert_eq!(got, AGENT);
    }

    #[test]
    fn a_human_starter_without_any_linger_takes_the_default_linger() {
        let got = linger_for(&service(None), None, HolderKind::Human, &settings());
        assert_eq!(got, HUMAN);
    }
}
