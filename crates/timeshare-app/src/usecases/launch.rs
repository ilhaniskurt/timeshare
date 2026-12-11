//! Launch rendering and port choice, shared by Up, Restart and Supervise.

use crate::config::{ProjectConfig, ServiceConfig, Toggle, VariantService};
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::lock::LockGuard;
use crate::ports::process::ResolvedLaunch;
use crate::runtime::{LaunchPlan, ReadyCheck, RuntimeAdapter};
use crate::usecases::config_error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use timeshare_domain::env_file::parse_env_file;
use timeshare_domain::ids::{ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::Instance;
use timeshare_domain::ports::{PortRequest, choose_port};
use timeshare_domain::telemetry::Fact;
use timeshare_domain::template::{TemplateVars, render};
use timeshare_domain::time::Timestamp;

/// Renders the launch of `inst`: the runtime plan with `svc.args` appended, and the env of
/// the plan, then `svc.env`, then the pairs of the variant's env file, then the variant's
/// `env`, then the `--env` pairs of the instance (`Instance.env_overrides`, no templates),
/// then the `without.<cap>` env of every capability the instance does not hold. For
/// an instance in a variant, the variant's `args` go after `svc.args`, and the env file is
/// read now, so a relaunch sees its current content. Its values are not templates.
/// `peers` gives `{services.<name>.…}` (port, url).
pub fn render_launch(
    deps: &Deps,
    cfg: &ProjectConfig,
    svc: &ServiceConfig,
    inst: &Instance,
    peers: &BTreeMap<ServiceName, (u16, String)>,
) -> Result<(ResolvedLaunch, LaunchPlan), AppError> {
    let plan = launch_plan(deps, cfg, svc)?;
    let variant = inst.key.variant.as_ref();
    let (applied, settings) = service_in(cfg, svc, variant, inst.variant_origin.is_adhoc())?;
    let file_env = match variant {
        Some(v) if !inst.variant_origin.is_adhoc() => env_file_pairs(deps, cfg, v, &svc.name)?,
        _ => BTreeMap::new(),
    };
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
    let fill_map = |env: &BTreeMap<String, String>| {
        env.iter()
            .map(|(k, v)| Ok((k.clone(), fill(v)?)))
            .collect::<Result<BTreeMap<_, _>, AppError>>()
    };
    let argv = plan
        .argv
        .iter()
        .chain(&applied.args)
        .chain(off.iter().flat_map(|t| &t.args))
        .map(fill)
        .collect::<Result<Vec<_>, _>>()?;
    let mut env = fill_map(&plan.env)?;
    env.extend(fill_map(&svc.env)?);
    env.extend(file_env);
    if let Some(settings) = settings {
        env.extend(fill_map(&settings.env)?);
    }
    env.extend(inst.env_overrides.clone());
    for toggle in off {
        env.extend(fill_map(&toggle.env)?);
    }
    let launch = ResolvedLaunch {
        argv,
        cwd: plan.cwd.clone(),
        env,
        stdin: plan.stdin,
    };
    Ok((launch, plan))
}

/// `svc` as it runs in `variant` (`ServiceConfig::in_variant`), and the settings that the
/// variant has for it. No variant gives `svc` as it is. An `adhoc` variant (made by
/// `--env`, not in the config) has no settings, also when the config has a variant of that
/// name now. Any other variant that the config does not have is a config error: the config
/// changed since the instance started.
pub(crate) fn service_in<'c>(
    cfg: &'c ProjectConfig,
    svc: &ServiceConfig,
    variant: Option<&VariantName>,
    adhoc: bool,
) -> Result<(ServiceConfig, Option<&'c VariantService>), AppError> {
    let Some(name) = variant else {
        return Ok((svc.clone(), None));
    };
    if adhoc {
        return Ok((svc.in_variant(None), None));
    }
    let settings = cfg
        .variants
        .get(name)
        .ok_or_else(|| config_error(format!("variant '{}' is not in timeshare.toml", name.0)))?
        .services
        .get(&svc.name);
    Ok((svc.in_variant(settings), settings))
}

/// The pairs of the env file that `variant` gives for `service`, read through the port.
/// No env file is no pairs. A file that is missing or does not parse is a config error that
/// names the path and, for a bad line, its number and kind, never its text.
pub(crate) fn env_file_pairs(
    deps: &Deps,
    cfg: &ProjectConfig,
    variant: &VariantName,
    service: &ServiceName,
) -> Result<BTreeMap<String, String>, AppError> {
    let settings = cfg
        .variants
        .get(variant)
        .ok_or_else(|| config_error(format!("variant '{}' is not in timeshare.toml", variant.0)))?;
    let Some(written) = settings
        .services
        .get(service)
        .and_then(|s| s.env_file.as_deref())
    else {
        return Ok(BTreeMap::new());
    };
    let home = deps.env_files.home();
    if written.starts_with("~") && home.is_none() {
        return Err(config_error(format!(
            "env file {} of variant '{}' is in the home directory, and there is none",
            written.display(),
            variant.0
        )));
    }
    let path = settings
        .env_file_path(
            service,
            &cfg.root,
            home.as_deref().unwrap_or_else(|| Path::new("/")),
        )
        .unwrap_or_else(|| written.to_path_buf());
    let in_variant = |why: &dyn std::fmt::Display| {
        config_error(format!(
            "env file {} of variant '{}': {why}",
            path.display(),
            variant.0
        ))
    };
    let text = deps.env_files.read(&path).map_err(|e| in_variant(&e))?;
    parse_env_file(&text).map_err(|e| in_variant(&e))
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
