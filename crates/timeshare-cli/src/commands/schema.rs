//! `timeshare schema`: the JSON schema of `timeshare.toml`.

use super::Ctx;
use crate::output::Done;
use timeshare_app::error::AppError;
use timeshare_infra::json_schema;

pub(super) fn run(ctx: &Ctx) -> Done {
    let schema = json_schema(&ctx.deps.runtimes);
    ctx.emit(&Ok::<_, AppError>(schema), |s| {
        serde_json::to_string_pretty(s).unwrap_or_default()
    })
}
