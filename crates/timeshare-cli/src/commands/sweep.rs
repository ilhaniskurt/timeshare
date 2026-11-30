//! `timeshare sweep [--quiet]`.

use super::{Ctx, id_strings, warning_lines};
use crate::output::Done;
use serde::Serialize;
use timeshare_app::usecases::sweep::{SweepReport, sweep};

#[derive(Serialize)]
struct SweepView {
    released_sessions: usize,
    reaped: Vec<String>,
    killed_orphans: Vec<String>,
    deleted_files: usize,
    warnings: Vec<String>,
}

impl From<SweepReport> for SweepView {
    fn from(r: SweepReport) -> Self {
        Self {
            released_sessions: r.released_sessions,
            reaped: id_strings(&r.reaped),
            killed_orphans: id_strings(&r.killed_orphans),
            deleted_files: r.deleted_files,
            warnings: r.warnings,
        }
    }
}

/// `quiet` drops the text of a successful sweep; errors still go to stderr.
pub(super) fn run(ctx: &Ctx, quiet: bool) -> Done {
    let result = sweep(&ctx.deps).map(SweepView::from);
    ctx.emit(&result, |v| if quiet { String::new() } else { human(v) })
}

fn human(v: &SweepView) -> String {
    let mut out = vec![format!(
        "released {} sessions, reaped {} instances, killed {} orphans, deleted {} files",
        v.released_sessions,
        v.reaped.len(),
        v.killed_orphans.len(),
        v.deleted_files
    )];
    warning_lines(&mut out, &v.warnings);
    out.join("\n")
}
