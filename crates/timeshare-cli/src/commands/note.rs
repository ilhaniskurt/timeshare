//! `timeshare note [service…] "<text>"` and `timeshare note [service…] --clear`.

use super::{Ctx, names, rich};
use crate::output::Done;
use crate::term::live::wait;
use timeshare_app::usecases::note::note;

pub(crate) fn run(ctx: &Ctx, mut words: Vec<String>, clear: bool) -> Done {
    // clap requires at least one word without `--clear`.
    let text = if clear { None } else { words.pop() };
    let set = text.is_some();
    let result = wait(&ctx.screen.err, "Saving", || {
        note(
            &ctx.deps,
            &ctx.cwd,
            &ctx.hint,
            &names(&words),
            text.as_deref(),
        )
    });
    ctx.emit_rich(
        &result,
        |()| if set { "note set" } else { "note cleared" }.into(),
        |(), look| rich::simple::note(set).render(look),
    )
}
