//! The short answers: `leave`, `hold`, `note`, `sweep` and `init`. A `✔` row says what was done.

use super::{bold, dim, done_row, facts, marked, note_row, plain, try_row, warn_rows};
use crate::commands::leave::LeaveView;
use crate::commands::sweep::SweepView;
use crate::term::block::Block;
use crate::term::table::{home_path, mark};
use crate::term::{Line, Tone};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};
use timeshare_app::usecases::leave::NOT_STOPPED;
use timeshare_domain::time::{Timestamp, duration_text};

/// `leave`: what was left, what stops, what stays up and why, what lingers, and the warnings.
pub(crate) fn leave(v: &LeaveView, now: Timestamp) -> Block {
    let mut block = Block::new();
    if v.left.is_empty() {
        block.line(dim("Nothing to leave."));
    } else {
        done_row(&mut block, plain("left ").append(bold(v.left.join(", "))));
    }
    if !v.stopped.is_empty() {
        done_row(
            &mut block,
            plain("stopping ").append(bold(v.stopped.join(", "))),
        );
    }
    for kept in &v.kept {
        block.wrapped(marked(mark::pending(), bold(&kept.instance)), 2);
        let why = kept.holders.join(", ");
        let note = if why.starts_with(NOT_STOPPED) {
            why
        } else {
            format!("held by {why}")
        };
        note_row(&mut block, 4, &note);
    }
    for l in &v.lingering {
        let left = duration_text(Timestamp(l.until).since(now));
        let row =
            bold(&l.instance).append(dim(format!(" lingers on port {}, stops in {left}", l.port)));
        block.wrapped(marked(mark::pending(), row), 2);
    }
    warn_rows(&mut block, &v.warnings);
    block
}

/// `until` is milliseconds since the epoch.
pub(crate) fn hold(until: u64, now: Timestamp) -> Block {
    let mut block = Block::new();
    let left = Timestamp(until).since(now);
    done_row(
        &mut block,
        plain("this session counts as live for ").append(bold(duration_text(left))),
    );
    let at = UNIX_EPOCH + Duration::from_millis(until);
    block.line(dim(format!(
        "  until {} (UTC)",
        humantime::format_rfc3339_seconds(at)
    )));
    block
}

pub(crate) fn note(set: bool) -> Block {
    let mut block = Block::new();
    done_row(
        &mut block,
        plain(if set { "note set" } else { "note cleared" }),
    );
    block
}

/// What a sweep did, one count for each thing, a count of nothing dim.
pub(crate) fn sweep(v: &SweepView) -> Block {
    let mut block = Block::new();
    done_row(&mut block, plain("swept"));
    let count = |n: usize| {
        if n == 0 {
            dim("0")
        } else {
            bold(n.to_string())
        }
    };
    facts(
        &mut block,
        2,
        vec![
            ("sessions released".to_owned(), count(v.released_sessions)),
            ("instances reaped".to_owned(), count(v.reaped.len())),
            ("orphans killed".to_owned(), count(v.killed_orphans.len())),
            ("files deleted".to_owned(), count(v.deleted_files)),
        ],
    );
    if !v.warnings.is_empty() {
        block.gap();
        warn_rows(&mut block, &v.warnings);
    }
    block
}

/// The file `init` wrote, and what to do next.
pub(crate) fn init(path: &str) -> Block {
    let mut block = Block::new();
    done_row(
        &mut block,
        plain("wrote ").append(Line::new().text(Tone::Bold, home_path(Path::new(path)))),
    );
    block.line(dim("  Edit it to match the project, then check it."));
    block.gap();
    block.line(try_row("timeshare doctor"));
    block
}
