//! `restart`: relaunch an instance in place, optionally taking capability slots.

use crate::config::ServiceConfig;
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::CallerHint;
use crate::usecases::caller::{
    check_services, emit, load_project, named, pick_instance, project_instance, touch_session,
};
use crate::usecases::claims_view::busy_unsettled;
use crate::usecases::launch::launch_plan;
use crate::usecases::requests::Requests;
use crate::usecases::scene::Scene;
use crate::usecases::take::Take;
use crate::usecases::up::{ServiceReport, UpAction};
use crate::usecases::up_exec::{
    Committed, Exec, announce_committed, free_slots, gained_takes, load, record_takes, report,
    restart_request, snapshot, wait_ready,
};
use crate::usecases::up_observer::{Silent, UpObserver, UpOptions};
use crate::usecases::up_plan::{PlannedTake, record_refusal};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use timeshare_domain::capability::{
    Grant, TakePlan, TakeRequest, VictimAction, auto_grant, plan_take,
};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{CapabilityName, InstanceId, ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::{Instance, InstanceEvent};
use timeshare_domain::session::SessionKey;

/// How the restarted instance runs with each capability.
#[derive(Default)]
struct CapPlan {
    takes: Vec<PlannedTake>,
    /// Off now, on after the restart.
    granted: BTreeSet<CapabilityName>,
    /// On now, off after the restart: the service no longer lists it.
    freed: BTreeSet<CapabilityName>,
    /// Every capability the instance runs without.
    caps_off: BTreeSet<CapabilityName>,
}

/// What the caller asked `restart` for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartRequest {
    pub cwd: PathBuf,
    pub hint: CallerHint,
    /// Must be the service of `instance` when that is set.
    pub service: ServiceName,
    /// Restart the instance in this variant. `instance` makes it unused.
    pub variant: Option<VariantName>,
    pub take: Take,
    /// Restart exactly this instance instead of the one `service` picks. It must be in the
    /// project of `cwd` (else `NotFound`); its own checkout supplies the config, the
    /// capabilities and the readiness, and its checkout's config errors are returned.
    pub instance: Option<InstanceId>,
}

/// Restarts `service` in place: same port, same generation lineage, holders kept.
///
/// The caller must hold the instance unless `force` is given. A capability that is on
/// stays on; one that is off turns on only with `take` or when the grant rule allows it.
/// No other instance gets a slot that the restart frees. Waits for readiness as `up` does.
///
/// The one `force` flag covers both the non-holder restart and the take
/// (`TakeRequest::force`: an agent's `--from` an instance with other live holders).
pub fn restart(deps: &Deps, req: &RestartRequest) -> Result<ServiceReport, AppError> {
    restart_with(deps, req, &Silent)
}

/// [`restart`] where `observer` sees the one service as `up` does: planned under the project
/// lock, committed once the restart is requested, and ready when its readiness is known. It
/// can cancel the wait.
pub fn restart_with(
    deps: &Deps,
    req: &RestartRequest,
    observer: &dyn UpObserver,
) -> Result<ServiceReport, AppError> {
    let service = &req.service;
    let force = req.take.force;
    let caller = deps.sessions.resolve(&req.hint)?;
    let key = caller.key();
    let (loaded, project, here) = restart_project(deps, req)?;
    check_services(&loaded, std::slice::from_ref(service))?;
    let svc = &loaded.config.services[service];
    if req.take.from.is_some() && req.take.is_empty() {
        return Err(AppError::Usage("--from needs --take".into()));
    }
    let wanted = take_caps(&loaded, svc, &req.take)?;
    let lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let scene = Scene::load(deps, &loaded, &caller, now)?;
    let inst = restart_target(&scene, req, &key)?;
    if scene.unsettled.contains(&inst.id) {
        let pending = scene.pending.contains(&inst.id);
        return Err(busy_unsettled(inst, &here, pending));
    }
    let claim = inst.holders.iter().find(|c| c.session == key);
    if claim.is_none() && !force {
        return Err(AppError::Forbidden(format!(
            "you do not hold {}; pass --force to restart it",
            service.0
        )));
    }
    if !inst.accepts(&InstanceEvent::RestartRequested) {
        return Err(AppError::Busy(format!(
            "{} is {:?}; run the command again in a few seconds",
            inst.id.0, inst.state
        )));
    }
    let caps = plan_caps(&scene, svc, inst, &wanted, &req.take)
        .inspect_err(|e| record_refusal(deps, &project, caller.kind, e))?;
    let granted_takes = gained_takes(&caps.takes);
    let ex = Exec {
        deps,
        loaded: &loaded,
        project,
        key,
        label: caller.label.clone(),
        kind: caller.kind,
        note: claim.and_then(|c| c.note.clone()),
        options: &UpOptions {
            observer,
            wait_on_join: false,
        },
        orders: &BTreeMap::new(),
    };
    observer.planned(&[(service.clone(), Vec::new())])?;
    let committed = commit(&ex, inst.id.clone(), svc, caps)?;
    record_takes(deps, &ex.project, granted_takes);
    let announced = snapshot(&ex, std::slice::from_ref(&committed))?;
    drop(lock);
    announce_committed(&ex, &announced)?;
    let settled = wait_ready(&ex, std::slice::from_ref(&committed))?;
    report(&ex, committed, &settled)
}

/// The config that decides the restart, the project to lock, and the checkout of `cwd`.
/// With `instance`, the config is that of the instance's checkout, and the checkout of
/// `cwd` is still the one that "this checkout" in a refusal means.
fn restart_project(
    deps: &Deps,
    req: &RestartRequest,
) -> Result<(LoadedConfig, ProjectId, PathBuf), AppError> {
    let (loaded, project) = load_project(deps, &req.cwd)?;
    let here = loaded.checkout.root.clone();
    let Some(id) = &req.instance else {
        return Ok((loaded, project, here));
    };
    let inst = project_instance(deps, &project, id)?;
    if inst.key.service != req.service {
        return Err(AppError::Usage(format!(
            "{} is an instance of {}, not of {}",
            id.0, inst.key.service.0, req.service.0
        )));
    }
    let (own, own_project) = load_project(deps, &inst.key.checkout)?;
    if own_project != project {
        return Err(AppError::NotFound(format!(
            "instance '{}': its checkout is now another project",
            id.0
        )));
    }
    Ok((own, project, here))
}

/// The instance to restart: the exact `instance`, else the one `pick_instance` chooses.
fn restart_target<'a>(
    scene: &'a Scene<'_>,
    req: &RestartRequest,
    key: &SessionKey,
) -> Result<&'a Instance, AppError> {
    let found = match &req.instance {
        Some(id) => scene.instances.iter().find(|i| i.id == *id),
        None => pick_instance(
            &scene.instances,
            &req.service,
            &scene.loaded.checkout.root,
            Some(key),
            req.variant.as_ref(),
        ),
    };
    found.ok_or_else(|| {
        AppError::NotFound(format!(
            "no instance of {} to restart",
            named(&req.service, req.variant.as_ref())
        ))
    })
}

/// The capabilities named by `take` (`all` = every capability the service lists).
fn take_caps(
    loaded: &LoadedConfig,
    svc: &ServiceConfig,
    take: &Take,
) -> Result<BTreeSet<CapabilityName>, AppError> {
    let mut caps = BTreeSet::new();
    if take.all {
        caps.extend(svc.capabilities.iter().cloned());
    }
    for cap in &take.named {
        if !loaded.config.capabilities.contains_key(cap) {
            return Err(AppError::Usage(format!("unknown capability '{}'", cap.0)));
        }
        if !svc.capabilities.contains(cap) {
            return Err(AppError::Usage(format!(
                "{} does not use capability '{}'",
                svc.name.0, cap.0
            )));
        }
        caps.insert(cap.clone());
    }
    Ok(caps)
}

/// Plans each capability of `inst` with the grant views that `up` uses. Takes are
/// planned first; their Stop victims then do not count for the grant rule.
fn plan_caps(
    scene: &Scene<'_>,
    svc: &ServiceConfig,
    inst: &Instance,
    wanted: &BTreeSet<CapabilityName>,
    take: &Take,
) -> Result<CapPlan, AppError> {
    let cfg = &scene.loaded.config;
    // An instance in a variant never holds a capability.
    let in_variant = inst.key.variant.is_some();
    if in_variant && !wanted.is_empty() {
        return Err(AppError::Usage(format!(
            "{} is in a variant, and an instance in a variant never holds a capability",
            inst.id.0
        )));
    }
    let is_on = |cap: &CapabilityName| inst.capabilities.get(cap).is_some_and(|g| g.on);
    let listed: Vec<_> = svc
        .capabilities
        .iter()
        .filter_map(|cap| cfg.capabilities.get(cap).map(|c| (cap, &c.decl)))
        .collect();
    let mut plan = CapPlan::default();
    let mut evicted = BTreeSet::new();
    for (cap, decl) in listed
        .iter()
        .filter(|(c, _)| wanted.contains(*c) && !is_on(c))
    {
        let req = TakeRequest {
            requester: inst.id.clone(),
            requester_session: scene.caller.key(),
            requester_kind: scene.caller.kind,
            from: take.from.clone(),
            force: take.force,
        };
        let views = scene.grant_views(cap, &evicted);
        let taken = plan_take(decl, &req, &views).map_err(|refusal| AppError::TakeRefused {
            service: svc.name.clone(),
            cap: (*cap).clone(),
            refusal,
        })?;
        if let TakePlan::Evict {
            victim,
            action: VictimAction::Stop,
        } = &taken
        {
            evicted.insert(victim.clone());
        }
        plan.granted.insert((*cap).clone());
        plan.takes.push(PlannedTake {
            service: svc.name.clone(),
            cap: (*cap).clone(),
            requester: inst.id.clone(),
            plan: taken,
        });
    }
    let mut excluded = evicted;
    excluded.insert(inst.id.clone());
    for (cap, decl) in &listed {
        if is_on(cap) || plan.granted.contains(*cap) {
            continue;
        }
        if !in_variant && auto_grant(decl, inst.is_primary, &scene.grant_views(cap, &excluded)) {
            plan.granted.insert((*cap).clone());
        } else {
            plan.caps_off.insert((*cap).clone());
        }
    }
    plan.freed = inst
        .capabilities
        .iter()
        .filter(|(cap, g)| g.on && !listed.iter().any(|(c, _)| c == cap))
        .map(|(cap, _)| cap.clone())
        .collect();
    plan.caps_off.extend(plan.freed.iter().cloned());
    Ok(plan)
}

/// Writes the take victims' requests first (as `up` does), then the restart
/// request, then stores the instance as Restarting and emits the events.
fn commit(
    ex: &Exec<'_>,
    id: InstanceId,
    svc: &ServiceConfig,
    caps: CapPlan,
) -> Result<Committed, AppError> {
    let mut notify_errors = free_slots(ex, &[], &caps.takes, &[])?;
    let mut inst = load(ex, &id)?;
    let mut own = Requests::default();
    own.queue(&inst, restart_request(ex, &inst, caps.caps_off));
    notify_errors.extend(own.send(ex.deps)?);

    let now = ex.deps.clock.now();
    for cap in &caps.granted {
        let grant = Grant::on(now);
        inst.capabilities.insert(cap.clone(), grant);
    }
    for cap in &caps.freed {
        let grant = Grant::off();
        inst.capabilities.insert(cap.clone(), grant);
    }
    inst.apply(InstanceEvent::RestartRequested, now)?;
    ex.deps.store.put_instance(&inst)?;

    let note = ex.note.as_ref().map(|n| n.as_str().to_owned());
    emit(
        ex.deps,
        &inst,
        Some(ex.actor()),
        EventKind::Restarted { note },
    )?;
    for cap in caps.granted {
        emit(
            ex.deps,
            &inst,
            Some(ex.actor()),
            EventKind::CapabilityGranted { cap },
        )?;
    }
    for cap in caps.freed {
        emit(
            ex.deps,
            &inst,
            Some(ex.actor()),
            EventKind::CapabilitySlotFreed { cap },
        )?;
    }
    if let Some(e) = notify_errors.into_iter().next() {
        return Err(e);
    }
    Ok(Committed {
        service: svc.name.clone(),
        instance: id,
        action: UpAction::Restarted,
        stale: None,
        wait: Some(launch_plan(ex.deps, &ex.loaded.config, svc)?.ready.timeout),
        new_claim: false,
    })
}
