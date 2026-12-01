//! `timeshare events [--unseen] [--context]`.

use super::{Call, ContextView, Ctx, rich};
use crate::output::Done;
use serde::Serialize;
use timeshare_app::error::AppError;
use timeshare_app::usecases::events::{events, events_text};
use timeshare_domain::event::Event;

/// `events` as JSON.
#[derive(Serialize)]
pub(crate) struct EventsView {
    pub(super) events: Vec<Event>,
}

pub(crate) fn run(ctx: &Ctx, unseen: bool, context: bool) -> Done {
    let result = events(&ctx.deps, &ctx.hint, unseen);
    if context {
        let view = result.map(|evs| ContextView {
            context: events_text(&ctx.deps, &evs),
        });
        return ctx.emit(&view, |v| v.context.clone().unwrap_or_default());
    }
    let now = ctx.deps.clock.now();
    ctx.emit_rich(
        &result.map(|events| EventsView { events }),
        |v| events_text(&ctx.deps, &v.events).unwrap_or_else(|| "no events".into()),
        |v, look| rich::events::block(&v.events, now).render(look),
    )
}

/// Runs `events` without `--context` and returns its JSON view.
pub(crate) fn view(call: &Call<'_>, unseen: bool) -> Result<EventsView, AppError> {
    events(call.deps, call.hint, unseen).map(|events| EventsView { events })
}
