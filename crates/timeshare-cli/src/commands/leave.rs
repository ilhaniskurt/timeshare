//! `timeshare leave`.

use super::{Call, Ctx, id_strings, names, rich, warning_lines};
use crate::args::VariantArg;
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use timeshare_app::error::AppError;
use timeshare_app::usecases::leave::{LeaveReport, Target, leave_report};
use timeshare_domain::ids::VariantName;

/// `leave` as JSON.
#[derive(Serialize)]
pub(crate) struct LeaveView {
    pub(super) left: Vec<String>,
    /// With `now`: the instances that stop.
    pub(super) stopped: Vec<String>,
    /// With `now`: the instances that stay up, with the labels of the live holders or the
    /// reason that an instance did not stop.
    pub(super) kept: Vec<KeptView>,
    /// Without `now`: the instances that wait out their linger.
    pub(super) lingering: Vec<LingeringView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) warnings: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct KeptView {
    pub(super) instance: String,
    /// The labels of the live holders that keep it up.
    pub(super) holders: Vec<String>,
    /// Why it did not stop, when no live holder is the reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct LingeringView {
    pub(super) instance: String,
    pub(super) port: u16,
    /// Milliseconds since the epoch, as `hold` gives it.
    pub(super) until: u64,
}

impl From<LeaveReport> for LeaveView {
    fn from(r: LeaveReport) -> Self {
        Self {
            left: id_strings(&r.left),
            stopped: id_strings(&r.stopped),
            kept: r
                .kept
                .into_iter()
                .map(|k| KeptView {
                    instance: k.id.0,
                    holders: k.holders,
                    reason: k.reason,
                })
                .collect(),
            lingering: r
                .lingering
                .into_iter()
                .map(|l| LingeringView {
                    instance: l.id.0,
                    port: l.port,
                    until: l.until.0,
                })
                .collect(),
            warnings: r.warnings,
        }
    }
}

pub(crate) fn run(
    ctx: &Ctx,
    services: &[String],
    all: bool,
    now: bool,
    variant: &VariantArg,
) -> Done {
    let result = variant.name().and_then(|variant| {
        wait(&ctx.screen.err, "Leaving", || {
            view(&ctx.call(), services, all, now, variant)
        })
    });
    let at = ctx.deps.clock.now();
    ctx.emit_rich(&result, human, |v, look| {
        rich::simple::leave(v, at).render(look)
    })
}

/// The plain text: the line of what was left, then one line of what stops, then warnings.
fn human(v: &LeaveView) -> String {
    let mut out = vec![if v.left.is_empty() {
        "nothing to leave".to_owned()
    } else {
        format!("left {}", v.left.join(", "))
    }];
    if !v.stopped.is_empty() {
        out.push(format!("stopping {}", v.stopped.join(", ")));
    }
    warning_lines(&mut out, &v.warnings);
    out.join("\n")
}

/// Runs `leave` (every claim with `all`; only the claims on instances in `variant` when it
/// is given; with `now`, it stops what nobody else holds) and returns its JSON view.
pub(crate) fn view(
    call: &Call<'_>,
    services: &[String],
    all: bool,
    now: bool,
    variant: Option<VariantName>,
) -> Result<LeaveView, AppError> {
    let target = if all {
        Target::All
    } else {
        Target::Services {
            names: names(services),
            variant,
        }
    };
    leave_report(call.deps, call.cwd, call.hint, target, now).map(LeaveView::from)
}
