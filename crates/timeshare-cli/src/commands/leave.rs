//! `timeshare leave`.

use super::{Call, Ctx, id_strings, names};
use crate::output::Done;
use serde::Serialize;
use timeshare_app::error::AppError;
use timeshare_app::usecases::leave::{Target, leave};

/// `leave` as JSON.
#[derive(Serialize)]
pub(crate) struct LeaveView {
    left: Vec<String>,
}

pub(crate) fn run(ctx: &Ctx, services: &[String], all: bool) -> Done {
    let result = view(&ctx.call(), services, all);
    ctx.emit(&result, |v| {
        if v.left.is_empty() {
            "nothing to leave".into()
        } else {
            format!("left {}", v.left.join(", "))
        }
    })
}

/// Runs `leave` (every claim with `all`) and returns its JSON view.
pub(crate) fn view(call: &Call<'_>, services: &[String], all: bool) -> Result<LeaveView, AppError> {
    let target = if all {
        Target::All
    } else {
        Target::Services(names(services))
    };
    leave(call.deps, call.cwd, call.hint, target).map(|ids| LeaveView {
        left: id_strings(&ids),
    })
}
