//! The building blocks of rich text: aligned tables, section titles, marks, the state of an
//! instance, a progress bar and the path of a home directory.

use super::{Line, Tone};
use crate::view::ui::text::state_word;
use std::path::Path;
use timeshare_domain::instance::InstanceState;

/// The gap between two columns.
const GAP: &str = "  ";

/// `headers` and `rows` as lines with aligned columns, measured in display cells. The last
/// column is not padded. A row with fewer cells than the table has columns ends early.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "ls and the other tables use it, in the next commit"
    )
)]
pub(crate) fn table(headers: &[&str], rows: Vec<Vec<Line>>) -> Vec<Line> {
    let head: Vec<Line> = headers
        .iter()
        .map(|h| Line::new().text(Tone::Dim, *h))
        .collect();
    let columns = rows.iter().map(Vec::len).fold(head.len(), usize::max);
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            std::iter::once(&head)
                .chain(&rows)
                .filter_map(|row| row.get(c))
                .map(Line::width)
                .max()
                .unwrap_or(0)
        })
        .collect();
    std::iter::once(head)
        .chain(rows)
        .map(|row| aligned(row, &widths))
        .collect()
}

fn aligned(row: Vec<Line>, widths: &[usize]) -> Line {
    let last = row.len().saturating_sub(1);
    let mut line = Line::new();
    for (c, cell) in row.into_iter().enumerate() {
        let room = widths
            .get(c)
            .copied()
            .unwrap_or(0)
            .saturating_sub(cell.width());
        line = line.append(cell);
        if c < last {
            line = line.text(Tone::Plain, format!("{}{GAP}", " ".repeat(room)));
        }
    }
    line
}

/// The title of a group of lines.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the commands use it, in the next commit")
)]
pub(crate) fn section(title: &str) -> Line {
    Line::new().text(Tone::Bold, title)
}

/// One-cell marks in front of a line: `✔` done, `✖` failed, `!` warning, `○` waiting, and the
/// braille spinner while it runs.
pub(crate) mod mark {
    use super::{Line, Tone};

    const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the commands use it, in the next commit")
    )]
    pub(crate) fn ok() -> Line {
        Line::new().text(Tone::Good, "✔")
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the commands use it, in the next commit")
    )]
    pub(crate) fn fail() -> Line {
        Line::new().text(Tone::Bad, "✖")
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the commands use it, in the next commit")
    )]
    pub(crate) fn warn() -> Line {
        Line::new().text(Tone::Warn, "!")
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the commands use it, in the next commit")
    )]
    pub(crate) fn pending() -> Line {
        Line::new().text(Tone::Dim, "○")
    }

    /// The spinner at tick `frame`.
    pub(crate) fn spinner(frame: usize) -> Line {
        Line::new().text(Tone::Info, SPINNER[frame % SPINNER.len()])
    }
}

/// `● ready`, in the color that the viewer gives the state: green ready, yellow starting or
/// restarting, red crashed, grey (dim) stopping or stopped.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "ls and up use it, in the next commit")
)]
pub(crate) fn state_line(state: InstanceState, exit_code: Option<i32>) -> Line {
    let tone = match state {
        InstanceState::Ready => Tone::Good,
        InstanceState::Starting | InstanceState::Restarting => Tone::Warn,
        InstanceState::Crashed => Tone::Bad,
        InstanceState::Stopping { .. } | InstanceState::Stopped { .. } => Tone::Dim,
    };
    Line::new()
        .text(tone, "●")
        .text(Tone::Plain, " ")
        .text(tone, state_word(state, exit_code))
}

/// A bar of `cells` cells for `done` of `total`: `━` done, `╸` at the tip, `─` for the rest.
/// With no total, the bar is empty.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the progress of update uses it, in the next commit"
    )
)]
pub(crate) fn bar(done: u64, total: u64, cells: usize) -> Line {
    let filled = if total == 0 {
        0
    } else {
        let part =
            u128::from(done.min(total)) * u128::try_from(cells).unwrap_or(0) / u128::from(total);
        usize::try_from(part).unwrap_or(cells)
    };
    let tip = usize::from(total > 0 && done > 0 && filled < cells);
    Line::new()
        .text(Tone::Info, "━".repeat(filled))
        .text(Tone::Info, "╸".repeat(tip))
        .text(Tone::Dim, "─".repeat(cells.saturating_sub(filled + tip)))
}

/// `path` with the home directory (the env var `HOME`) written as `~`.
#[expect(
    dead_code,
    reason = "ls and the other commands use it, in the next commit"
)]
pub(crate) fn home_path(path: &Path) -> String {
    let home = std::env::var_os("HOME");
    under_home(path, home.as_deref().map(Path::new))
}

fn under_home(path: &Path, home: Option<&Path>) -> String {
    // A home of `/` would turn every absolute path into `~/...`.
    let shown = home
        .filter(|h| h.parent().is_some())
        .and_then(|h| path.strip_prefix(h).ok());
    match shown {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests;
