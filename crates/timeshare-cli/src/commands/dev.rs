//! `timeshare dev up [profile]` and `timeshare dev down [profile | --all]`. CLI only: the
//! MCP server never offers `dev`.

use super::dev_text::{UpLines, down_text, down_view, run_view};
use super::rich::error::rich_recorded;
use super::rich::up::Took;
use super::up::{ServiceView, up_error_text};
use super::{Ctx, rich};
use crate::args::{DevAction, DevArgs};
use crate::output::{Done, emit_recorded_failure, error_text, finish, print_line};
use crate::term::live::wait;
use crate::term::look::Look;
use crate::term::up_live::{Area, Board, Row, Stage, took_of};
use std::time::Instant;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev::dev_down;
use timeshare_app::usecases::dev_run::{DevRun, begin_dev_run, follow_dev_run};
use timeshare_domain::dev_run::{DevRunEnd, DevRunRecord};

pub(super) fn run(ctx: &Ctx, args: DevArgs) -> Done {
    match args.action {
        DevAction::Up { profile } => up(ctx, profile.as_deref()),
        DevAction::Down { profile, all } => down(ctx, profile.as_deref(), all),
    }
}

/// Starts the starter of a dev run and follows its record: each line prints when it is
/// written, or, with a terminal on both stdout and stderr, updates the rows drawn on stderr
/// and the summary prints at the end. Ctrl+C ends only this wait, because the starter has a
/// session of its own.
fn up(ctx: &Ctx, profile: Option<&str>) -> Done {
    let run = match begin_dev_run(&ctx.deps, &ctx.cwd, profile, &ctx.hint) {
        Ok(run) => run,
        Err(e) => return fail(ctx, &e, up_error_text),
    };
    if ctx.screen.err.rich && ctx.screen.out.rich {
        return up_live(ctx, &run);
    }
    let mut lines = UpLines::new();
    let mut written = Ok(());
    let mut print = |texts: Vec<String>| {
        for text in texts {
            if written.is_ok() {
                written = print_line(&text);
            }
        }
    };
    let followed = follow_dev_run(&ctx.deps, &run, &mut |line| {
        if !ctx.json {
            print(lines.push(line));
        }
    });
    if !ctx.json {
        print(lines.finish());
    }
    let done = match followed {
        Ok(record) => ended(ctx, &record),
        Err(e) => fail(ctx, &e, error_text),
    };
    finish(written, done)
}

/// [`up`] with the rows of the services drawn on stderr while the run goes on.
fn up_live(ctx: &Ctx, run: &DevRun) -> Done {
    let area = Area::start(
        ctx.screen.err,
        &ctx.deps,
        Board::new(),
        "Resolving services",
    );
    let board = area.board().clone();
    let followed = follow_dev_run(&ctx.deps, run, &mut |line| {
        board.apply(line, Instant::now());
    });
    let rows = area.finish();
    match followed {
        Ok(record) => match end_of(&record) {
            Ok(DevRunEnd::Succeeded) => {
                let took = took_of(&rows);
                ctx.emit_rich(
                    &Ok(run_view(&record)),
                    |_| String::new(),
                    |_, look| run_summary(&rows, look, &took),
                )
            }
            _ => ended(ctx, &record),
        },
        Err(e) => fail(ctx, &e, error_text),
    }
}

/// The summary of a run that went well, as `up` prints it.
fn run_summary(rows: &[Row], look: &Look, took: &Took) -> String {
    let services: Vec<ServiceView> = rows
        .iter()
        .filter_map(|row| match &row.stage {
            Stage::Done {
                outcome,
                url,
                action,
                ..
            } => Some(ServiceView::of_run(&row.service, url, action, *outcome)),
            Stage::Pending | Stage::Starting { .. } => None,
        })
        .collect();
    rich::up::block_with(&services, look, took).render(look)
}

/// What the finished `record` says: its services, its recorded failure, or a cancel.
fn ended(ctx: &Ctx, record: &DevRunRecord) -> Done {
    match end_of(record) {
        Ok(DevRunEnd::Succeeded) => ctx.emit(&Ok(run_view(record)), |_| String::new()),
        Ok(DevRunEnd::Failed(failure)) => {
            let err = &ctx.screen.err;
            let rich = err.rich.then(|| rich_recorded(failure, err));
            emit_recorded_failure(ctx.json, &run_view(record), failure, rich.as_deref())
        }
        Ok(DevRunEnd::Cancelled) => fail(ctx, &AppError::Cancelled, error_text),
        Err(e) => fail(ctx, &e, error_text),
    }
}

/// How the run ended. A record with no end is an internal error, never a success.
fn end_of(record: &DevRunRecord) -> Result<&DevRunEnd, AppError> {
    record.end.as_ref().map(|(_, end)| end).ok_or_else(|| {
        AppError::Internal(format!("dev run {} ended without a result", record.id.0))
    })
}

fn fail(ctx: &Ctx, e: &AppError, human: fn(&AppError) -> String) -> Done {
    ctx.emit_with::<()>(&Err(e.clone()), |()| String::new(), human)
}

fn down(ctx: &Ctx, profile: Option<&str>, all: bool) -> Done {
    let result = wait(&ctx.screen.err, "Stopping", || {
        dev_down(&ctx.deps, &ctx.cwd, profile, all)
    })
    .map(|r| down_view(&r));
    ctx.emit_rich(&result, down_text, |v, look| {
        rich::stop::down(v).render(look)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::{TestResult, dev_run};
    use timeshare_domain::time::Timestamp;

    #[test]
    fn a_record_without_an_end_is_an_internal_error() -> TestResult {
        let record = dev_run("run-1", "demo-0123abcd", Timestamp(1));
        let err = end_of(&record)
            .err()
            .ok_or("a run with no end has an end")?;
        assert_eq!(
            err,
            AppError::Internal("dev run run-1 ended without a result".into())
        );
        Ok(())
    }

    #[test]
    fn a_record_with_an_end_gives_it() -> TestResult {
        let mut record = dev_run("run-1", "demo-0123abcd", Timestamp(1));
        record.end = Some((Timestamp(2), DevRunEnd::Cancelled));
        assert_eq!(end_of(&record)?, &DevRunEnd::Cancelled);
        Ok(())
    }
}
