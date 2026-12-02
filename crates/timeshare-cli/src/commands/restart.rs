//! `timeshare restart <service> [--take <cap>]… [--from <instance>] [--force]`.

use super::rich::up::Took;
use super::up::{ServiceView, note_work_dir, service_text, up_error_text};
use super::{Ctx, rich};
use crate::args::{TakeArgs, VariantArg};
use crate::output::Done;
use crate::term::up_live::{Area, Board, took_of};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::usecases::restart::{RestartRequest, restart, restart_with};
use timeshare_domain::ids::ServiceName;

pub(crate) fn run(ctx: &Ctx, service: &str, take: &TakeArgs, variant: &VariantArg) -> Done {
    let mut took = Took::new();
    let asked = take.take().and_then(|take| Ok((take, variant.name()?)));
    let result = asked.and_then(|(take, variant)| {
        let req = RestartRequest {
            cwd: ctx.cwd.clone(),
            hint: ctx.hint.clone(),
            service: ServiceName(service.to_owned()),
            variant,
            take,
            instance: None,
        };
        let (result, waited) = view_live(ctx, &req);
        took = waited;
        note_work_dir(&ctx.call(), &result);
        result
    });
    ctx.emit_all(
        &result,
        service_text,
        |s, look| rich::up::block_with(std::slice::from_ref(s), look, &took).render(look),
        up_error_text,
    )
}

/// [`view`], and on a rich stderr with the row of the service drawn while it waits. The row
/// is gone when this returns. With it, how long the service took.
fn view_live(ctx: &Ctx, req: &RestartRequest) -> (Result<ServiceView, AppError>, Took) {
    let look = ctx.screen.err;
    if !look.rich {
        return (view(&ctx.deps, req), Took::new());
    }
    let label = format!("Restarting {}", req.service.0);
    let area = Area::start(look, &ctx.deps, Board::new(), &label);
    let result = restart_with(&ctx.deps, req, area.board()).map(|r| ServiceView::from(&r));
    (result, took_of(&area.finish()))
}

/// Runs `restart` and returns its JSON view.
pub(crate) fn view(deps: &Deps, req: &RestartRequest) -> Result<ServiceView, AppError> {
    restart(deps, req).map(|r| ServiceView::from(&r))
}
