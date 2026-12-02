//! `timeshare leave`.

use super::{Call, Ctx, id_strings, names, rich};
use crate::args::VariantArg;
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use timeshare_app::error::AppError;
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_domain::ids::VariantName;

/// `leave` as JSON.
#[derive(Serialize)]
pub(crate) struct LeaveView {
    pub(super) left: Vec<String>,
}

pub(crate) fn run(ctx: &Ctx, services: &[String], all: bool, variant: &VariantArg) -> Done {
    let result = variant.name().and_then(|variant| {
        wait(&ctx.screen.err, "Leaving", || {
            view(&ctx.call(), services, all, variant)
        })
    });
    ctx.emit_rich(
        &result,
        |v| {
            if v.left.is_empty() {
                "nothing to leave".into()
            } else {
                format!("left {}", v.left.join(", "))
            }
        },
        |v, look| rich::simple::leave(&v.left).render(look),
    )
}

/// Runs `leave` (every claim with `all`; only the claims on instances in `variant` when it
/// is given) and returns its JSON view.
pub(crate) fn view(
    call: &Call<'_>,
    services: &[String],
    all: bool,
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
    leave(call.deps, call.cwd, call.hint, target).map(|ids| LeaveView {
        left: id_strings(&ids),
    })
}
