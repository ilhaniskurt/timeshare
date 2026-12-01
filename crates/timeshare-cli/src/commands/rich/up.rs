//! The summary of `up` and `restart`: one row for each service, with a mark, its name, its
//! state, its URL and what was done; a dim row for the holders and the capabilities; a `!` row
//! for each warning.
//!
//! ```text
//!   ✔ api  ready      https://localhost:7078  joined
//!     held by you, s-ab12 "editing map SSE" · upstream: on
//!   ! web  listening  https://localhost:5199  started
//!     ! listening but not answering yet
//! ```

use super::{bold, holders_line, link, marked, note_row, plain, tone};
use crate::commands::up::{ServiceView, UpView};
use crate::term::block::{Block, INDENT};
use crate::term::look::Look;
use crate::term::table::{ALWAYS, Column, fit, mark};
use crate::term::{Line, Tone};

const KEEP_ACTION: u8 = 1;
const KEEP_STATE: u8 = 2;

/// The text of `up` for a rich stdout.
pub(crate) fn summary(v: &UpView, look: &Look) -> String {
    block(&v.services, look).render(look)
}

/// The rows of the services.
pub(crate) fn block(services: &[ServiceView], look: &Look) -> Block {
    let mut block = Block::new();
    let room = look.width.saturating_sub(INDENT);
    let fitted = fit(columns(services), false, room);
    let kept_state = fitted.kept.contains(&"STATE");
    for (service, row) in services.iter().zip(fitted.lines) {
        block.line(row);
        let mut notes = Vec::new();
        if !kept_state {
            notes.push(readiness(service).to_owned());
        }
        if !service.holders.is_empty() {
            notes.push(format!("held by {}", holders_line(&service.holders)));
        }
        notes.extend(
            service
                .capabilities
                .iter()
                .map(|(cap, on)| format!("{cap}: {}", if *on { "on" } else { "off" })),
        );
        if !notes.is_empty() {
            note_row(&mut block, 2, &notes.join(" · "));
        }
        for text in problems(service) {
            block.wrapped_in(2, marked(mark::warn(), plain(text)), 2);
        }
    }
    block
}

fn columns(services: &[ServiceView]) -> Vec<Column> {
    let each =
        |cell: &dyn Fn(&ServiceView) -> Line| -> Vec<Line> { services.iter().map(cell).collect() };
    vec![
        Column::new(
            "SERVICE",
            ALWAYS,
            each(&|s| marked(status_mark(s), bold(&s.service))),
        ),
        Column::new(
            "STATE",
            KEEP_STATE,
            each(&|s| tone(word_tone(s), readiness(s))),
        ),
        Column::new("URL", ALWAYS, each(&|s| link(&s.url))),
        Column::new(
            "ACTION",
            KEEP_ACTION,
            each(&|s| plain(s.action.replace('_', " "))),
        ),
    ]
}

/// What the instance said when `up` returned: `ready`, `listening`, or `starting` when `up`
/// did not wait.
fn readiness(s: &ServiceView) -> &'static str {
    s.readiness.unwrap_or("starting")
}

fn is_ready(s: &ServiceView) -> bool {
    readiness(s) == "ready"
}

fn word_tone(s: &ServiceView) -> Tone {
    if is_ready(s) { Tone::Good } else { Tone::Warn }
}

/// `✔` for a service that answered and joined as it should, else `!`.
fn status_mark(s: &ServiceView) -> Line {
    if is_ready(s) && s.mismatch.is_none() {
        mark::ok()
    } else {
        mark::warn()
    }
}

/// The things to say about a service after its row: a join despite a mismatch, stale groups,
/// and its own warnings.
fn problems(s: &ServiceView) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(groups) = &s.mismatch {
        texts.push(format!("joined despite mismatch ({})", groups.join(", ")));
    }
    if let Some(groups) = &s.stale {
        texts.push(format!("stale: {}", groups.join(", ")));
    }
    texts.extend(s.warnings.iter().cloned());
    texts
}

#[cfg(test)]
mod tests;
