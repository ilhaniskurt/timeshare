//! `timeshare up [service…]`, and the service lines and errors that `restart` shares.

use super::rich::up::Took;
use super::{Call, Ctx, HolderView, holders_text, names, rich};
use crate::args::UpArgs;
use crate::output::{Done, hint_lines, lines_text, say};
use crate::term::look::Look;
use crate::term::up_live::{Area, Board, Row, Stage, took_of};
use serde::Serialize;
use std::collections::BTreeMap;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::usecases::activity::record_work_dir;
use timeshare_app::usecases::take::Take;
use timeshare_app::usecases::up::{ServiceReport, UpAction, UpReport, UpRequest, up, up_with};
use timeshare_app::usecases::up_observer::{LISTENING_WARNING, UpOptions as Watch};
use timeshare_domain::ids::VariantName;
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::resolution::{MismatchReport, Mode};

/// `up` as JSON.
#[derive(Serialize)]
pub(crate) struct UpView {
    pub(super) services: Vec<ServiceView>,
}

/// One service of an `up` or `restart`, as JSON.
#[derive(Serialize)]
pub(crate) struct ServiceView {
    pub(super) service: String,
    instance: String,
    pub(super) url: String,
    port: u16,
    pub(super) action: &'static str,
    /// The variant the instance runs in; `null` for a default instance.
    pub(super) variant: Option<String>,
    /// The groups that differ, for `joined_despite_mismatch`.
    pub(super) mismatch: Option<Vec<String>>,
    pub(super) readiness: Option<&'static str>,
    pub(super) holders: Vec<HolderView>,
    pub(super) capabilities: BTreeMap<String, bool>,
    pub(super) stale: Option<Vec<String>>,
    pub(super) warnings: Vec<String>,
    /// Who started the instance, or its branch: for the summary of a dev run.
    #[serde(skip)]
    pub(super) note: Option<String>,
}

impl From<&ServiceReport> for ServiceView {
    fn from(r: &ServiceReport) -> Self {
        let (action, mismatch) = match &r.action {
            UpAction::Joined => ("joined", None),
            UpAction::JoinedDespiteMismatch { groups } => {
                ("joined_despite_mismatch", Some(groups.clone()))
            }
            UpAction::Started => ("started", None),
            UpAction::RestartedCrashed | UpAction::Restarted | UpAction::Reconnected => {
                ("restarted", None)
            }
        };
        Self {
            service: r.service.0.clone(),
            instance: r.instance.0.clone(),
            url: r.url.clone(),
            port: r.port,
            action,
            variant: r.variant.as_ref().map(|v| v.0.clone()),
            mismatch,
            readiness: r.readiness.map(ReadinessOutcome::word),
            holders: r.holders.iter().map(HolderView::from).collect(),
            capabilities: r
                .capabilities
                .iter()
                .map(|(cap, on)| (cap.0.clone(), *on))
                .collect(),
            stale: r.stale.clone(),
            warnings: r.warnings.clone(),
            note: None,
        }
    }
}

impl ServiceView {
    /// A service as a dev run ended it: the run records no holders, capabilities or port.
    pub(super) fn of_run(
        row: &Row,
        url: &str,
        action: &'static str,
        outcome: ReadinessOutcome,
    ) -> Self {
        let warnings = if outcome == ReadinessOutcome::Listening {
            vec![LISTENING_WARNING.to_owned()]
        } else {
            Vec::new()
        };
        Self {
            service: row.service.clone(),
            instance: String::new(),
            url: url.to_owned(),
            port: 0,
            action,
            variant: None,
            mismatch: None,
            readiness: Some(outcome.word()),
            holders: Vec::new(),
            capabilities: BTreeMap::new(),
            stale: None,
            warnings,
            note: row.note.clone(),
        }
    }
}

/// The rows of a run as `up` prints its summary: every service that reached an outcome. A
/// row that waits or still starts is left out.
pub(super) fn rows_summary(rows: &[Row], look: &Look, took: &Took) -> String {
    let services: Vec<ServiceView> = rows
        .iter()
        .filter_map(|row| match &row.stage {
            Stage::Done {
                outcome,
                url,
                action,
                ..
            } => Some(ServiceView::of_run(row, url, action, *outcome)),
            Stage::Pending | Stage::Starting { .. } => None,
        })
        .collect();
    rich::up::block_with(&services, look, took).render(look)
}

/// On a rich stderr, the services of a run that are up, above the error that the caller
/// prints next: what stays up when a later service fails. Prints nothing when none is.
pub(super) fn say_settled(look: &Look, rows: &[Row]) {
    if !look.rich {
        return;
    }
    let up: Vec<Row> = rows
        .iter()
        .filter(|r| {
            matches!(
                r.stage,
                Stage::Done {
                    outcome: ReadinessOutcome::Answered | ReadinessOutcome::Listening,
                    ..
                }
            )
        })
        .cloned()
        .collect();
    if !up.is_empty() {
        say(&format!("{}\n\n", rows_summary(&up, look, &took_of(&up))));
    }
}

pub(crate) fn run(ctx: &Ctx, args: UpArgs) -> Done {
    let mode = args.mode();
    let mut took = Took::new();
    let result = args.take.take().and_then(|take| {
        let variant = args.variant()?;
        let env = args.env()?;
        let options = UpOptions {
            mode,
            shared_deps: args.shared_deps,
            take,
            note: args.note,
            variant,
            env,
        };
        let req = request(&ctx.call(), &args.services, options);
        let (result, waited) = view_live(ctx, &req);
        took = waited;
        note_work_dir(&ctx.call(), &result);
        result
    });
    ctx.emit_all(
        &result,
        human,
        |v, look| rich::up::summary(v, look, &took),
        up_error_text,
    )
}

/// [`view`], and on a rich stderr with the rows of the services drawn while it waits. The
/// rows are gone when this returns. With them, how long each service that was waited for took.
fn view_live(ctx: &Ctx, req: &UpRequest) -> (Result<UpView, AppError>, Took) {
    let look = ctx.screen.err;
    if !look.rich {
        return (view(&ctx.deps, req), Took::new());
    }
    let area = Area::start(look, &ctx.deps, Board::new(), "Resolving services");
    let watch = Watch {
        observer: area.board(),
        wait_on_join: false,
    };
    let result = up_with(&ctx.deps, req, &watch).map(|r| to_view(&r));
    let rows = area.finish();
    if result.is_err() {
        say_settled(&look, &rows);
    }
    (result, took_of(&rows))
}

fn to_view(r: &UpReport) -> UpView {
    UpView {
        services: r.services.iter().map(ServiceView::from).collect(),
    }
}

/// Stores the directory of `call` (its cwd, not the checkout root) as the working directory
/// of the caller's session after an `up` or `restart` that reached its services: it
/// succeeded, or the instance runs but is not ready. A failure to store it is dropped: the
/// viewer only loses a hint.
pub(crate) fn note_work_dir<T>(call: &Call<'_>, result: &Result<T, AppError>) {
    if result.is_ok() || matches!(result, Err(AppError::Readiness { .. })) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the work dir only tells the viewer where the session works; losing it must not fail the command"
        )]
        let _ = record_work_dir(call.deps, call.hint, call.cwd);
    }
}

/// What an `up` asks for besides its services.
pub(crate) struct UpOptions {
    pub mode: Mode,
    pub shared_deps: bool,
    pub take: Take,
    pub note: Option<String>,
    pub variant: Option<VariantName>,
    pub env: BTreeMap<String, String>,
}

/// The `up` request of `call` for `services` (every enabled service when empty).
pub(crate) fn request(call: &Call<'_>, services: &[String], options: UpOptions) -> UpRequest {
    UpRequest {
        cwd: call.cwd.to_path_buf(),
        services: names(services),
        mode: options.mode,
        shared_deps: options.shared_deps,
        take: options.take,
        note: options.note,
        variant: options.variant,
        env: options.env,
        start_order: BTreeMap::new(),
        no_deps: false,
        hint: call.hint.clone(),
    }
}

/// Runs `up` and returns its JSON view.
pub(crate) fn view(deps: &Deps, req: &UpRequest) -> Result<UpView, AppError> {
    up(deps, req).map(|r: UpReport| UpView {
        services: r.services.iter().map(ServiceView::from).collect(),
    })
}

fn human(v: &UpView) -> String {
    let lines: Vec<String> = v.services.iter().map(service_text).collect();
    lines.join("\n")
}

/// `api  https://localhost:7078  ready  joined · holders: you · pay: on`, then one
/// `  warning: …` line per warning.
pub(crate) fn service_text(s: &ServiceView) -> String {
    let action = match &s.mismatch {
        Some(groups) => format!("joined despite mismatch ({})", groups.join(", ")),
        None => s.action.to_owned(),
    };
    let readiness = s.readiness.unwrap_or("starting");
    let mut parts = vec![format!("{}  {}  {readiness}  {action}", s.service, s.url)];
    if let Some(variant) = &s.variant {
        parts.push(format!("variant {variant}"));
    }
    if !s.holders.is_empty() {
        parts.push(format!("holders: {}", holders_text(&s.holders)));
    }
    if !s.capabilities.is_empty() {
        let caps: Vec<String> = s
            .capabilities
            .iter()
            .map(|(cap, on)| format!("{cap}: {}", if *on { "on" } else { "off" }))
            .collect();
        parts.push(caps.join(", "));
    }
    let mut lines = vec![parts.join(" · ")];
    if let Some(groups) = &s.stale {
        lines.push(format!("  warning: stale: {}", groups.join(", ")));
    }
    lines.extend(s.warnings.iter().map(|w| format!("  warning: {w}")));
    lines.join("\n")
}

/// `output::error_text`, plus the candidates of a mismatch and the log tail of a failed
/// readiness. The hint commands come last.
pub(crate) fn up_error_text(e: &AppError) -> String {
    let mut lines = vec![format!("timeshare: {e}")];
    lines.extend(detail_lines(e));
    lines.extend(hint_lines(e));
    lines_text(&lines)
}

/// The lines of `up_error_text` between the message and the hints.
pub(crate) fn detail_lines(e: &AppError) -> Vec<String> {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "only two `AppError` variants carry extra lines; every other one, also a new one, has the common text"
    )]
    match e {
        AppError::Unresolved { reports, .. } => candidate_lines(reports),
        AppError::Readiness {
            outcome, log_tail, ..
        } => readiness_lines(*outcome, log_tail),
        _ => Vec::new(),
    }
}

/// One line per instance that differs, then the notes of its holders.
fn candidate_lines(reports: &[MismatchReport]) -> Vec<String> {
    let mut lines = Vec::new();
    for r in reports {
        for c in &r.candidates {
            lines.push(format!(
                "  {}: {} differs in {}",
                r.service.0,
                c.instance.0,
                c.groups.join(", ")
            ));
            let notes = c.notes.iter();
            lines.extend(notes.map(|(label, note)| format!("    {label}: \"{note}\"")));
        }
    }
    lines
}

fn readiness_lines(outcome: ReadinessOutcome, log_tail: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if outcome == ReadinessOutcome::TimedOut {
        lines.push("  a retry on another port may be running; check timeshare ls".to_owned());
    }
    if !log_tail.is_empty() {
        lines.push("  log:".to_owned());
    }
    let plain = log_tail.iter().map(strip_ansi_escapes::strip_str);
    lines.extend(plain.map(|line| format!("    {line}")));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;
    use timeshare_app::usecases::claims_view::HolderLine;
    use timeshare_domain::ids::{CapabilityName, InstanceId, ServiceName, VariantName};
    use timeshare_domain::resolution::MismatchEntry;
    use timeshare_domain::session::{HolderKind, Liveness};

    fn holder(label: &str, note: Option<&str>, is_caller: bool) -> HolderLine {
        HolderLine {
            label: label.into(),
            session_id: label.into(),
            kind: HolderKind::Agent,
            liveness: Liveness::Live,
            note: note.map(str::to_owned),
            mismatch: None,
            is_caller,
        }
    }

    fn report(action: UpAction) -> ServiceReport {
        ServiceReport {
            service: ServiceName("api".into()),
            instance: InstanceId("demo.api.1.0".into()),
            url: "https://localhost:7078".into(),
            port: 7078,
            action,
            variant: None,
            readiness: Some(ReadinessOutcome::Answered),
            holders: vec![
                holder("me", None, true),
                holder("s-ab12", Some("editing map SSE"), false),
            ],
            capabilities: BTreeMap::from([(CapabilityName("upstream".into()), true)]),
            stale: None,
            warnings: Vec::new(),
            waited_for: Vec::new(),
            without: Vec::new(),
        }
    }

    #[test]
    fn service_line_is_pinned() {
        let line = service_text(&ServiceView::from(&report(UpAction::Joined)));
        assert_eq!(
            line,
            "api  https://localhost:7078  ready  joined · holders: you, s-ab12 \"editing map SSE\" · upstream: on"
        );
    }

    #[test]
    fn a_variant_instance_says_its_variant_after_the_action() -> TestResult {
        let mut r = report(UpAction::Started);
        r.variant = Some(VariantName("testdb".into()));
        r.holders.truncate(1);
        r.capabilities.clear();
        let view = ServiceView::from(&r);
        assert_eq!(
            service_text(&view),
            "api  https://localhost:7078  ready  started · variant testdb · holders: you"
        );
        let json = serde_json::to_value(&view)?;
        assert_eq!(json["variant"], "testdb");
        let plain = serde_json::to_value(ServiceView::from(&report(UpAction::Started)))?;
        assert!(plain["variant"].is_null(), "{plain}");
        Ok(())
    }

    #[test]
    fn mismatch_join_listening_no_caps_and_warnings() {
        let mut r = report(UpAction::JoinedDespiteMismatch {
            groups: vec!["deps".into(), "other".into()],
        });
        r.readiness = Some(ReadinessOutcome::Listening);
        r.capabilities.clear();
        r.holders.truncate(1);
        r.warnings = vec!["listening but not answering yet".into()];
        assert_eq!(
            service_text(&ServiceView::from(&r)),
            "api  https://localhost:7078  listening  joined despite mismatch (deps, other) \
             · holders: you\n  warning: listening but not answering yet"
        );
    }

    #[test]
    fn mismatch_error_lists_candidates_notes_then_hints() {
        let e = AppError::Unresolved {
            reports: vec![MismatchReport {
                service: ServiceName("api".into()),
                candidates: vec![MismatchEntry {
                    instance: InstanceId("demo.api.2.0".into()),
                    groups: vec!["deps".into()],
                    notes: vec![("s-ab12".into(), "editing map SSE".into())],
                }],
            }],
            requested: vec![ServiceName("api".into())],
            variant: None,
            with_env: false,
        };
        assert_eq!(
            up_error_text(&e),
            "timeshare: running instances differ from this checkout: api\n\
             \x20 api: demo.api.2.0 differs in deps\n\
             \x20   s-ab12: \"editing map SSE\"\n\
             \x20 try: timeshare up api --shared\n\
             \x20 try: timeshare up api --here\n"
        );
        assert_eq!(e.exit_code(), 10);
    }

    #[test]
    fn timed_out_error_mentions_a_possible_retry_and_the_log() {
        let e = AppError::Readiness {
            service: ServiceName("api".into()),
            outcome: ReadinessOutcome::TimedOut,
            log_tail: vec!["\x1b[31mboom\x1b[0m".into()],
            released: Vec::new(),
        };
        assert_eq!(
            up_error_text(&e),
            "timeshare: api did not become ready: timed out\n\
             \x20 a retry on another port may be running; check timeshare ls\n\
             \x20 log:\n\
             \x20   boom\n"
        );
        let exited = AppError::Readiness {
            service: ServiceName("api".into()),
            outcome: ReadinessOutcome::Exited { code: Some(1) },
            log_tail: Vec::new(),
            released: Vec::new(),
        };
        assert_eq!(
            up_error_text(&exited),
            "timeshare: api did not become ready: exited with code 1\n"
        );
    }
}
