//! `timeshare stop <service> [--force]`.

use super::{Ctx, HolderView, holders_text, id_strings, warning_lines};
use crate::output::Done;
use serde::Serialize;
use timeshare_app::usecases::stop::{StopReport, stop};
use timeshare_domain::ids::ServiceName;

#[derive(Serialize)]
struct StopView {
    stopped: Vec<String>,
    kept: Vec<KeptView>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct KeptView {
    instance: String,
    holders: Vec<HolderView>,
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

pub(super) fn run(ctx: &Ctx, service: &str, force: bool) -> Done {
    let service = ServiceName(service.to_owned());
    let result = stop(&ctx.deps, &ctx.cwd, &ctx.hint, &service, force).map(StopView::from);
    ctx.emit(&result, human)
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
