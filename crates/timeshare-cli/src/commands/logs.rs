//! `timeshare logs <service> [-n N] [-f] [--raw]`.

use super::Ctx;
use crate::args::VariantArg;
use crate::output::{Done, write_stdout};
use serde::Serialize;
use std::io::ErrorKind;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev::TailLog;
use timeshare_app::usecases::logs::{LogsRequest, log_target, logs, tail_of};
use timeshare_domain::ids::ServiceName;

const POLL: Duration = Duration::from_millis(200);

/// `logs` as JSON.
#[derive(Serialize)]
pub(crate) struct LogsView {
    lines: Vec<String>,
}

/// How `logs` prints: the last `lines`, with `follow` until interrupted, `raw` with escapes.
pub(crate) struct Print {
    pub lines: usize,
    pub follow: bool,
    pub raw: bool,
}

pub(crate) fn run(ctx: &Ctx, service: &str, print: &Print, variant: &VariantArg) -> Done {
    let Print { lines, follow, raw } = *print;
    let variant = match variant.name() {
        Ok(variant) => variant,
        Err(e) => return ctx.emit_error(e),
    };
    let req = LogsRequest {
        cwd: ctx.cwd.clone(),
        hint: ctx.hint.clone(),
        service: ServiceName(service.to_owned()),
        variant,
        lines,
        raw,
    };
    if !follow {
        return ctx.emit(&view(&ctx.deps, &req), |v| v.lines.join("\n"));
    }
    if ctx.json {
        let err = AppError::Usage("--follow cannot be combined with --json".into());
        return ctx.emit_error(err);
    }
    let start = log_target(
        &ctx.deps,
        &ctx.cwd,
        &ctx.hint,
        &req.service,
        req.variant.as_ref(),
    )
    .and_then(|id| {
        let follower = TailLog::from_end(&ctx.deps, &id)?;
        let tail = tail_of(&ctx.deps, &id, lines, raw)?;
        Ok((follower, tail))
    });
    let (follower, tail) = match start {
        Ok(found) => found,
        Err(e) => return ctx.emit_error(e),
    };
    // A stdout that fails ends the command now: every later write would fail too. A closed
    // pipe is not a failure here; the follow loop sees it and ends quietly.
    let shown = ctx.emit(&Ok(LogsView { lines: tail }), |v| v.lines.join("\n"));
    if shown != Done::OK {
        return shown;
    }
    match follow_from(ctx, follower, raw) {
        Ok(()) => Done::OK,
        Err(err) => ctx.emit_error(err),
    }
}

/// Runs `logs` without `--follow` and returns its JSON view.
pub(crate) fn view(deps: &Deps, req: &LogsRequest) -> Result<LogsView, AppError> {
    logs(deps, req).map(|lines| LogsView { lines })
}

/// Prints what is appended to the log after `tail`'s position, until the process is interrupted,
/// the reader goes away (a closed pipe) or a read fails. Stripping works on whole lines,
/// so an escape sequence that two reads split is still removed.
fn follow_from(ctx: &Ctx, mut tail: TailLog, raw: bool) -> Result<(), AppError> {
    let mut partial: Vec<u8> = Vec::new();
    loop {
        std::thread::sleep(POLL);
        let bytes = tail.poll(&ctx.deps)?;
        let written = if raw {
            write_stdout(&bytes)
        } else {
            partial.extend_from_slice(&bytes);
            let cut = partial
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i + 1);
            let whole: Vec<u8> = partial.drain(..cut).collect();
            write_stdout(&strip_ansi_escapes::strip(whole))
        };
        match written {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(()),
            Err(e) => return Err(AppError::Internal(format!("cannot write the log: {e}"))),
        }
    }
}
