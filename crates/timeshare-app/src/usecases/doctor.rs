//! `doctor`: what timeshare sees, with every problem as text.

use crate::config::ProjectConfig;
use crate::deps::{Deps, InstallDeps};
use crate::ports::config::ConfigError;
use crate::ports::session::{CallerHint, IdSourceKind};
use crate::ports::store::StoreError;
use crate::usecases::claims_view::orphan_warning;
use crate::usecases::install::{detect_install, install_line};
use crate::usecases::list::same_name_warnings;
use crate::usecases::up_plan::project_of;
use std::path::{Path, PathBuf};
use timeshare_domain::ids::ServiceName;
use timeshare_domain::instance::Instance;
use timeshare_domain::process::may_signal;

/// What `doctor` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorReport {
    /// The session id and where it came from.
    pub identity: Result<(String, IdSourceKind), String>,
    pub state_dir: PathBuf,
    /// Whether the project config loaded.
    pub config: ConfigStatus,
    /// Each service with a preferred port: the port and what uses it.
    pub ports: Vec<(ServiceName, u16, String)>,
    pub platform: String,
    /// How the binary was installed, or why that is unknown. `Ok("")` when `doctor` ran
    /// without install deps.
    pub install: Result<String, String>,
    /// The path of the running binary. Empty when it is unknown.
    pub binary: String,
    /// The global `max_instances`; `None` is no limit.
    pub max_instances: Option<u32>,
    /// The telemetry directory, or `None` when telemetry is off.
    pub telemetry: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// What `doctor` found about the project config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigStatus {
    /// It loaded: `<name> (<N> services)`.
    Loaded(String),
    /// No `timeshare.toml` covers the directory.
    Missing(String),
    /// A `timeshare.toml` exists but does not load.
    Invalid(ConfigError),
}

/// Probes the setup. It never fails: each probe that fails shows up as text. `install` is
/// `None` where the install source does not matter, such as the hook path.
pub fn doctor(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    install: Option<&InstallDeps>,
) -> DoctorReport {
    let identity = deps
        .sessions
        .resolve(hint)
        .map(|c| (c.session_id.0, c.source))
        .map_err(|e| e.to_string());
    let mut warnings = Vec::new();
    let live = match deps.store.instances() {
        Ok(all) => Some(
            all.into_iter()
                .filter(|i| !i.state.is_stopped())
                .collect::<Vec<_>>(),
        ),
        // `unreadable` below names each file with a schema above ours: one warning per file.
        Err(StoreError::Schema { .. }) => None,
        Err(e) => {
            warnings.push(format!("could not read the instances: {e}"));
            None
        }
    };
    match deps.store.unreadable() {
        Ok(files) => warnings.extend(
            files
                .into_iter()
                .map(|(path, why)| format!("unreadable state file {}: {why}", path.display())),
        ),
        Err(e) => warnings.push(format!("could not list the unreadable state files: {e}")),
    }
    let (config, ports) = match deps.config.load(cwd, &deps.runtimes) {
        Ok(Some(loaded)) => {
            let cfg = &loaded.config;
            if let Some(live) = &live {
                warnings.extend(same_name_warnings(deps, cfg, &project_of(&loaded), live));
            }
            let summary = format!("{} ({} services)", cfg.name, cfg.services.len());
            (
                ConfigStatus::Loaded(summary),
                port_rows(deps, cfg, live.as_deref()),
            )
        }
        Ok(None) => (
            ConfigStatus::Missing(format!("no timeshare.toml covers {}", cwd.display())),
            Vec::new(),
        ),
        Err(e) => (ConfigStatus::Invalid(e), Vec::new()),
    };
    if let Some(live) = &live {
        warnings.extend(instance_warnings(deps, live));
    }
    let (install, binary) = install_report(install, &mut warnings);
    DoctorReport {
        identity,
        state_dir: deps.store.root().to_path_buf(),
        config,
        ports,
        platform: deps.settings.platform.clone(),
        install,
        binary,
        max_instances: deps.settings.max_instances,
        telemetry: deps.telemetry.as_ref().map(|t| t.store.root()),
        warnings,
    }
}

/// The install line and the binary path; probe failures go to `warnings`.
fn install_report(
    install: Option<&InstallDeps>,
    warnings: &mut Vec<String>,
) -> (Result<String, String>, String) {
    let Some(install) = install else {
        return (Ok(String::new()), String::new());
    };
    let binary = install
        .exe
        .path()
        .map_or_default(|p| p.display().to_string());
    match detect_install(install) {
        Ok(found) => {
            warnings.extend(found.warnings.iter().cloned());
            (Ok(install_line(&found)), binary)
        }
        Err(e) => (Err(e.to_string()), binary),
    }
}

fn port_rows(
    deps: &Deps,
    cfg: &ProjectConfig,
    live: Option<&[Instance]>,
) -> Vec<(ServiceName, u16, String)> {
    cfg.services
        .values()
        .filter_map(|svc| Some((svc.name.clone(), svc.preferred_port?)))
        .map(|(name, port)| {
            let status = match live {
                Some(live) => port_status(deps, port, live),
                None => "unknown (the instances could not be read)".to_owned(),
            };
            (name, port, status)
        })
        .collect()
}

fn port_status(deps: &Deps, port: u16, live: &[Instance]) -> String {
    if let Some(inst) = live.iter().find(|i| i.port == port) {
        return format!("used by instance {}", inst.id.0);
    }
    match deps.ports.listener(port) {
        None => "free".to_owned(),
        Some(info) => match (info.pid, info.cmd) {
            (Some(pid), Some(cmd)) => format!("foreign listener (pid {pid} `{cmd}`)"),
            (Some(pid), None) => format!("foreign listener (pid {pid})"),
            (None, _) => "foreign listener (owner unknown)".to_owned(),
        },
    }
}

/// Orphan groups that wait for a reap, and the count of instances with a dead supervisor.
fn instance_warnings(deps: &Deps, live: &[Instance]) -> Vec<String> {
    let mut warnings: Vec<String> = live.iter().filter_map(orphan_warning).collect();
    let dead = live
        .iter()
        .filter(|i| {
            i.supervisor
                .as_ref()
                .is_none_or(|s| !may_signal(deps.identity.probe(s)))
        })
        .count();
    if dead > 0 {
        warnings.push(format!("{dead} instance(s) with a dead supervisor"));
    }
    warnings
}
