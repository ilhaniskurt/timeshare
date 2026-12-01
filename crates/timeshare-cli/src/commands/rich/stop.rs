//! `stop`, `stop --linger`, `stop --every` and `dev down`.

use super::{bold, dim, done_row, holders_line, marked, note_row, plain, try_row, warn_rows};
use crate::commands::dev_text::DownView;
use crate::commands::stop::StopView;
use crate::term::Line;
use crate::term::block::Block;
use crate::term::table::{grid, mark};

/// `stop <service>`: what is stopping, what stays up for its holders, and the warnings.
pub(crate) fn one(v: &StopView) -> Block {
    let mut block = Block::new();
    for id in &v.stopped {
        done_row(&mut block, plain("stopping ").append(bold(id)));
    }
    for kept in &v.kept {
        done_row(&mut block, plain("left ").append(bold(&kept.instance)));
        note_row(
            &mut block,
            2,
            &format!("keeps running for {}", holders_line(&kept.holders)),
        );
    }
    warn_rows(&mut block, &v.warnings);
    block
}

/// `dev down`, and the bulk stops: one row for each service.
pub(crate) fn down(v: &DownView) -> Block {
    let mut block = Block::new();
    match v.cancelled.len() {
        0 => {}
        1 => done_row(&mut block, plain("cancelled 1 launch")),
        n => done_row(&mut block, plain(format!("cancelled {n} launches"))),
    }
    let mut rows: Vec<Vec<Line>> = v
        .stopped
        .iter()
        .map(|s| vec![marked(mark::ok(), bold(&s.service)), plain("stopped")])
        .collect();
    rows.extend(v.kept.iter().map(|k| {
        let held = format!("for {}", holders_line(&k.holders));
        let name = marked(mark::pending(), bold(&k.service));
        vec![name, plain("kept"), dim(held)]
    }));
    let listed = !rows.is_empty();
    for line in grid(rows) {
        block.wrapped(line, 2);
    }
    if !listed && v.cancelled.is_empty() {
        block.line(dim("Nothing to stop."));
    }
    for service in &v.still_held {
        block.wrapped(
            marked(
                mark::warn(),
                plain(format!("{service} is still held by you")),
            ),
            2,
        );
    }
    if !v.still_held.is_empty() {
        block.long(2, try_row("timeshare dev down --all"));
    }
    warn_rows(&mut block, &v.warnings);
    block
}

/// A bulk stop where the user answered No, or nothing matched.
pub(crate) fn nothing() -> Block {
    let mut block = Block::new();
    block.line(dim("Nothing stopped."));
    block
}
