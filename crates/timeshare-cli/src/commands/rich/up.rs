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

use super::{bold, dim, holders_line, link, marked, plain, text_rows, tone};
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

/// The rows of the services. What a narrow terminal drops (the state word, the action, a URL
/// that does not fit beside the name) moves to the dim row under the service.
pub(crate) fn block(services: &[ServiceView], look: &Look) -> Block {
    let mut block = Block::new();
    let room = look.width.saturating_sub(INDENT);
    let mut fitted = fit(columns(services, true), false, room);
    let url_moved = fitted.lines.iter().any(|l| l.width() > room);
    if url_moved {
        fitted = fit(columns(services, false), false, room);
    }
    let kept = |header: &str| fitted.kept.contains(&header);
    let (state, action) = (kept("STATE"), kept("ACTION"));
    for (service, row) in services.iter().zip(fitted.lines.iter()) {
        block.line(row.clone());
        let mut facts = Vec::new();
        if url_moved {
            facts.push(link(&service.url));
        }
        let mut texts = Vec::new();
        if !state {
            texts.push(readiness(service).to_owned());
        }
        if !action {
            texts.push(action_text(service));
        }
        if !service.holders.is_empty() {
            texts.push(format!("held by {}", holders_line(&service.holders)));
        }
        texts.extend(
            service
                .capabilities
                .iter()
                .map(|(cap, on)| format!("{cap}: {}", if *on { "on" } else { "off" })),
        );
        facts.extend(texts.into_iter().map(dim));
        block.facts(2, facts);
        for text in problems(service) {
            text_rows(&mut block, 2, marked(mark::warn(), Line::new()), 2, &text);
        }
    }
    block
}

/// What was done; a join despite a mismatch is a join here, the warning row says the rest.
fn action_text(s: &ServiceView) -> String {
    if s.mismatch.is_some() {
        "joined".to_owned()
    } else {
        s.action.replace('_', " ")
    }
}

fn columns(services: &[ServiceView], with_url: bool) -> Vec<Column> {
    let each =
        |cell: &dyn Fn(&ServiceView) -> Line| -> Vec<Line> { services.iter().map(cell).collect() };
    let mut columns = vec![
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
    ];
    if with_url {
        columns.push(Column::new("URL", ALWAYS, each(&|s| link(&s.url))));
    }
    columns.push(Column::new(
        "ACTION",
        KEEP_ACTION,
        each(&|s| plain(action_text(s))),
    ));
    columns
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
