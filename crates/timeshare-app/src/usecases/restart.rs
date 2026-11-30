//! `restart`: relaunch an instance in place, optionally taking capability slots.

use crate::config::ServiceConfig;
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::CallerHint;
use crate::usecases::caller::{check_services, emit, load_project, pick_instance, touch_session};
use crate::usecases::claims_view::busy_unsettled;
use crate::usecases::launch::launch_plan;
use crate::usecases::requests::Requests;
use crate::usecases::scene::Scene;
use crate::usecases::take::Take;
use crate::usecases::up::{ServiceReport, UpAction};
use crate::usecases::up_exec::{
    Committed, Exec, free_slots, gained_takes, load, record_takes, report, restart_request,
    wait_ready,
};
use crate::usecases::up_observer::{Silent, UpOptions};
use crate::usecases::up_plan::{PlannedTake, record_refusal};
use std::collections::BTreeSet;
use std::path::PathBuf;
use timeshare_domain::capability::{
    Grant, TakePlan, TakeRequest, VictimAction, auto_grant, plan_take,
};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{CapabilityName, InstanceId, ServiceName};
use timeshare_domain::instance::{Instance, InstanceEvent};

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
    pub service: ServiceName,
    pub take: Take,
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
    let service = &req.service;
    let force = req.take.force;
    let caller = deps.sessions.resolve(&req.hint)?;
    let key = caller.key();
    let (loaded, project) = load_project(deps, &req.cwd)?;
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
    let inst = pick_instance(&scene.instances, service, &loaded.checkout.root, Some(&key))
        .ok_or_else(|| AppError::NotFound(format!("no instance of {} to restart", service.0)))?;
    if scene.unsettled.contains(&inst.id) {
        let pending = scene.pending.contains(&inst.id);
        return Err(busy_unsettled(inst, &loaded.checkout.root, pending));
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
        note: claim.and_then(|c| c.note.clone()),
        options: &UpOptions {
            observer: &Silent,
            wait_on_join: false,
        },
    };
    let committed = commit(&ex, inst.id.clone(), svc, caps)?;
    record_takes(deps, &ex.project, granted_takes);
    drop(lock);
    let outcomes = wait_ready(&ex, std::slice::from_ref(&committed))?;
    report(&ex, committed, &outcomes)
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
        if auto_grant(decl, inst.is_primary, &scene.grant_views(cap, &excluded)) {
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
    })
}
