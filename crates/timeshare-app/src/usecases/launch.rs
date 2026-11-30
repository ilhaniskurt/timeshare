//! Launch rendering and port choice, shared by Up, Restart and Supervise.

use crate::config::{ProjectConfig, ServiceConfig, Toggle};
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::lock::LockGuard;
use crate::ports::process::ResolvedLaunch;
use crate::runtime::{LaunchPlan, ReadyCheck, RuntimeAdapter};
use crate::usecases::config_error;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::instance::Instance;
use timeshare_domain::ports::{PortRequest, choose_port};
use timeshare_domain::telemetry::Fact;
use timeshare_domain::template::{TemplateVars, render};
use timeshare_domain::time::Timestamp;

/// Renders the launch of `inst`: the runtime plan with `svc.args` appended, `svc.env`
/// merged over the plan's env, and the `without.<cap>` env and args of every capability
/// the instance does not hold. `peers` gives `{services.<name>.…}` (port, url).
pub fn render_launch(
    deps: &Deps,
    cfg: &ProjectConfig,
    svc: &ServiceConfig,
    inst: &Instance,
    peers: &BTreeMap<ServiceName, (u16, String)>,
) -> Result<(ResolvedLaunch, LaunchPlan), AppError> {
    let plan = launch_plan(deps, cfg, svc)?;
    let vars = TemplateVars {
        port: Some(inst.port),
        scheme: inst.scheme.clone(),
        checkout: inst.key.checkout.clone(),
        state_dir: deps.store.ensure_project_dir(&inst.key.project)?,
        services: peers.clone(),
    };
    let off: Vec<&Toggle> = svc
        .without
        .iter()
        .filter(|(cap, _)| !inst.capabilities.get(*cap).is_some_and(|g| g.on))
        .map(|(_, toggle)| toggle)
        .collect();
    let fill = |s: &String| render(s, &vars).map_err(|e| config_error(e.to_string()));
    let argv = plan
        .argv
        .iter()
        .chain(&svc.args)
        .chain(off.iter().flat_map(|t| &t.args))
        .map(fill)
        .collect::<Result<Vec<_>, _>>()?;
    let mut env = plan.env.clone();
    env.extend(svc.env.clone());
    for toggle in off {
        env.extend(toggle.env.clone());
    }
    let env = env
        .iter()
        .map(|(k, v)| Ok((k.clone(), fill(v)?)))
        .collect::<Result<BTreeMap<_, _>, AppError>>()?;
    let launch = ResolvedLaunch {
        argv,
        cwd: plan.cwd.clone(),
        env,
        stdin: plan.stdin,
    };
    Ok((launch, plan))
}

/// The runtime's still-templated plan for `svc`, with `svc.ready` applied.
///
/// An `http` path wins over `tcp` when both are set. `insecure_tls` without a path
/// applies to the adapter's own Http check.
pub(crate) fn launch_plan(
    deps: &Deps,
    cfg: &ProjectConfig,
    svc: &ServiceConfig,
) -> Result<LaunchPlan, AppError> {
    let mut plan = runtime_of(deps, svc)?.plan(svc, &cfg.root)?;
    if let Some(o) = &svc.ready {
        if let Some(path) = &o.http {
            let default_insecure = match plan.ready.check {
                ReadyCheck::Http { insecure_tls, .. } => insecure_tls,
                ReadyCheck::Tcp => false,
            };
            plan.ready.check = ReadyCheck::Http {
                path: path.clone(),
                insecure_tls: o.insecure_tls.unwrap_or(default_insecure),
            };
        } else if o.tcp {
            plan.ready.check = ReadyCheck::Tcp;
        } else if let (Some(insecure), ReadyCheck::Http { insecure_tls, .. }) =
            (o.insecure_tls, &mut plan.ready.check)
        {
            *insecure_tls = insecure;
        }
        if let Some(secs) = o.timeout_s {
            plan.ready.timeout = Duration::from_secs(secs);
        }
    }
    Ok(plan)
}

/// The adapter named by `svc.runtime`.
pub(crate) fn runtime_of<'a>(
    deps: &'a Deps,
    svc: &ServiceConfig,
) -> Result<&'a dyn RuntimeAdapter, AppError> {
    deps.runtimes
        .get(&svc.runtime)
        .ok_or_else(|| config_error(format!("unknown runtime '{}'", svc.runtime)))
}

/// Chooses a port for a new instance of `svc` under the ports lock. Ports of every
/// instance on the machine that is not Stopped count as taken.
///
/// Returns the ports lock with the port. Ports are machine-global, so the caller keeps
/// the guard until the instance with this port is written. Take it inside the
/// project lock. A primary instance that misses its preferred port counts as
/// `PortReassigned` in `project`.
pub(crate) fn allocate_port(
    deps: &Deps,
    svc: &ServiceConfig,
    is_primary: bool,
    now: Timestamp,
    project: &ProjectId,
) -> Result<(u16, LockGuard), AppError> {
    let ports = deps.lock.ports()?;
    let taken: BTreeSet<u16> = deps
        .store
        .instances()?
        .iter()
        .filter(|i| !i.state.is_stopped())
        .map(|i| i.port)
        .collect();
    let bad = deps.store.bad_ports(now)?;
    let range = deps.settings.port_range.clone();
    let request = PortRequest {
        preferred: svc.preferred_port,
        is_primary,
        range: range.clone(),
    };
    let port =
        choose_port(&request, &taken, &bad, |p| deps.ports.bindable(p)).ok_or_else(|| {
            AppError::Internal(format!("no free port in {}-{}", range.start(), range.end()))
        })?;
    if is_primary && svc.preferred_port.is_some_and(|p| p != port) {
        deps.record_at(project, &[Fact::PortReassigned], now);
    }
    Ok((port, ports))
}
