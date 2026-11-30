//! The tab of one process: the output (with the failure text of a dev run above it), and the
//! info panel at the right (110 columns and more) or at the bottom.

use crate::view::ansi::Piece;
use crate::view::model::Model;
use crate::view::tabs::Tab;
use crate::view::ui::SIDE_PANEL_MIN;
use crate::view::ui::log;
use crate::view::ui::text::{
    self, colored, dim, hanging, line_of, piece, plain, put, short, started_by, state_color,
    state_word, wrapped,
};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use std::path::Path;
use timeshare_app::usecases::project_view::{
    HolderRow, InstanceRow, ProjectView, Relation, RunState,
};
use timeshare_domain::dev_run::{DevRunFailure, DevRunStep};
use timeshare_domain::ids::ServiceName;
use timeshare_domain::instance::InstanceState;
use timeshare_domain::session::Liveness;

/// The width of the side panel with its rule.
const SIDE_WIDTH: u16 = 38;
/// The most rows of the bottom panel, without its rule.
const BOTTOM_ROWS: u16 = 6;
/// The screen height from which the bottom panel has all its rows.
const FULL_PANEL_HEIGHT: u16 = 12;
/// The body height from which the panel shrinks to one row: its rule, its row and a row of
/// log. A screen of 7 rows has it; below 6 rows there is no body for it.
const ONE_ROW_BODY: u16 = 3;
/// The width of the labels in the side panel.
const LABEL: usize = 13;
/// The width of the labels in the bottom panel.
const BOTTOM_LABEL: usize = 11;

/// Where the panel of the tab is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    None,
    /// At the right, with its rule in the first column.
    Side(Rect),
    /// At the bottom, with its rule in the first row, and the rows below the rule.
    Bottom {
        area: Rect,
        rows: u16,
    },
}

/// The parts of the body of a process tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Areas {
    pub failure: Rect,
    pub log: Rect,
    pub panel: Panel,
}

/// The parts of `body` for a tab of a screen `screen_height` rows high. The panel is only
/// for a tab with an instance; the failure text takes up to half of the log area.
pub fn areas(
    body: Rect,
    screen_height: u16,
    has_instance: bool,
    failure: Option<&DevRunFailure>,
) -> Areas {
    let (panel, rest) = split_panel(body, screen_height, has_instance);
    let rows = failure.map_or(0, |f| {
        let wanted = failure_lines(f, rest.width).len();
        u16::try_from(wanted)
            .unwrap_or(u16::MAX)
            .min(rest.height / 2)
    });
    Areas {
        failure: Rect::new(rest.x, rest.y, rest.width, rows),
        log: Rect::new(rest.x, rest.y + rows, rest.width, rest.height - rows),
        panel,
    }
}

fn split_panel(body: Rect, screen_height: u16, has_instance: bool) -> (Panel, Rect) {
    if !has_instance || body.area() == 0 {
        return (Panel::None, body);
    }
    if body.width >= SIDE_PANEL_MIN {
        let panel = Rect::new(body.right() - SIDE_WIDTH, body.y, SIDE_WIDTH, body.height);
        let rest = Rect::new(body.x, body.y, body.width - SIDE_WIDTH, body.height);
        return (Panel::Side(panel), rest);
    }
    let rows = if screen_height >= FULL_PANEL_HEIGHT {
        BOTTOM_ROWS.min(body.height.saturating_sub(2) / 2)
    } else {
        u16::from(body.height >= ONE_ROW_BODY)
    };
    if rows == 0 {
        return (Panel::None, body);
    }
    let area = Rect::new(body.x, body.bottom() - (rows + 1), body.width, rows + 1);
    let rest = Rect::new(body.x, body.y, body.width, body.height - (rows + 1));
    (Panel::Bottom { area, rows }, rest)
}

/// The text of a failed dev run: the message, the full text when it says more, and the
/// commands that help.
pub fn failure_lines(failure: &DevRunFailure, width: u16) -> Vec<Line<'static>> {
    let mut lines = wrapped(
        &failure.message,
        colored(Color::Red).add_modifier(Modifier::BOLD),
        width,
    );
    if failure.text != failure.message {
        lines.extend(wrapped(&failure.text, Style::default(), width));
    }
    for command in &failure.hint_commands {
        lines.extend(wrapped(&format!("  {command}"), dim(), width));
    }
    lines
}

/// The tab at `body`: the screen is `screen_height` rows high.
pub fn draw(frame: &mut Frame<'_>, body: Rect, screen_height: u16, model: &Model) {
    let index = model.selected();
    let Some(tab) = model.tabs().get(index) else {
        return;
    };
    let row = model.tabs().row(index);
    let failure = model.failure_of(index);
    let a = areas(body, screen_height, row.is_some(), failure);
    let buf = frame.buffer_mut();
    if let Some(failure) = failure {
        put(buf, a.failure, &failure_lines(failure, a.failure.width));
    }
    if row.is_none() {
        put(buf, a.log, &placeholder(model, tab));
    } else if let Some(pane) = model.pane() {
        log::draw(buf, a.log, pane);
    }
    let (Some(row), Some(view)) = (row, model.view()) else {
        return;
    };
    let shown = Shown { view, tab, row };
    match a.panel {
        Panel::None => {}
        Panel::Side(area) => side_panel(buf, area, &shown),
        Panel::Bottom { area, rows } => bottom_panel(buf, area, rows, &shown),
    }
}

/// The instance of a tab with what the panel needs to say about it.
struct Shown<'a> {
    view: &'a ProjectView,
    tab: &'a Tab,
    row: &'a InstanceRow,
}

/// What a tab with no instance says in the log area.
fn placeholder(model: &Model, tab: &Tab) -> Vec<Line<'static>> {
    let (Some(view), Some(service)) = (model.view(), tab.service.as_ref()) else {
        return Vec::new();
    };
    let run = view
        .runs
        .iter()
        .rev()
        .find(|r| r.record.checkout == view.here && r.record.covers(service));
    let name = &tab.name;
    let Some(run) = run.filter(|r| r.state == RunState::Running) else {
        return wrapped(
            &format!("{name} has no instance yet."),
            dim(),
            model.size().0,
        );
    };
    let text = match run.record.latest().get(service) {
        Some(DevRunStep::Planned { waits_for }) if !waits_for.is_empty() => format!(
            "Waiting for {} to be ready. Output shows here when {name} starts.",
            names(waits_for)
        ),
        _ => format!("Starting {name}. Output shows here once it runs."),
    };
    wrapped(&text, dim(), model.size().0)
}

/// `api`, `api and db`, `a, b and c`.
fn names(list: &[ServiceName]) -> String {
    let words: Vec<&str> = list.iter().map(|s| s.0.as_str()).collect();
    match words.split_last() {
        None => String::new(),
        Some((only, [])) => (*only).to_owned(),
        Some((end, head)) => format!("{} and {end}", head.join(", ")),
    }
}

/// The path of a checkout: `primary checkout`, the path below the primary one, or the
/// absolute path.
pub fn checkout_text(view: &ProjectView, root: &Path, is_primary: bool) -> String {
    if is_primary {
        return "primary checkout".to_owned();
    }
    let primary = view
        .worktrees
        .iter()
        .find(|w| w.is_primary)
        .map(|w| w.root.as_path());
    primary
        .and_then(|p| root.strip_prefix(p).ok())
        .filter(|rel| !rel.as_os_str().is_empty())
        .map_or_else(
            || root.display().to_string(),
            |rel| rel.display().to_string(),
        )
}

fn relation_text(relation: Relation) -> Vec<Piece> {
    let words = match relation {
        Relation::Started => " you started it",
        Relation::Joined => " you joined",
        Relation::ViewOnly => " view only",
    };
    vec![plain(text::mark(relation)), plain(words)]
}

fn state_pieces(tab: &Tab, row: &InstanceRow) -> Vec<Piece> {
    let state = row.instance.state;
    let color = colored(state_color(state, tab.gone));
    let mut out = vec![piece(state_word(state, row.instance.exit_code), color)];
    if tab.gone {
        out.push(piece(" · gone", dim()));
    }
    out
}

/// The fields of the side panel, in order.
fn fields(shown: &Shown<'_>) -> Vec<(&'static str, Vec<Piece>)> {
    let Shown { view, tab, row } = *shown;
    let inst = &row.instance;
    let mut out = vec![
        ("state", state_pieces(tab, row)),
        ("you", relation_text(row.relation)),
        ("url", vec![plain(inst.url.clone())]),
        (
            "branch",
            vec![plain(inst.branch.clone().unwrap_or_else(|| "none".into()))],
        ),
        (
            "checkout",
            vec![plain(checkout_text(
                view,
                &inst.key.checkout,
                inst.is_primary,
            ))],
        ),
        ("started by", vec![plain(started_by(view, row))]),
        ("uptime", vec![plain(short(row.uptime))]),
    ];
    out.push(match row.linger_left {
        Some(left) => ("linger", vec![plain(format!("ends in {}", short(left)))]),
        None => (
            "linger",
            vec![plain(format!("{} after last holder", short(inst.linger)))],
        ),
    });
    if !inst.capabilities.is_empty() {
        let caps: Vec<String> = inst
            .capabilities
            .iter()
            .map(|(name, grant)| {
                if grant.on {
                    name.0.clone()
                } else {
                    format!("{} (off)", name.0)
                }
            })
            .collect();
        out.push(("capabilities", vec![plain(caps.join(", "))]));
    }
    if let (InstanceState::Crashed, Some(code)) = (inst.state, inst.exit_code) {
        out.push(("exit code", vec![plain(code.to_string())]));
    }
    out
}

fn side_panel(buf: &mut Buffer, area: Rect, shown: &Shown<'_>) {
    let row = shown.row;
    let area = buf.area.intersection(area);
    for y in area.top()..area.bottom() {
        buf.set_string(area.x, y, "│", dim());
    }
    let inner = Rect::new(
        area.x + 2,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (label, value) in fields(shown) {
        let prefix = vec![piece(format!("{label:<LABEL$}"), dim())];
        lines.extend(hanging(&prefix, &value, inner.width));
    }
    lines.push(Line::default());
    lines.push(line_of(vec![piece("holders", dim())]));
    if row.holders.is_empty() {
        lines.push(line_of(vec![piece("nobody", dim())]));
    }
    for holder in &row.holders {
        lines.extend(holder_lines(holder, inner.width));
    }
    put(buf, inner, &lines);
}

/// A holder: the label (the caller's in blue), the liveness and the time left; then the
/// note and the mismatch, each on a dim line of its own.
fn holder_lines(holder: &HolderRow, width: u16) -> Vec<Line<'static>> {
    let line = &holder.line;
    let label = if line.is_caller {
        piece(line.label.clone(), colored(Color::Blue))
    } else {
        plain(line.label.clone())
    };
    let mut status = vec![plain(liveness_word(line.liveness))];
    if let Some(left) = holder.time_left {
        status.push(plain(format!(" · {}", text::time_left(left))));
    }
    let mut lines = hanging(&[label, plain("  ")], &status, width);
    if let Some(note) = &line.note {
        lines.extend(wrapped(&format!("  \"{note}\""), dim(), width));
    }
    if let Some(names) = line.mismatch.as_ref().filter(|m| !m.is_empty()) {
        lines.extend(wrapped(
            &format!("  differs: {}", names.join(", ")),
            dim(),
            width,
        ));
    }
    lines
}

fn liveness_word(liveness: Liveness) -> &'static str {
    liveness.as_str()
}

/// The bottom panel: two columns of fields, then the holders.
fn bottom_panel(buf: &mut Buffer, area: Rect, rows: u16, shown: &Shown<'_>) {
    let Shown { view, tab, row } = *shown;
    let area = buf.area.intersection(area);
    if area.height == 0 {
        return;
    }
    buf.set_string(area.x, area.y, "─".repeat(usize::from(area.width)), dim());
    let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    let inst = &row.instance;
    if rows == 1 {
        let line = line_of(
            [
                vec![piece("state ", dim())],
                state_pieces(tab, row),
                vec![piece("  url ", dim()), plain(inst.url.clone())],
            ]
            .concat(),
        );
        put(buf, content, &[line]);
        return;
    }
    let pairs: [[(&str, Vec<Piece>); 2]; 3] = [
        [
            ("state", state_pieces(tab, row)),
            ("url", vec![plain(inst.url.clone())]),
        ],
        [
            ("you", relation_text(row.relation)),
            (
                "branch",
                vec![plain(inst.branch.clone().unwrap_or_else(|| "none".into()))],
            ),
        ],
        [
            ("started by", vec![plain(started_by(view, row))]),
            ("uptime", vec![plain(short(row.uptime))]),
        ],
    ];
    let field_rows = (rows - 1).min(3);
    let half = content.width / 2;
    let mut lines = Vec::new();
    for (n, pair) in pairs.into_iter().enumerate().take(usize::from(field_rows)) {
        let y = content.y + u16::try_from(n).unwrap_or(0);
        for (col, (label, value)) in pair.into_iter().enumerate() {
            let x = content.x + if col == 0 { 0 } else { half };
            let width = if col == 0 { half } else { content.width - half };
            let mut pieces = vec![piece(format!("{label:<BOTTOM_LABEL$}"), dim())];
            pieces.extend(value);
            buf.set_line(x, y, &line_of(pieces), width);
        }
    }
    lines.extend(bottom_holders(row, usize::from(rows - field_rows)));
    let below = Rect::new(
        content.x,
        content.y + field_rows,
        content.width,
        content.height.saturating_sub(field_rows),
    );
    put(buf, below, &lines);
}

/// The holders in `rows` rows: one each, with `+N more` when they do not fit, or all in one
/// row when there is only one.
fn bottom_holders(row: &InstanceRow, rows: usize) -> Vec<Line<'static>> {
    let label = |first: bool| {
        if first {
            piece(format!("{:<BOTTOM_LABEL$}", "holders"), dim())
        } else {
            plain(" ".repeat(BOTTOM_LABEL))
        }
    };
    let entry = |h: &HolderRow| -> Vec<Piece> {
        let mut out = vec![if h.line.is_caller {
            piece(h.line.label.clone(), colored(Color::Blue))
        } else {
            plain(h.line.label.clone())
        }];
        out.push(plain(format!(" {}", liveness_word(h.line.liveness))));
        if let Some(left) = h.time_left {
            out.push(plain(format!(" · {}", text::time_left(left))));
        }
        out
    };
    if row.holders.is_empty() {
        return vec![line_of(vec![label(true), piece("nobody", dim())])];
    }
    if row.holders.len() <= rows {
        return row
            .holders
            .iter()
            .enumerate()
            .map(|(n, h)| line_of([vec![label(n == 0)], entry(h)].concat()))
            .collect();
    }
    if rows == 1 {
        let mut pieces = vec![label(true)];
        for (n, h) in row.holders.iter().enumerate() {
            if n > 0 {
                pieces.push(piece("  ·  ", dim()));
            }
            pieces.extend(entry(h));
        }
        return vec![line_of(pieces)];
    }
    let shown = rows - 1;
    let mut lines: Vec<Line<'static>> = row
        .holders
        .iter()
        .take(shown)
        .enumerate()
        .map(|(n, h)| line_of([vec![label(n == 0)], entry(h)].concat()))
        .collect();
    let more = row.holders.len() - shown;
    lines.push(line_of(vec![
        label(false),
        piece(format!("+{more} more"), dim()),
    ]));
    lines
}

#[cfg(test)]
mod tests;
