//! `doctor` as checks in four sections. A check has a mark: `✔` it is fine, `!` it needs a look,
//! `✖` it is broken. The other facts have none.
//!
//! ```text
//!   Session
//!     ✔ identity     s-ab12 (source: env TIMESHARE_SESSION)
//!   Project
//!     ✔ config       demo (2 services)
//!     ✔ port 5000    api, free
//! ```

use super::{dim, first_line, indented, plain, rest_rows};
use crate::commands::doctor::DoctorView;
use crate::term::block::{Block, INDENT};
use crate::term::table::{home_path, mark, section};
use crate::term::{Line, Tone};
use std::path::Path;

/// One row: a mark (`None` is a blank), the name of the fact and its value.
struct Check {
    mark: Option<Line>,
    key: String,
    value: Line,
    /// The text that `value` starts: its lines after the first go under it.
    text: String,
}

fn check(mark: Line, key: impl Into<String>, value: Line) -> Check {
    Check {
        mark: Some(mark),
        key: key.into(),
        value,
        text: String::new(),
    }
}

/// A check whose value is outside text, which can have several lines (a config error shows
/// the line of the file and a caret under it).
fn check_text(mark: Line, key: impl Into<String>, text: &str) -> Check {
    Check {
        value: plain(first_line(text)),
        text: text.to_owned(),
        ..check(mark, key, Line::new())
    }
}

fn fact(key: impl Into<String>, value: Line) -> Check {
    Check {
        mark: None,
        key: key.into(),
        value,
        text: String::new(),
    }
}

/// A value needs at least this many columns beside its label; with less, it goes under it.
const VALUE_MIN: usize = 28;

/// The text of `doctor` for a terminal of `width` columns, with the paths shortened by the home
/// directory.
pub(crate) fn block(v: &DoctorView, width: usize) -> Block {
    let sections = [
        ("Session", session(v)),
        ("Project", project(v)),
        ("Install", install(v)),
        ("State", state(v)),
    ];
    let keys = sections
        .iter()
        .flat_map(|(_, rows)| rows)
        .map(|c| c.key.chars().count())
        .max()
        .unwrap_or(0);
    let room = width.saturating_sub(INDENT);
    let stacked = width.saturating_sub(INDENT + 2 + 2 + keys + 2) < VALUE_MIN;
    let mut block = Block::new();
    for (title, rows) in sections {
        block.gap();
        block.line(section(title));
        for row in rows {
            let mark = row.mark.unwrap_or_else(|| plain(" "));
            let head = mark.text(Tone::Plain, " ");
            let own = 2 + 2 + row.key.chars().count() + 2 + row.value.width();
            if stacked && row.text.is_empty() && own <= room {
                // A short value stays beside its label, which takes the room it needs.
                let line = head
                    .text(Tone::Dim, row.key)
                    .text(Tone::Plain, "  ")
                    .append(row.value);
                block.wrapped_in(2, line, 0);
                continue;
            }
            if stacked {
                block.line(indented(2, head.text(Tone::Dim, row.key)));
                block.wrapped_in(4, row.value, 0);
                rest_rows(&mut block, 4, &row.text);
                continue;
            }
            let key = format!("{:<keys$}", row.key);
            let line = head
                .text(Tone::Dim, key)
                .text(Tone::Plain, "  ")
                .append(row.value);
            block.wrapped_in(2, line, keys + 4);
            rest_rows(&mut block, keys + 6, &row.text);
        }
    }
    if !v.warnings.is_empty() {
        block.gap();
        super::warn_rows(&mut block, &v.warnings);
    }
    block
}

fn session(v: &DoctorView) -> Vec<Check> {
    vec![match (&v.identity, &v.identity_error) {
        (Some(id), _) => check(
            mark::ok(),
            "identity",
            plain(&id.session_id).append(dim(format!(" (source: {})", id.source))),
        ),
        (None, e) => check_text(
            mark::warn(),
            "identity",
            &format!("none ({})", e.as_deref().unwrap_or("unknown")),
        ),
    }]
}

fn project(v: &DoctorView) -> Vec<Check> {
    let mut rows = vec![match (&v.config, &v.config_error) {
        (Some(summary), _) => check(mark::ok(), "config", plain(summary)),
        (None, e) => {
            let mark = if v.config_invalid {
                mark::fail()
            } else {
                mark::warn()
            };
            check_text(mark, "config", e.as_deref().unwrap_or("unknown"))
        }
    }];
    rows.extend(v.ports.iter().map(|p| {
        let free = !p.status.starts_with("foreign") && !p.status.starts_with("unknown");
        let mark = if free { mark::ok() } else { mark::warn() };
        check(
            mark,
            format!("port {}", p.port),
            plain(format!("{}, {}", p.service, p.status)),
        )
    }));
    rows
}

fn install(v: &DoctorView) -> Vec<Check> {
    let installed = match (&v.install, &v.install_error) {
        // `install_line` writes `unknown (<path>)` for a binary whose install is not known.
        (Some(line), _) if line.starts_with("unknown (") => {
            check(mark::warn(), "install", plain(line))
        }
        (Some(line), _) => check(mark::ok(), "install", plain(line)),
        (None, e) => check_text(
            mark::warn(),
            "install",
            &format!("unknown ({})", e.as_deref().unwrap_or("unknown")),
        ),
    };
    vec![
        fact("platform", plain(&v.platform)),
        installed,
        fact("binary", plain(home_path(Path::new(&v.binary)))),
    ]
}

fn state(v: &DoctorView) -> Vec<Check> {
    let max = match v.max_instances {
        Some(n) => plain(n.to_string()),
        None => dim("none"),
    };
    let telemetry = match &v.telemetry.dir {
        Some(dir) => plain("on").append(dim(format!(" ({})", home_path(Path::new(dir))))),
        None => dim("off"),
    };
    vec![
        fact("state dir", plain(home_path(Path::new(&v.state_dir)))),
        fact("max instances", max),
        fact("telemetry", telemetry),
    ]
}

#[cfg(test)]
mod tests;
