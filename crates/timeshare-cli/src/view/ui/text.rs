//! What the parts of the screen share: times, state words and colors, and the helpers that
//! turn pieces of styled text into lines of the buffer. Colors are the named ANSI ones, so
//! the theme of the terminal decides how they look.

use crate::view::ansi::Piece;
use crate::view::log_pane::wrap;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::time::Duration;
use timeshare_app::usecases::events::{clock_text, reason_text};
use timeshare_app::usecases::project_view::{InstanceRow, ProjectView, Relation, TimeLeft};
use timeshare_domain::instance::InstanceState;
use timeshare_domain::time::{Timestamp, duration_text};

/// A time span for people: `42s`, `5m`, `1h 12m`. It is [`duration_text`] with seconds.
pub fn short(d: Duration) -> String {
    if d.as_secs() < 60 {
        format!("{}s", d.as_secs())
    } else {
        duration_text(d)
    }
}

/// The time left of a session: `11h 58m left`, `hold 22m left`, `parks in 18m`.
pub fn time_left(t: TimeLeft) -> String {
    match t {
        TimeLeft::HumanExpiry(d) => format!("{} left", short(d)),
        TimeLeft::Hold(d) => format!("hold {} left", short(d)),
        TimeLeft::Park(d) => format!("parks in {}", short(d)),
    }
}

/// The time of day as the `events` command prints it: UTC.
pub fn clock(at: Timestamp) -> String {
    clock_text(at)
}

pub fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

pub fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub fn colored(color: Color) -> Style {
    Style::new().fg(color)
}

/// Yellow starting or restarting, green ready, red crashed, grey stopping, stopped or gone.
pub fn state_color(state: InstanceState, gone: bool) -> Color {
    if gone {
        return Color::DarkGray;
    }
    match state {
        InstanceState::Starting | InstanceState::Restarting => Color::Yellow,
        InstanceState::Ready => Color::Green,
        InstanceState::Crashed => Color::Red,
        InstanceState::Stopping { .. } | InstanceState::Stopped { .. } => Color::DarkGray,
    }
}

/// The word for a state: `ready`, `crashed (exit 1)`, `stopped (linger ended)`.
pub fn state_word(state: InstanceState, exit_code: Option<i32>) -> String {
    match state {
        InstanceState::Crashed => exit_code.map_or_else(
            || "crashed".to_owned(),
            |code| format!("crashed (exit {code})"),
        ),
        InstanceState::Stopped { reason } => format!("stopped ({})", reason_text(reason)),
        InstanceState::Starting
        | InstanceState::Ready
        | InstanceState::Restarting
        | InstanceState::Stopping { .. } => state.as_str().to_owned(),
    }
}

/// `◆` you started it and hold it, `◇` you joined it, `○` view only.
pub const fn mark(relation: Relation) -> &'static str {
    match relation {
        Relation::Started => "◆",
        Relation::Joined => "◇",
        Relation::ViewOnly => "○",
    }
}

/// The style of the mark and the name of an instance: the color of its state, and dim for
/// a view-only one.
pub fn instance_style(row: &InstanceRow, gone: bool) -> Style {
    let style = colored(state_color(row.instance.state, gone));
    if row.relation == Relation::ViewOnly {
        style.add_modifier(Modifier::DIM)
    } else {
        style
    }
}

/// The label of the session that is the caller, when the view has it.
pub fn caller_label(view: &ProjectView) -> Option<&str> {
    let session = view
        .worktrees
        .iter()
        .flat_map(|w| &w.sessions)
        .find(|s| s.is_caller)
        .map(|s| s.label.as_str());
    session.or_else(|| {
        view.worktrees
            .iter()
            .flat_map(|w| &w.instances)
            .flat_map(|i| &i.holders)
            .find(|h| h.line.is_caller)
            .map(|h| h.line.label.as_str())
    })
}

/// Who started the instance: `you`, the label, or `unknown`.
pub fn started_by(view: &ProjectView, row: &InstanceRow) -> String {
    if row.relation == Relation::Started {
        return "you".to_owned();
    }
    match row.started_by.as_deref() {
        Some(label) if caller_label(view) == Some(label) => "you".to_owned(),
        Some(label) => label.to_owned(),
        None => "unknown".to_owned(),
    }
}

pub fn piece(text: impl Into<String>, style: Style) -> Piece {
    Piece {
        text: text.into(),
        style,
    }
}

pub fn plain(text: impl Into<String>) -> Piece {
    piece(text, Style::default())
}

pub fn line_of(pieces: Vec<Piece>) -> Line<'static> {
    Line::from(
        pieces
            .into_iter()
            .map(|p| Span::styled(p.text, p.style))
            .collect::<Vec<_>>(),
    )
}

/// The columns that `pieces` take.
pub fn cells(pieces: &[Piece]) -> usize {
    pieces
        .iter()
        .map(|p| Span::raw(p.text.as_str()).width())
        .sum()
}

/// `rest` cut to `width` columns, with `prefix` before the first row and as many spaces
/// before the others.
pub fn hanging(prefix: &[Piece], rest: &[Piece], width: u16) -> Vec<Line<'static>> {
    let indent = cells(prefix);
    let inner = u16::try_from(usize::from(width).saturating_sub(indent)).unwrap_or(0);
    let mut lines = Vec::new();
    for (n, row) in wrap(rest, inner.max(1)).into_iter().enumerate() {
        let mut pieces = if n == 0 {
            prefix.to_vec()
        } else {
            vec![plain(" ".repeat(indent))]
        };
        pieces.extend(row);
        lines.push(line_of(pieces));
    }
    lines
}

/// A text cut into rows of `width` columns, one `Line` each. `\n` starts a new row.
pub fn wrapped(text: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for part in text.split('\n') {
        for row in wrap(&[piece(part, style)], width.max(1)) {
            lines.push(line_of(row));
        }
    }
    lines
}

/// Draws `lines` from the top of `area`, as many as fit.
pub fn put(buf: &mut Buffer, area: Rect, lines: &[Line<'_>]) {
    let area = buf.area.intersection(area);
    for (dy, line) in (0..area.height).zip(lines) {
        buf.set_line(area.x, area.y + dy, line, area.width);
    }
}

/// `text` right-aligned in the last row of `area`, when it fits.
pub fn put_right(buf: &mut Buffer, area: Rect, line: &Line<'_>) {
    let area = buf.area.intersection(area);
    let Ok(width) = u16::try_from(line.width()) else {
        return;
    };
    if area.height == 0 || width > area.width {
        return;
    }
    buf.set_line(area.right() - width, area.y, line, width);
}

#[cfg(test)]
mod tests;
