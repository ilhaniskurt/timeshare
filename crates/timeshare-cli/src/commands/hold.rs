//! `timeshare hold --for <duration>`.

use super::{Call, Ctx};
use crate::output::Done;
use serde::Serialize;
use std::time::{Duration, UNIX_EPOCH};
use timeshare_app::error::AppError;
use timeshare_app::usecases::hold::hold;

/// `hold` as JSON.
#[derive(Serialize)]
pub(crate) struct HoldView {
    /// Milliseconds since the epoch.
    until: u64,
}

pub(crate) fn run(ctx: &Ctx, d: Duration) -> Done {
    ctx.emit(&view(&ctx.call(), d), |v| {
        let at = UNIX_EPOCH + Duration::from_millis(v.until);
        format!(
            "this session counts as live until {} (UTC)",
            humantime::format_rfc3339_seconds(at)
        )
    })
}

/// Runs `hold` and returns its JSON view.
pub(crate) fn view(call: &Call<'_>, d: Duration) -> Result<HoldView, AppError> {
    hold(call.deps, call.hint, d).map(|until| HoldView { until: until.0 })
}
