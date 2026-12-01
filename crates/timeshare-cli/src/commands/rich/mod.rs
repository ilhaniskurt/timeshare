//! The second renderer of every command: text for a human at a terminal. The plain text of the
//! commands stays as it is; an agent, a pipe, `--json` and MCP never get this. Each renderer
//! takes the data that the plain one takes and returns a [`Block`], or text for a [`Look`].
//!
//! The look of it: two blanks in front of every row, one column for marks, aligned columns, dim
//! secondary data, bold names, cyan for URLs and commands that can run. Color means something
//! (state, mark, link) or it is not there.

pub(crate) mod doctor;
pub(crate) mod error;
pub(crate) mod events;
pub(crate) mod ls;
pub(crate) mod report;
pub(crate) mod setup;
pub(crate) mod simple;
pub(crate) mod stop;
pub(crate) mod up;
pub(crate) mod update;

#[cfg(test)]
mod support;

use crate::commands::HolderView;
use crate::term::block::Block;
use crate::term::table::mark;
use crate::term::{Line, Tone};
use timeshare_domain::session::{HolderKind, Liveness};

/// `text` in `tone`.
pub(crate) fn tone(tone: Tone, text: impl Into<String>) -> Line {
    Line::new().text(tone, text)
}

pub(crate) fn plain(text: impl Into<String>) -> Line {
    tone(Tone::Plain, text)
}

pub(crate) fn dim(text: impl Into<String>) -> Line {
    tone(Tone::Dim, text)
}

pub(crate) fn bold(text: impl Into<String>) -> Line {
    tone(Tone::Bold, text)
}

/// A URL, or a command that can run.
pub(crate) fn link(text: impl Into<String>) -> Line {
    tone(Tone::Info, text)
}

/// `mark`, a blank and `rest`: the one column of marks, then the text.
pub(crate) fn marked(mark: Line, rest: Line) -> Line {
    mark.text(Tone::Plain, " ").append(rest)
}

/// `try  <command>`: what to run next.
pub(crate) fn try_row(command: &str) -> Line {
    dim("try  ").append(link(command))
}

/// A row that says what happened: `✔ text`, wrapped so that nothing is lost.
pub(crate) fn done_row(block: &mut Block, text: Line) {
    block.wrapped(marked(mark::ok(), text), 2);
}

/// One `! text` row for each warning, wrapped.
pub(crate) fn warn_rows(block: &mut Block, warnings: &[String]) {
    for warning in warnings {
        block.wrapped(marked(mark::warn(), plain(warning)), 2);
    }
}

/// A line of detail under a row, dim, wrapped: it starts `under` blanks in.
pub(crate) fn note_row(block: &mut Block, under: usize, text: &str) {
    block.wrapped_in(under, dim(text), 0);
}

/// `text` indented by `under` blanks.
pub(crate) fn indented(under: usize, line: Line) -> Line {
    plain(" ".repeat(under)).append(line)
}

/// The first `max` holders by name, `you` for the caller; the others are `+3`.
pub(crate) fn holder_names(holders: &[HolderView], max: usize) -> String {
    let name = |h: &HolderView| {
        if h.you {
            "you".to_owned()
        } else {
            h.label.clone()
        }
    };
    let shown: Vec<String> = holders.iter().take(max).map(name).collect();
    match holders.len().saturating_sub(max) {
        0 => shown.join(", "),
        more => format!("{} +{more}", shown.join(", ")),
    }
}

/// A holder as a sentence: the name, `(human)` for a human who is not the caller, `(parked)`
/// and the like for a session that is not live, and the note in quotes.
fn holder_text(h: &HolderView) -> (String, bool) {
    let mut parts = vec![if h.you {
        "you".to_owned()
    } else {
        h.label.clone()
    }];
    if h.kind == HolderKind::Human.as_str() && !h.you {
        parts.push("(human)".to_owned());
    }
    if h.liveness != Liveness::Live.as_str() {
        parts.push(format!("({})", h.liveness));
    }
    if let Some(note) = &h.note {
        parts.push(format!("\"{note}\""));
    }
    let more = parts.len() > 1;
    (parts.join(" "), more)
}

/// All holders as `you, alice (human), bob "on it"`.
pub(crate) fn holders_line(holders: &[HolderView]) -> String {
    let each: Vec<String> = holders.iter().map(|h| holder_text(h).0).collect();
    each.join(", ")
}

/// The holders that have more than a name, as [`holders_line`] writes them, with the groups of
/// a mismatch. A holder with only a name is not listed.
pub(crate) fn holder_details(holders: &[HolderView]) -> Vec<String> {
    holders
        .iter()
        .filter_map(|h| {
            let (text, more) = holder_text(h);
            match &h.mismatch {
                Some(groups) => Some(format!("{text} (mismatch: {})", groups.join(", "))),
                None => more.then_some(text),
            }
        })
        .collect()
}

/// `rows` as dim labels and values, aligned, each row `under` blanks in. The value wraps under
/// itself.
pub(crate) fn facts(block: &mut Block, under: usize, rows: Vec<(String, Line)>) {
    let keys = rows
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(0);
    for (key, value) in rows {
        let row = Line::new()
            .text(Tone::Dim, format!("{key:<keys$}"))
            .text(Tone::Plain, "  ")
            .append(value);
        block.wrapped_in(under, row, keys + 2);
    }
}
