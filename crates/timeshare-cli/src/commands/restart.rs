//! `timeshare restart <service> [--take <cap>]… [--from <instance>] [--force]`.

use super::up::{ServiceView, note_work_dir, service_text, up_error_text};
use super::{Ctx, rich};
use crate::args::TakeArgs;
use crate::output::Done;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::usecases::restart::{RestartRequest, restart};
use timeshare_domain::ids::ServiceName;

pub(crate) fn run(ctx: &Ctx, service: &str, take: &TakeArgs) -> Done {
    let result = take.take().and_then(|take| {
        let req = RestartRequest {
            cwd: ctx.cwd.clone(),
            hint: ctx.hint.clone(),
            service: ServiceName(service.to_owned()),
            take,
            instance: None,
        };
        let result = view(&ctx.deps, &req);
        note_work_dir(&ctx.call(), &result);
        result
    });
    ctx.emit_all(
        &result,
        service_text,
        |s, look| rich::up::block(std::slice::from_ref(s), look).render(look),
        up_error_text,
    )
}

/// Runs `restart` and returns its JSON view.
pub(crate) fn view(deps: &Deps, req: &RestartRequest) -> Result<ServiceView, AppError> {
    restart(deps, req).map(|r| ServiceView::from(&r))
}
