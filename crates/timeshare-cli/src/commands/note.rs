//! `timeshare note [service…] "<text>"` and `timeshare note [service…] --clear`.

use super::{Ctx, names, rich};
use crate::args::VariantArg;
use crate::output::Done;
use crate::term::live::wait;
use timeshare_app::usecases::note::{NoteRequest, note};

pub(crate) fn run(ctx: &Ctx, mut words: Vec<String>, clear: bool, variant: &VariantArg) -> Done {
    // clap requires at least one word without `--clear`.
    let text = if clear { None } else { words.pop() };
    let set = text.is_some();
    let result = variant.name().and_then(|variant| {
        let req = NoteRequest {
            cwd: ctx.cwd.clone(),
            hint: ctx.hint.clone(),
            services: names(&words),
            variant,
            text,
        };
        wait(&ctx.screen.err, "Saving", || note(&ctx.deps, &req))
    });
    ctx.emit_rich(
        &result,
        |()| if set { "note set" } else { "note cleared" }.into(),
        |(), look| rich::simple::note(set).render(look),
    )
}
