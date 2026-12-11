//! `timeshare stop <service> [--force]` and `timeshare stop --linger | --every [--owned] [-y]`.

use super::confirm::confirm;
use super::dev_text::{down_text, down_view};
use super::{Ctx, HolderView, holders_text, id_strings, rich, warning_lines};
use crate::args::VariantArg;
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev::DownReport;
use timeshare_app::usecases::stop::{StopReport, StopRequest, stop};
use timeshare_app::usecases::stop_many::{Pick, Preview, StopMany, stop_many, stop_many_preview};
use timeshare_domain::ids::{ServiceName, VariantName};

#[derive(Serialize)]
pub(super) struct StopView {
    pub(super) stopped: Vec<String>,
    pub(super) kept: Vec<KeptView>,
    pub(super) warnings: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct KeptView {
    pub(super) instance: String,
    pub(super) holders: Vec<HolderView>,
}

impl From<StopReport> for StopView {
    fn from(r: StopReport) -> Self {
        Self {
            stopped: id_strings(&r.stopped),
            kept: r
                .kept
                .iter()
                .map(|(id, holders)| KeptView {
                    instance: id.0.clone(),
                    holders: holders.iter().map(HolderView::from).collect(),
                })
                .collect(),
            warnings: r.warnings,
        }
    }
}

/// A `stop --linger` or `stop --every`.
pub(super) struct Bulk {
    pub pick: Pick,
    pub owned: bool,
    /// Do not ask.
    pub yes: bool,
}

/// Stops `service`, or the instances that `bulk` selects. Clap gives one of them.
pub(super) fn run(
    ctx: &Ctx,
    service: Option<&str>,
    force: bool,
    bulk: Option<&Bulk>,
    variant: &VariantArg,
) -> Done {
    match (bulk, service) {
        (Some(b), _) => many(ctx, b),
        (None, Some(service)) => match variant.name() {
            Ok(variant) => one(ctx, service, variant, force),
            Err(e) => ctx.emit_error(e),
        },
        (None, None) => ctx.emit_error(AppError::Usage(
            "name a service, or pass --linger or --every".into(),
        )),
    }
}

/// The selection of `--linger` or `--every`; clap lets only one of them through.
pub(super) const fn pick(linger: bool, every: bool) -> Option<Pick> {
    if every {
        Some(Pick::Every)
    } else if linger {
        Some(Pick::Lingering)
    } else {
        None
    }
}

fn one(ctx: &Ctx, service: &str, variant: Option<VariantName>, force: bool) -> Done {
    let req = StopRequest {
        cwd: ctx.cwd.clone(),
        hint: ctx.hint.clone(),
        service: ServiceName(service.to_owned()),
        variant,
        force,
    };
    let result = wait(&ctx.screen.err, "Stopping", || stop(&ctx.deps, &req)).map(StopView::from);
    ctx.emit_rich(&result, human, |v, look| rich::stop::one(v).render(look))
}

fn many(ctx: &Ctx, b: &Bulk) -> Done {
    match bulk(ctx, b) {
        Ok(Some(report)) => ctx.emit_rich(&Ok(down_view(&report)), down_text, |v, look| {
            rich::stop::down(v).render(look)
        }),
        Ok(None) => ctx.emit_rich(
            &Ok(down_view(&DownReport::default())),
            |_| "nothing stopped".to_owned(),
            |_, look| rich::stop::nothing().render(look),
        ),
        Err(e) => ctx.emit_error(e),
    }
}

/// What the bulk stop did; `None` when the user answered No. `--every` asks first and
/// then stops only the runs it showed, so one that appears later is not touched, even in
/// the same slot.
fn bulk(ctx: &Ctx, b: &Bulk) -> Result<Option<DownReport>, AppError> {
    let mut req = StopMany {
        pick: b.pick,
        owned: b.owned,
        only: None,
    };
    if b.pick == Pick::Every {
        let preview = wait(&ctx.screen.err, "Checking", || {
            stop_many_preview(&ctx.deps, &ctx.cwd, &req)
        })?;
        if !preview.is_empty() && !confirm(&question(&preview), b.yes, &ctx.screen.err)? {
            return Ok(None);
        }
        req.only = Some(preview.iter().map(Preview::run).collect());
    }
    wait(&ctx.screen.err, "Stopping", || {
        stop_many(&ctx.deps, &ctx.cwd, None, &req)
    })
    .map(Some)
}

/// The lines of the prompt: `stop <service> (<instance>)`, then `  held by <holders>`
/// when the instance has holders.
fn question(preview: &[Preview]) -> Vec<String> {
    let mut lines = Vec::new();
    for p in preview {
        lines.push(format!(
            "stop {} ({})",
            p.target.service.0, p.target.instance.0
        ));
        if !p.holders.is_empty() {
            let views: Vec<HolderView> = p.holders.iter().map(HolderView::from).collect();
            lines.push(format!("  held by {}", holders_text(&views)));
        }
    }
    lines
}

fn human(v: &StopView) -> String {
    let mut out: Vec<String> = v
        .stopped
        .iter()
        .map(|id| format!("stopping {id}"))
        .collect();
    out.extend(v.kept.iter().map(|k| {
        format!(
            "left {}; it keeps running for {}",
            k.instance,
            holders_text(&k.holders)
        )
    }));
    warning_lines(&mut out, &v.warnings);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::usecases::claims_view::HolderLine;
    use timeshare_app::usecases::dev::DownTarget;
    use timeshare_domain::ids::{Generation, InstanceId};
    use timeshare_domain::session::{HolderKind, Liveness};

    fn preview(service: &str, holders: Vec<HolderLine>) -> Preview {
        Preview {
            target: DownTarget {
                service: ServiceName(service.into()),
                instance: InstanceId(format!("demo.{service}.1.0")),
            },
            generation: Generation("gen-0".into()),
            holders,
        }
    }

    fn holder(label: &str, kind: HolderKind) -> HolderLine {
        HolderLine {
            label: label.into(),
            session_id: label.into(),
            kind,
            liveness: Liveness::Live,
            note: None,
            mismatch: None,
            is_caller: false,
        }
    }

    #[test]
    fn the_question_names_each_instance_and_its_holders() {
        let shown = [
            preview(
                "api",
                vec![
                    holder("s-ab12", HolderKind::Agent),
                    holder("alice", HolderKind::Human),
                ],
            ),
            preview("web", Vec::new()),
        ];
        assert_eq!(
            question(&shown),
            [
                "stop api (demo.api.1.0)",
                "  held by s-ab12, alice (human)",
                "stop web (demo.web.1.0)",
            ]
        );
    }

    #[test]
    fn linger_or_every_picks_the_selection() {
        assert_eq!(pick(true, false), Some(Pick::Lingering));
        assert_eq!(pick(false, true), Some(Pick::Every));
        assert_eq!(pick(false, false), None);
    }
}
