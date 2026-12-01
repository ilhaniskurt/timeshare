//! `timeshare doctor`.

use super::{Call, Ctx, rich, warning_lines};
use crate::compose::{EnvSnapshot, install_deps};
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::IdSourceKind;
use timeshare_app::usecases::doctor::{ConfigStatus, DoctorReport, doctor};

/// `doctor` as JSON.
#[derive(Serialize)]
pub(crate) struct DoctorView {
    pub(super) identity: Option<IdentityView>,
    pub(super) identity_error: Option<String>,
    pub(super) state_dir: String,
    pub(super) config: Option<String>,
    pub(super) config_error: Option<String>,
    /// True when `config_error` is a `timeshare.toml` that does not load, not a missing one.
    /// It is not in the JSON.
    #[serde(skip)]
    pub(super) config_invalid: bool,
    pub(super) ports: Vec<PortView>,
    pub(super) platform: String,
    pub(super) install: Option<String>,
    pub(super) install_error: Option<String>,
    pub(super) binary: String,
    pub(super) state_schema: u32,
    /// The global limit; `null` is no limit.
    pub(super) max_instances: Option<u32>,
    pub(super) telemetry: TelemetryView,
    pub(super) warnings: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct TelemetryView {
    pub(super) enabled: bool,
    pub(super) dir: Option<String>,
}

#[derive(Serialize)]
pub(super) struct IdentityView {
    pub(super) session_id: String,
    pub(super) source: &'static str,
}

#[derive(Serialize)]
pub(super) struct PortView {
    pub(super) service: String,
    pub(super) port: u16,
    pub(super) status: String,
}

/// How doctor names an id source.
fn source_text(kind: IdSourceKind) -> &'static str {
    match kind {
        IdSourceKind::Flag => "flag",
        IdSourceKind::HookStdin => "hook",
        IdSourceKind::EnvClaudeSessionId => "env CLAUDE_CODE_SESSION_ID",
        IdSourceKind::EnvTimeshareSession => "env TIMESHARE_SESSION",
        IdSourceKind::AnchorRegistry => "anchor-registry",
        IdSourceKind::Anchor => "anchor",
        IdSourceKind::Human => "human",
    }
}

impl From<DoctorReport> for DoctorView {
    fn from(r: DoctorReport) -> Self {
        let (identity, identity_error) = match r.identity {
            Ok((session_id, kind)) => (
                Some(IdentityView {
                    session_id,
                    source: source_text(kind),
                }),
                None,
            ),
            Err(e) => (None, Some(e)),
        };
        let config_invalid = matches!(r.config, ConfigStatus::Invalid(_));
        let (config, config_error) = match r.config {
            ConfigStatus::Loaded(summary) => (Some(summary), None),
            ConfigStatus::Missing(why) => (None, Some(why)),
            ConfigStatus::Invalid(e) => (None, Some(e.to_string())),
        };
        let (install, install_error) = match r.install {
            Ok(line) => (Some(line), None),
            Err(e) => (None, Some(e)),
        };
        Self {
            identity,
            identity_error,
            state_dir: r.state_dir.display().to_string(),
            config,
            config_error,
            config_invalid,
            ports: r
                .ports
                .into_iter()
                .map(|(service, port, status)| PortView {
                    service: service.0,
                    port,
                    status,
                })
                .collect(),
            platform: r.platform,
            install,
            install_error,
            binary: r.binary,
            state_schema: timeshare_infra::STATE_SCHEMA,
            max_instances: r.max_instances,
            telemetry: TelemetryView {
                enabled: r.telemetry.is_some(),
                dir: r.telemetry.map(|d| d.display().to_string()),
            },
            warnings: r.warnings,
        }
    }
}

/// Exits 3 (`config_error`) when a `timeshare.toml` exists but does not load. A missing
/// file is not a failure: doctor also checks the identity outside a project.
pub(crate) fn run(ctx: &Ctx) -> Done {
    match wait(&ctx.screen.err, "Checking", || view(&ctx.call())) {
        (view, None) => ctx.emit_rich(&Ok::<_, AppError>(view), human, |v, look| {
            rich::doctor::block(v, look.width).render(look)
        }),
        (view, Some(err)) => ctx.emit_failed_report_rich(&view, &err, human, |v, look| {
            rich::doctor::block(v, look.width).render(look)
        }),
    }
}

/// Runs `doctor` and returns its JSON view, with the error of a `timeshare.toml` that
/// exists but does not load.
pub(crate) fn view(call: &Call<'_>) -> (DoctorView, Option<AppError>) {
    let install = install_deps(&EnvSnapshot::capture());
    let report = doctor(call.deps, call.cwd, call.hint, Some(&install));
    let invalid = match &report.config {
        ConfigStatus::Invalid(e) => Some(AppError::Config(e.clone())),
        ConfigStatus::Loaded(_) | ConfigStatus::Missing(_) => None,
    };
    (DoctorView::from(report), invalid)
}

fn human(v: &DoctorView) -> String {
    let mut out = Vec::new();
    match (&v.identity, &v.identity_error) {
        (Some(id), _) => out.push(format!(
            "identity: {} (source: {})",
            id.session_id, id.source
        )),
        (None, e) => out.push(format!(
            "identity: none ({})",
            e.as_deref().unwrap_or("unknown")
        )),
    }
    out.push(format!("state dir: {}", v.state_dir));
    match (&v.config, &v.config_error) {
        (Some(summary), _) => out.push(format!("config: {summary}")),
        (None, e) => out.push(format!("config: {}", e.as_deref().unwrap_or("unknown"))),
    }
    out.extend(
        v.ports
            .iter()
            .map(|p| format!("port {} ({}): {}", p.port, p.service, p.status)),
    );
    out.push(format!("platform: {}", v.platform));
    match (&v.install, &v.install_error) {
        (Some(line), _) => out.push(format!("install: {line}")),
        (None, e) => out.push(format!(
            "install: unknown ({})",
            e.as_deref().unwrap_or("unknown")
        )),
    }
    out.push(format!("binary: {}", v.binary));
    out.push(match v.max_instances {
        Some(n) => format!("max_instances: {n}"),
        None => "max_instances: none".to_owned(),
    });
    out.push(match &v.telemetry.dir {
        Some(dir) => format!("telemetry: on ({dir})"),
        None => "telemetry: off".to_owned(),
    });
    warning_lines(&mut out, &v.warnings);
    out.join("\n")
}
