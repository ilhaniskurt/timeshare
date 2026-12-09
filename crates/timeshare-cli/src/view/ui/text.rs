//! What the parts of the screen share: times, state words and colors, and the helpers that
//! turn pieces of styled text into lines of the buffer. Colors are the named ANSI ones, so
//! the theme of the terminal decides how they look. Every text that comes from outside
//! (labels, notes, messages, paths) goes through [`piece`], which turns newlines and other
//! control characters into spaces.

use crate::view::ansi::Piece;
use crate::view::log_pane::{wrap, wrap_hanging};
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::time::Duration;
use timeshare_app::usecases::events::reason_text;
use timeshare_app::usecases::project_view::{InstanceRow, ProjectView, Relation, TimeLeft};
use timeshare_domain::instance::{Hold, Instance, InstanceState};
use timeshare_domain::start_order::waiting_word;
use timeshare_domain::time::duration_text;

/// The room that the rest of a line needs after its prefix; with less, the prefix and the
/// rest wrap together.
const MIN_REST: usize = 10;
/// The indent of the rows after the first when the prefix is that long.
const SMALL_INDENT: usize = 2;

/// A time span for people: `42s`, `5m`, `1h 12m`. It is [`duration_text`] with seconds.
pub(crate) fn short(d: Duration) -> String {
    if d.as_secs() < 60 {
        format!("{}s", d.as_secs())
    } else {
        duration_text(d)
    }
}

/// The time left of a session: `11h 58m left`, `hold 22m left`, `parks in 18m`.
pub(crate) fn time_left(t: TimeLeft) -> String {
    match t {
        TimeLeft::HumanExpiry(d) => format!("{} left", short(d)),
        TimeLeft::Hold(d) => format!("hold {} left", short(d)),
        TimeLeft::Park(d) => format!("parks in {}", short(d)),
    }
}

/// The time left of a session in a table that says `time left` in its header: `11h 58m`,
/// `hold 22m`, `parks 18m`.
pub(crate) fn time_cell(t: TimeLeft) -> String {
    match t {
        TimeLeft::HumanExpiry(d) => short(d),
        TimeLeft::Hold(d) => format!("hold {}", short(d)),
        TimeLeft::Park(d) => format!("parks {}", short(d)),
    }
}

/// How long ago: `3m ago`.
pub(crate) fn ago(d: Duration) -> String {
    format!("{} ago", short(d))
}

/// The columns of `s` as ratatui draws it: by clusters of characters, not by characters.
pub(crate) fn width(s: &str) -> usize {
    Span::raw(s)
        .styled_graphemes(Style::default())
        .map(|g| usize::from(g.symbol.cell_width()))
        .sum()
}

/// `s` with spaces up to `cells` columns; a longer `s` stays as it is.
pub(crate) fn pad(s: &str, cells: usize) -> String {
    format!("{s}{}", " ".repeat(cells.saturating_sub(width(s))))
}

/// `s` with each control character, a newline and an escape too, turned into a space.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The end of `s` that fits in `cells` columns.
pub(crate) fn tail(s: &str, cells: usize) -> String {
    let span = Span::raw(s);
    let clusters: Vec<&str> = span
        .styled_graphemes(Style::default())
        .map(|g| g.symbol)
        .collect();
    let mut used = 0;
    let mut start = clusters.len();
    while start > 0 {
        let w = usize::from(clusters[start - 1].cell_width());
        if used + w > cells {
            break;
        }
        used += w;
        start -= 1;
    }
    clusters[start..].concat()
}

/// Yellow starting or restarting, green ready, red crashed, grey stopping, stopped or gone.
pub(crate) fn state_color(state: InstanceState, gone: bool) -> Color {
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

/// The word for the state of `inst`: `ready`, `crashed (exit 1)`, `stopped (linger ended)`,
/// `starting (waiting for api)` for an instance that is held.
pub(crate) fn state_word(inst: &Instance) -> String {
    match inst.state {
        InstanceState::Crashed => inst.exit_code.map_or_else(
            || "crashed".to_owned(),
            |code| format!("crashed (exit {code})"),
        ),
        InstanceState::Stopped { reason } => format!("stopped ({})", reason_text(reason)),
        InstanceState::Starting | InstanceState::Restarting => {
            let waits_for: Vec<String> = inst
                .hold
                .as_ref()
                .map_or_default(Hold::services)
                .into_iter()
                .map(|s| s.0)
                .collect();
            waiting_word(inst.state.as_str(), &waits_for)
        }
        InstanceState::Ready | InstanceState::Stopping { .. } => inst.state.as_str().to_owned(),
    }
}

/// `◆` you started it and hold it, `◇` you joined it, `○` view only.
pub(crate) const fn mark(relation: Relation) -> &'static str {
    match relation {
        Relation::Started => "◆",
        Relation::Joined => "◇",
        Relation::ViewOnly => "○",
    }
}

pub(crate) fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

pub(crate) fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub(crate) fn colored(color: Color) -> Style {
    Style::new().fg(color)
}

/// The style of the mark of an instance: the color of its state.
pub(crate) fn instance_style(row: &InstanceRow, gone: bool) -> Style {
    colored(state_color(row.instance.state, gone))
}

/// The label of the session that is the caller, when the view has it.
pub(crate) fn caller_label(view: &ProjectView) -> Option<&str> {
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
pub(crate) fn started_by(view: &ProjectView, row: &InstanceRow) -> String {
    if row.relation == Relation::Started {
        return "you".to_owned();
    }
    match row.started_by.as_deref() {
        Some(label) if caller_label(view) == Some(label) => "you".to_owned(),
        Some(label) => label.to_owned(),
        None => "unknown".to_owned(),
    }
}

/// What an instance without a holder says: `no holders`, and when it stops.
pub(crate) fn no_holders(row: &InstanceRow) -> String {
    row.linger_left.map_or_else(
        || "no holders".to_owned(),
        |left| format!("no holders · stops in {}", short(left)),
    )
}

pub(crate) fn piece(text: impl Into<String>, style: Style) -> Piece {
    Piece {
        text: clean(&text.into()),
        style,
    }
}

pub(crate) fn plain(text: impl Into<String>) -> Piece {
    piece(text, Style::default())
}

/// The label of a session: blue for the caller.
pub(crate) fn label_piece(label: &str, is_caller: bool) -> Piece {
    if is_caller {
        piece(label, colored(Color::Blue))
    } else {
        plain(label)
    }
}

pub(crate) fn line_of(pieces: Vec<Piece>) -> Line<'static> {
    Line::from(
        pieces
            .into_iter()
            .map(|p| Span::styled(p.text, p.style))
            .collect::<Vec<_>>(),
    )
}

/// The columns that `pieces` take.
pub(crate) fn cells(pieces: &[Piece]) -> usize {
    pieces.iter().map(|p| width(&p.text)).sum()
}

/// `pieces` in one line of at most `limit` columns; a longer text is cut and ends with `…`.
pub(crate) fn clip(pieces: Vec<Piece>, limit: u16) -> Line<'static> {
    let limit = usize::from(limit);
    if cells(&pieces) <= limit {
        return line_of(pieces);
    }
    let mut kept: Vec<Piece> = Vec::new();
    let mut used = 0;
    let mut last_style = Style::default();
    'pieces: for p in &pieces {
        for g in Span::raw(p.text.as_str()).styled_graphemes(Style::default()) {
            let w = usize::from(g.symbol.cell_width());
            if used + w + 1 > limit {
                break 'pieces;
            }
            used += w;
            last_style = p.style;
            match kept.last_mut() {
                Some(l) if l.style == p.style => l.text.push_str(g.symbol),
                _ => kept.push(Piece {
                    text: g.symbol.to_owned(),
                    style: p.style,
                }),
            }
        }
    }
    if limit > 0 {
        kept.push(Piece {
            text: "…".to_owned(),
            style: last_style,
        });
    }
    line_of(kept)
}

/// `line` clipped to `limit` columns, as [`clip`] does.
pub(crate) fn clip_line(line: Line<'static>, limit: u16) -> Line<'static> {
    if line.width() <= usize::from(limit) {
        return line;
    }
    let pieces = line
        .spans
        .into_iter()
        .map(|s| Piece {
            text: s.content.into_owned(),
            style: s.style,
        })
        .collect();
    clip(pieces, limit)
}

/// `rest` in rows of `limit` columns after `prefix`, broken at blanks (a word longer than a
/// row is cut inside); the later rows start with as many spaces as the prefix is wide. When the
/// prefix leaves less than ten columns, the prefix and the rest wrap together, cut hard at the
/// column and not at blanks, and the later rows have a small indent.
pub(crate) fn hanging(prefix: &[Piece], rest: &[Piece], limit: u16) -> Vec<Line<'static>> {
    let indent = cells(prefix);
    let limit_cells = usize::from(limit);
    if limit_cells < indent + MIN_REST {
        let all: Vec<Piece> = prefix.iter().chain(rest).cloned().collect();
        let next = u16::try_from(limit_cells.saturating_sub(SMALL_INDENT)).unwrap_or(0);
        return wrap_hanging(&all, limit, next)
            .into_iter()
            .enumerate()
            .map(|(n, row)| {
                if n == 0 {
                    line_of(row)
                } else {
                    line_of([vec![plain(" ".repeat(SMALL_INDENT))], row].concat())
                }
            })
            .collect();
    }
    let inner = u16::try_from(limit_cells - indent).unwrap_or(0);
    wrap_words(rest, inner, inner)
        .into_iter()
        .enumerate()
        .map(|(n, row)| {
            let head = if n == 0 {
                prefix.to_vec()
            } else {
                vec![plain(" ".repeat(indent))]
            };
            line_of([head, row].concat())
        })
        .collect()
}

/// `rest` in rows of `first` columns for the first row and `next` for the others, broken at
/// blanks; a word that is longer than a row is cut inside. A row that continues the text has
/// no blank at its start.
pub(crate) fn wrap_words(rest: &[Piece], first: u16, next: u16) -> Vec<Vec<Piece>> {
    let (first, next) = (usize::from(first).max(1), usize::from(next).max(1));
    let clusters: Vec<(String, Style, usize)> = rest
        .iter()
        .flat_map(|p| {
            Span::raw(p.text.as_str())
                .styled_graphemes(Style::default())
                .map(|g| {
                    (
                        g.symbol.to_owned(),
                        p.style,
                        usize::from(g.symbol.cell_width()),
                    )
                })
                .collect::<Vec<_>>()
        })
        .filter(|(_, _, w)| *w > 0)
        .collect();
    let mut rows: Vec<Vec<Piece>> = vec![Vec::new()];
    let mut column = 0;
    let mut at = 0;
    let mut broken = false;
    while at < clusters.len() {
        let width = if rows.len() == 1 { first } else { next };
        let blank = clusters[at].0 == " ";
        let run = clusters[at..]
            .iter()
            .take_while(|c| (c.0 == " ") == blank)
            .count();
        let word = &clusters[at..at + run];
        at += run;
        let word_width: usize = word.iter().map(|c| c.2).sum();
        if blank {
            // A blank run never makes a row: it is dropped where it does not fit or where a
            // row continues, and then still ends the word before it.
            if column + word_width > width {
                broken = column > 0;
            } else if column > 0 || rows.len() == 1 {
                push_word(&mut rows, word, &mut column, (first, next));
            }
            continue;
        }
        if column > 0 && (broken || column + word_width > width) {
            next_row(&mut rows, &mut column);
        }
        broken = false;
        push_word(&mut rows, word, &mut column, (first, next));
    }
    rows
}

/// Puts the clusters of `word` in the last row, cutting inside when they do not fit.
fn push_word(
    rows: &mut Vec<Vec<Piece>>,
    word: &[(String, Style, usize)],
    column: &mut usize,
    (first, next): (usize, usize),
) {
    for (symbol, style, w) in word {
        let width = if rows.len() == 1 { first } else { next };
        if *column > 0 && *column + w > width {
            next_row(rows, column);
        }
        if let Some(row) = rows.last_mut() {
            match row.last_mut() {
                Some(last) if last.style == *style => last.text.push_str(symbol),
                _ => row.push(Piece {
                    text: symbol.clone(),
                    style: *style,
                }),
            }
        }
        *column += w;
    }
}

/// Ends the last row, without its trailing blanks, and starts the next one; a row that is
/// empty after that is reused.
fn next_row(rows: &mut Vec<Vec<Piece>>, column: &mut usize) {
    if let Some(row) = rows.last_mut() {
        end_trim(row);
        if !row.is_empty() {
            rows.push(Vec::new());
        }
    }
    *column = 0;
}

/// `row` without the blanks at its end.
fn end_trim(row: &mut Vec<Piece>) {
    while let Some(last) = row.last_mut() {
        last.text.truncate(last.text.trim_end().len());
        if !last.text.is_empty() {
            break;
        }
        row.pop();
    }
}

/// A text cut into rows of `limit` columns, one `Line` each. Newlines are spaces.
pub(crate) fn wrapped(text: &str, style: Style, limit: u16) -> Vec<Line<'static>> {
    wrap(&[piece(text, style)], limit.max(1))
        .into_iter()
        .map(line_of)
        .collect()
}

/// Draws `lines` from the top of `area`, as many as fit.
pub(crate) fn put(buf: &mut Buffer, area: Rect, lines: &[Line<'_>]) {
    let area = buf.area.intersection(area);
    for (dy, line) in (0..area.height).zip(lines) {
        buf.set_line(area.x, area.y + dy, line, area.width);
    }
}

/// `line` at the right end of the first row of `area`, when it fits.
pub(crate) fn put_right(buf: &mut Buffer, area: Rect, line: &Line<'_>) {
    let area = buf.area.intersection(area);
    let Ok(cols) = u16::try_from(line.width()) else {
        return;
    };
    if area.height == 0 || cols > area.width {
        return;
    }
    buf.set_line(area.right() - cols, area.y, line, cols);
}

#[cfg(test)]
mod tests;
