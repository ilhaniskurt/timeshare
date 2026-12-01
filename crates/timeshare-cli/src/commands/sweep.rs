//! `timeshare sweep [--quiet]`.

use super::{Ctx, id_strings, rich, warning_lines};
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use timeshare_app::usecases::sweep::{SweepReport, sweep};

#[derive(Serialize)]
pub(super) struct SweepView {
    pub(super) released_sessions: usize,
    pub(super) reaped: Vec<String>,
    pub(super) killed_orphans: Vec<String>,
    pub(super) deleted_files: usize,
    pub(super) warnings: Vec<String>,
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
    let run = || sweep(&ctx.deps);
    let swept = if quiet {
        run()
    } else {
        wait(&ctx.screen.err, "Sweeping", run)
    };
    let result = swept.map(SweepView::from);
    ctx.emit_rich(
        &result,
        |v| if quiet { String::new() } else { human(v) },
        |v, look| {
            if quiet {
                String::new()
            } else {
                rich::simple::sweep(v).render(look)
            }
        },
    )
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
