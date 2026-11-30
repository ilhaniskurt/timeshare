//! `timeshare dev up [profile]` and `timeshare dev down [profile | --all]`. CLI only: the
//! MCP server never offers `dev`.

use super::Ctx;
use super::dev_text::{UpLines, down_text, down_view, run_view};
use super::up::up_error_text;
use crate::args::{DevAction, DevArgs};
use crate::output::{Done, emit_recorded_failure, error_text, print_line};
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev::dev_down;
use timeshare_app::usecases::dev_run::{begin_dev_run, follow_dev_run};
use timeshare_domain::dev_run::DevRunEnd;

const UP_REFUSAL: &str =
    "timeshare dev up is for the developer's terminal; agents use timeshare up\n";
const DOWN_REFUSAL: &str =
    "timeshare dev down is for the developer's terminal; agents use timeshare leave\n";

pub(super) fn run(ctx: &Ctx, args: DevArgs) -> Done {
    match args.action {
        DevAction::Up { profile } => up(ctx, profile.as_deref()),
        DevAction::Down { profile, all } => down(ctx, profile.as_deref(), all),
    }
}

/// Starts the starter of a dev run and follows its record: each line prints when it is
/// written. Ctrl+C ends only this wait, because the starter has a session of its own.
fn up(ctx: &Ctx, profile: Option<&str>) -> Done {
    let run = match begin_dev_run(&ctx.deps, &ctx.cwd, profile) {
        Ok(run) => run,
        Err(e) => return fail(ctx, &e, |e| refusal_or(e, UP_REFUSAL, up_error_text)),
    };
    let mut lines = UpLines::new();
    let followed = follow_dev_run(&ctx.deps, &run, &mut |line| {
        if !ctx.json {
            lines.push(line).iter().for_each(|text| print_line(text));
        }
    });
    if !ctx.json {
        lines.finish().iter().for_each(|text| print_line(text));
    }
    let record = match followed {
        Ok(record) => record,
        Err(e) => return fail(ctx, &e, error_text),
    };
    match &record.end {
        Some((_, DevRunEnd::Failed(failure))) => {
            emit_recorded_failure(ctx.json, &run_view(&record), failure)
        }
        Some((_, DevRunEnd::Cancelled)) => fail(ctx, &AppError::Cancelled, error_text),
        Some((_, DevRunEnd::Succeeded)) | None => {
            ctx.emit(&Ok(run_view(&record)), |_| String::new())
        }
    }
}

fn fail(ctx: &Ctx, e: &AppError, human: fn(&AppError) -> String) -> Done {
    ctx.emit_with::<()>(&Err(e.clone()), |()| String::new(), human)
}

fn down(ctx: &Ctx, profile: Option<&str>, all: bool) -> Done {
    let result = dev_down(&ctx.deps, &ctx.cwd, profile, all).map(|r| down_view(&r));
    ctx.emit_with(&result, down_text, |e| {
        refusal_or(e, DOWN_REFUSAL, error_text)
    })
}

/// The agent refusal as `refusal`; any other error as `other` renders it.
fn refusal_or(e: &AppError, refusal: &str, other: fn(&AppError) -> String) -> String {
    if matches!(e, AppError::AgentSession) {
        refusal.to_owned()
    } else {
        other(e)
    }
}
