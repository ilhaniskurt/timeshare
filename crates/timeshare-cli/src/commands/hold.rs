//! `timeshare hold --for <duration>`.

use super::{Call, Ctx, rich};
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use std::time::{Duration, UNIX_EPOCH};
use timeshare_app::error::AppError;
use timeshare_app::usecases::hold::hold;

/// `hold` as JSON.
#[derive(Serialize)]
pub(crate) struct HoldView {
    /// Milliseconds since the epoch.
    pub(super) until: u64,
}

pub(crate) fn run(ctx: &Ctx, d: Duration) -> Done {
    let now = ctx.deps.clock.now();
    ctx.emit_rich(
        &wait(&ctx.screen.err, "Saving", || view(&ctx.call(), d)),
        |v| {
            let at = UNIX_EPOCH + Duration::from_millis(v.until);
            format!(
                "this session counts as live until {} (UTC)",
                humantime::format_rfc3339_seconds(at)
            )
        },
        |v, look| rich::simple::hold(v.until, now).render(look),
    )
}

/// Runs `hold` and returns its JSON view.
pub(crate) fn view(call: &Call<'_>, d: Duration) -> Result<HoldView, AppError> {
    hold(call.deps, call.hint, d).map(|until| HoldView { until: until.0 })
}
