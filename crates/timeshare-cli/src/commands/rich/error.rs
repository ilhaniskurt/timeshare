//! The one text of an error for a human at a terminal. Every path that prints an error to a
//! human uses it: the commands (`Ctx::emit*`), the failure that a dev run recorded, the cwd
//! error of `run_command` and the refusal of `view`.
//!
//! ```text
//!   ✖ api did not become ready: timed out
//!     a retry on another port may be running; check timeshare ls
//!     │ vite: port 5173 is in use
//!     try  timeshare ls
//! ```

use super::{dim, link, marked, plain, text_rows};
use crate::commands::up::{detail_lines, headline, recorded_headline};
use crate::term::Line;
use crate::term::block::Block;
use crate::term::look::Look;
use crate::term::table::mark;
use timeshare_app::error::AppError;
use timeshare_domain::dev_run::DevRunFailure;

/// What an error says, apart from how it looks.
struct Failure {
    message: String,
    /// The lines after the message in the plain text: candidates, or `log:` and its tail.
    details: Vec<String>,
    hints: Vec<String>,
}

impl Failure {
    fn of(e: &AppError) -> Self {
        let mut failure = Self {
            message: headline(e),
            details: detail_lines(e),
            hints: e.hint_commands(),
        };
        if let AppError::NotFound(what) = e {
            failure.not_found(what);
        }
        failure
    }

    /// A not-found error says what was not found in a sentence, and, for a service or an
    /// instance, where to look. This is for the terminal only: the plain text, the JSON
    /// message and the hints of the error are as they were.
    fn not_found(&mut self, what: &str) {
        let names_one = ["service ", "instance ", "dev run "]
            .iter()
            .any(|noun| what.starts_with(noun));
        if names_one {
            self.message = format!("{what} was not found");
        }
        let lists = what.starts_with("service ")
            || what.starts_with("instance ")
            || what.starts_with("no instance ");
        let list = "timeshare ls".to_owned();
        if lists && !self.hints.contains(&list) {
            self.hints.push(list);
        }
    }

    /// The failure of a dev run as it was stored: the code, the message and the hints are
    /// data, the detail lines come from the stored plain text, which stays as it was.
    fn recorded(f: &DevRunFailure) -> Self {
        let message = recorded_headline(f);
        let text = f.text.trim_end_matches('\n');
        let after = text
            .strip_prefix("timeshare: ")
            .and_then(|t| t.strip_prefix(message))
            .unwrap_or_else(|| text.split_once('\n').map_or("", |(_, rest)| rest));
        let hints: Vec<String> = f
            .hint_commands
            .iter()
            .map(|h| format!("  try: {h}"))
            .collect();
        let mut failure = Self {
            message: message.to_owned(),
            details: after
                .lines()
                .filter(|l| !l.is_empty() && !hints.iter().any(|h| h == l))
                .map(str::to_owned)
                .collect(),
            hints: f.hint_commands.clone(),
        };
        if f.code == "not_found" {
            failure.not_found(&f.message);
        }
        failure
    }

    fn block(&self) -> Block {
        let mut block = Block::new();
        match error_headline(&self.message) {
            Some((headline, rest)) => {
                let prefix = marked(mark::fail(), Line::new());
                block.wrapped(prefix.append(plain(headline)), 2);
                diagnostic_rows(&mut block, &rest);
            }
            None => text_rows(
                &mut block,
                0,
                marked(mark::fail(), Line::new()),
                2,
                &self.message,
            ),
        }
        let mut in_log = false;
        for detail in &self.details {
            if detail.trim() == "log:" {
                in_log = true;
            } else if let Some(entry) = detail.strip_prefix("    ").filter(|_| in_log) {
                let clean = strip_ansi_escapes::strip_str(entry);
                block.guttered(2, dim("│ "), plain(clean));
            } else {
                in_log = false;
                let text = detail.strip_prefix("  ").unwrap_or(detail);
                let lead = text.len() - text.trim_start().len();
                block.wrapped_in(2 + lead, dim(text.trim_start()), 0);
            }
        }
        for hint in &self.hints {
            block.long(2, dim("try  ").append(link(hint)));
        }
        block
    }

    fn text(&self, look: &Look) -> String {
        format!("{}\n", self.block().render(look))
    }
}

/// A message of several lines that has a line which starts with `error` (the compiler of
/// `cargo` says what failed there, after the lines of what it was doing): that line, and the
/// other lines in their order. `None` for any other message.
fn error_headline(message: &str) -> Option<(&str, Vec<&str>)> {
    let lines: Vec<&str> = message.lines().collect();
    let says_error = |line: &str| {
        let line = line.trim_start();
        // `cargo: error: ...`: a tool name in front of the line.
        let after = line
            .split_once(": ")
            .filter(|(tool, _)| !tool.contains(' '))
            .map_or(line, |(_, rest)| rest);
        line.starts_with("error") || after.starts_with("error")
    };
    let at = lines.iter().position(|l| says_error(l))?;
    if lines.len() < 2 {
        return None;
    }
    let rest = lines
        .iter()
        .enumerate()
        .filter(|(n, _)| *n != at)
        .map(|(_, l)| *l)
        .collect();
    Some((lines[at].trim(), rest))
}

/// The other lines of an error message, each with the blanks it has of its own. A blank line
/// between two diagnostics stays one blank row; none starts or ends the rows.
fn diagnostic_rows(block: &mut Block, lines: &[&str]) {
    let mut blank = false;
    let mut any = false;
    for line in lines {
        if line.trim().is_empty() {
            blank = any;
            continue;
        }
        if blank {
            block.gap();
        }
        blank = false;
        any = true;
        let own = line.len() - line.trim_start().len();
        block.wrapped_in(2 + own, plain(line.trim()), 0);
    }
}

/// `✖ message`, its details dim, the log tail behind a dim `│`, then a `try  <command>` row for
/// each hint. Ends with a newline.
pub(crate) fn rich_error(e: &AppError, look: &Look) -> String {
    Failure::of(e).text(look)
}

/// The text of `e` for a human on a stderr that has `look`: [`rich_error`] when it is rich,
/// else what `plain` makes. The one place that makes this choice.
pub(crate) fn error_for(look: &Look, e: &AppError, plain: impl Fn(&AppError) -> String) -> String {
    if look.rich {
        rich_error(e, look)
    } else {
        plain(e)
    }
}

/// [`rich_error`] for the failure that a dev run recorded.
pub(crate) fn rich_recorded(f: &DevRunFailure, look: &Look) -> String {
    Failure::recorded(f).text(look)
}

#[cfg(test)]
mod tests;
