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
pub(crate) fn table(headers: &[&str], rows: Vec<Vec<Line>>) -> Vec<Line> {
    let head: Vec<Line> = headers
        .iter()
        .map(|h| Line::new().text(Tone::Dim, *h))
        .collect();
    align(std::iter::once(head).chain(rows).collect())
}

/// [`table`] without the header row.
pub(crate) fn grid(rows: Vec<Vec<Line>>) -> Vec<Line> {
    align(rows)
}

fn align(rows: Vec<Vec<Line>>) -> Vec<Line> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            rows.iter()
                .filter_map(|row| row.get(c))
                .map(Line::width)
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.into_iter().map(|row| aligned(row, &widths)).collect()
}

/// How much a column matters: [`ALWAYS`] is never dropped, a lower number goes first.
pub(crate) const ALWAYS: u8 = u8::MAX;

/// One column of a table that gives way in a narrow terminal.
pub(crate) struct Column {
    pub header: &'static str,
    pub cells: Vec<Line>,
    pub keep: u8,
    /// What the column shows instead of `cells` when the table is too wide, before the column
    /// goes: its header and cells.
    pub compact: Option<(&'static str, Vec<Line>)>,
}

impl Column {
    pub(crate) fn new(header: &'static str, keep: u8, cells: Vec<Line>) -> Self {
        Self {
            header,
            cells,
            keep,
            compact: None,
        }
    }

    pub(crate) fn compact(mut self, header: &'static str, cells: Vec<Line>) -> Self {
        self.compact = Some((header, cells));
        self
    }

    fn width(&self, headed: bool) -> usize {
        let cells = self.cells.iter().map(Line::width).max().unwrap_or(0);
        if headed {
            cells.max(self.header.chars().count())
        } else {
            cells
        }
    }
}

/// What [`fit`] made.
pub(crate) struct Fitted {
    /// The header first, when the table has one.
    pub lines: Vec<Line>,
    /// The headers of the columns that are still there (a compact column keeps its own).
    pub kept: Vec<&'static str>,
}

/// The columns as aligned lines in at most `width` columns. While the table is too wide, the
/// least important column that can give way changes to its compact form, or goes when it has
/// none or already shows it. Columns that are [`ALWAYS`] stay. A line that is still too wide
/// is cut when it is rendered.
pub(crate) fn fit(mut columns: Vec<Column>, headed: bool, width: usize) -> Fitted {
    loop {
        let total = columns.iter().map(|c| c.width(headed)).sum::<usize>()
            + GAP.len() * columns.len().saturating_sub(1);
        let weakest = columns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.keep != ALWAYS)
            .min_by_key(|(_, c)| c.keep)
            .map(|(at, _)| at);
        let Some(at) = weakest.filter(|_| total > width) else {
            break;
        };
        match columns[at].compact.take() {
            Some((short, cells_short)) => {
                columns[at].header = short;
                columns[at].cells = cells_short;
            }
            None => {
                columns.remove(at);
            }
        }
    }
    let rows = columns.iter().map(|c| c.cells.len()).max().unwrap_or(0);
    let mut by_row: Vec<Vec<Line>> = (0..rows).map(|_| Vec::new()).collect();
    let mut headers = Vec::new();
    for column in columns {
        headers.push(column.header);
        for (row, cell) in by_row.iter_mut().zip(column.cells) {
            row.push(cell);
        }
    }
    let lines = if headed {
        table(&headers, by_row)
    } else {
        grid(by_row)
    };
    Fitted {
        lines,
        kept: headers,
    }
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
pub(crate) fn section(title: &str) -> Line {
    Line::new().text(Tone::Bold, title)
}

/// One-cell marks in front of a line: `✔` done, `✖` failed, `!` warning, `○` waiting, and the
/// braille spinner while it runs.
pub(crate) mod mark {
    use super::{Line, Tone};

    const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

    pub(crate) fn ok() -> Line {
        Line::new().text(Tone::Good, "✔")
    }

    pub(crate) fn fail() -> Line {
        Line::new().text(Tone::Bad, "✖")
    }

    pub(crate) fn warn() -> Line {
        Line::new().text(Tone::Warn, "!")
    }

    pub(crate) fn pending() -> Line {
        Line::new().text(Tone::Dim, "○")
    }

    /// The spinner at tick `frame`.
    pub(crate) fn spinner(frame: usize) -> Line {
        Line::new().text(Tone::Info, SPINNER[frame % SPINNER.len()])
    }
}

/// `● ready`, in the color that the viewer gives the state: green ready, yellow starting or
/// restarting, red crashed, grey stopping or stopped.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the live rows of up use it, in the next commit")
)]
pub(crate) fn state_line(state: InstanceState, exit_code: Option<i32>) -> Line {
    let tone = match state {
        InstanceState::Ready => Tone::Good,
        InstanceState::Starting | InstanceState::Restarting => Tone::Warn,
        InstanceState::Crashed => Tone::Bad,
        InstanceState::Stopping { .. } | InstanceState::Stopped { .. } => Tone::Grey,
    };
    Line::new()
        .text(tone, "●")
        .text(Tone::Plain, " ")
        .text(tone, state_word(state, exit_code))
}

fn word_tone(word: &str) -> Tone {
    match word {
        "ready" => Tone::Good,
        "starting" | "restarting" => Tone::Warn,
        "crashed" => Tone::Bad,
        _ => Tone::Grey,
    }
}

/// `●` in the color of the state word of a JSON view (a state that is none of the live ones
/// is grey).
pub(crate) fn state_dot(word: &str) -> Line {
    Line::new().text(word_tone(word), "●")
}

/// `● ready`, for the state word of a JSON view.
pub(crate) fn state_word_line(word: &str) -> Line {
    state_dot(word)
        .text(Tone::Plain, " ")
        .text(word_tone(word), word)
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
