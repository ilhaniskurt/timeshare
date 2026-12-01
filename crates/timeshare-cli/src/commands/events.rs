//! `timeshare events [--unseen] [--context]`.

use super::{Call, ContextView, Ctx, rich};
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use std::collections::BTreeMap;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::usecases::events::{events, events_text};
use timeshare_domain::event::Event;
use timeshare_domain::ids::InstanceId;

/// `events` as JSON.
#[derive(Serialize)]
pub(crate) struct EventsView {
    pub(super) events: Vec<Event>,
}

pub(crate) fn run(ctx: &Ctx, unseen: bool, context: bool) -> Done {
    let result = wait(&ctx.screen.err, "Reading", || {
        events(&ctx.deps, &ctx.hint, unseen)
    });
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
        |v, look| {
            let urls = instance_urls(&ctx.deps);
            rich::events::block(&v.events, now, &urls, look).render(look)
        },
    )
}

/// Runs `events` without `--context` and returns its JSON view.
pub(crate) fn view(call: &Call<'_>, unseen: bool) -> Result<EventsView, AppError> {
    events(call.deps, call.hint, unseen).map(|events| EventsView { events })
}

/// The URL of each instance in the store; an unreadable store has none.
fn instance_urls(deps: &Deps) -> BTreeMap<InstanceId, String> {
    let all = deps.store.instances().unwrap_or_default();
    all.into_iter().map(|i| (i.id, i.url)).collect()
}
