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

use super::{dim, link, marked, plain};
use crate::commands::up::detail_lines;
use crate::term::Tone;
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
        Self {
            message: e.to_string(),
            details: detail_lines(e),
            hints: e.hint_commands(),
        }
    }

    /// The failure of a dev run as it was stored: the code, the message and the hints are
    /// data, the detail lines come from the stored plain text, which stays as it was.
    fn recorded(f: &DevRunFailure) -> Self {
        let text = f.text.trim_end_matches('\n');
        let after = text
            .strip_prefix("timeshare: ")
            .and_then(|t| t.strip_prefix(f.message.as_str()))
            .unwrap_or_else(|| text.split_once('\n').map_or("", |(_, rest)| rest));
        let hints: Vec<String> = f
            .hint_commands
            .iter()
            .map(|h| format!("  try: {h}"))
            .collect();
        Self {
            message: f.message.clone(),
            details: after
                .lines()
                .filter(|l| !l.is_empty() && !hints.iter().any(|h| h == l))
                .map(str::to_owned)
                .collect(),
            hints: f.hint_commands.clone(),
        }
    }

    fn block(&self) -> Block {
        let mut block = Block::new();
        let mut lines = self.message.lines();
        let first = lines.next().unwrap_or_default();
        block.wrapped(marked(mark::fail(), plain(first)), 2);
        for line in lines {
            block.wrapped_in(2, plain(line), 0);
        }
        let mut in_log = false;
        for detail in &self.details {
            if detail.trim() == "log:" {
                in_log = true;
            } else if let Some(entry) = detail.strip_prefix("    ").filter(|_| in_log) {
                let clean = strip_ansi_escapes::strip_str(entry);
                let row = dim("│ ").text(Tone::Plain, clean);
                block.wrapped_in(2, row, 2);
            } else {
                in_log = false;
                let text = detail.strip_prefix("  ").unwrap_or(detail);
                let lead = text.len() - text.trim_start().len();
                block.wrapped_in(2 + lead, dim(text.trim_start()), 0);
            }
        }
        for hint in &self.hints {
            block.wrapped_in(2, dim("try  ").append(link(hint)), 5);
        }
        block
    }

    fn text(&self, look: &Look) -> String {
        format!("{}\n", self.block().render(look))
    }
}

/// `✖ message`, its details dim, the log tail behind a dim `│`, then a `try  <command>` row for
/// each hint. Ends with a newline.
pub(crate) fn rich_error(e: &AppError, look: &Look) -> String {
    Failure::of(e).text(look)
}

/// [`rich_error`] for the failure that a dev run recorded.
pub(crate) fn rich_recorded(f: &DevRunFailure, look: &Look) -> String {
    Failure::recorded(f).text(look)
}

#[cfg(test)]
mod tests;
