//! The tab of one process: the output (with the failure text of a dev run above it), and the
//! info panel at the right (110 columns and more) or at the bottom.

use crate::commands::up::recorded_headline;
use crate::view::ansi::Piece;
use crate::view::model::{Model, newest_run};
use crate::view::tabs::Tab;
use crate::view::ui::log;
use crate::view::ui::text::{
    self, cells, clip, colored, dim, hanging, label_piece, line_of, no_holders, pad, piece, plain,
    put, short, started_by, state_color, state_word, width, wrapped,
};
use crate::view::ui::{GUTTER, SIDE_PANEL_MIN};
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
use timeshare_domain::instance::{InstanceState, StopReason};

/// The width of the side panel with its rule.
const SIDE_WIDTH: u16 = 38;
/// The most rows of the bottom panel, without its rule.
const BOTTOM_ROWS: u16 = 6;
/// The most rows of the bottom panel that fields have; the rest are for the holders.
const BOTTOM_FIELD_ROWS: u16 = 3;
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
pub(crate) enum Panel {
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
pub(crate) struct Areas {
    pub(crate) failure: Rect,
    pub(crate) log: Rect,
    pub(crate) panel: Panel,
}

/// The parts of `body` for a tab of a screen `screen_height` rows high. The panel is only
/// for a tab with an instance. The failure text takes up to half of the log area when a log
/// follows it, and the whole area when the tab has no instance.
pub(crate) fn areas(
    body: Rect,
    screen_height: u16,
    has_instance: bool,
    failure: Option<&DevRunFailure>,
) -> Areas {
    let (panel, rest) = split_panel(body, screen_height, has_instance);
    let rest = indented(rest);
    let rows = failure.map_or(0, |f| {
        let cap = if has_instance {
            rest.height / 2
        } else {
            rest.height
        };
        let lines = failure_lines(f, rest.width, usize::from(cap), has_instance);
        u16::try_from(lines.len()).unwrap_or(u16::MAX)
    });
    Areas {
        failure: Rect::new(rest.x, rest.y, rest.width, rows),
        log: Rect::new(rest.x, rest.y + rows, rest.width, rest.height - rows),
        panel,
    }
}

/// `area` without the gutter at its left.
fn indented(area: Rect) -> Rect {
    let gutter = GUTTER.min(area.width);
    Rect::new(area.x + gutter, area.y, area.width - gutter, area.height)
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

/// The detail lines of the text of a failure: what `up` printed after the message, without
/// the `try:` lines (the hints are listed once) and, when the log shows below, without the
/// log tail.
fn detail_lines(failure: &DevRunFailure, with_log: bool) -> Vec<String> {
    // The text starts with the message (which can have several lines), and `up` puts
    // `timeshare: ` before it; a failure that the app wrote itself has no prefix.
    let message = recorded_headline(failure);
    let head = format!("timeshare: {message}");
    let body = failure
        .text
        .strip_prefix(&head)
        .or_else(|| failure.text.strip_prefix(message))
        .unwrap_or(&failure.text);
    let mut out = Vec::new();
    for line in body.lines() {
        if line.starts_with("  try: ") {
            continue;
        }
        if with_log && line == "  log:" {
            break;
        }
        if !line.trim().is_empty() {
            out.push(line.to_owned());
        }
    }
    out
}

/// The text of a failed dev run: the message, the detail, and the hint commands once. At
/// most `cap` rows. When something is left out, the block ends with `…`: the message and the
/// hints are kept as far as the rows go, and the detail gives way first.
pub(crate) fn failure_lines(
    failure: &DevRunFailure,
    limit: u16,
    cap: usize,
    with_log: bool,
) -> Vec<Line<'static>> {
    let red = colored(Color::Red).add_modifier(Modifier::BOLD);
    let message = wrapped(recorded_headline(failure), red, limit);
    let detail: Vec<Line<'static>> = detail_lines(failure, with_log)
        .iter()
        .flat_map(|line| wrapped(line, Style::default(), limit))
        .collect();
    let hints: Vec<Line<'static>> = failure
        .hint_commands
        .iter()
        .flat_map(|command| wrapped(&format!("  {command}"), dim(), limit))
        .collect();
    if message.len() + detail.len() + hints.len() <= cap {
        return [message, detail, hints].concat();
    }
    // One row for the sign, when there are two; else the last row ends with it.
    let own_row = cap >= 2;
    let budget = if own_row { cap - 1 } else { cap };
    let keep_message = message.len().min(budget);
    let keep_hints = hints.len().min(budget - keep_message);
    let keep_detail = (budget - keep_message - keep_hints).min(detail.len());
    let mut out: Vec<Line<'static>> = message.into_iter().take(keep_message).collect();
    out.extend(detail.into_iter().take(keep_detail));
    out.extend(hints.into_iter().take(keep_hints));
    if own_row {
        out.push(line_of(vec![piece("…", dim())]));
    } else if let Some(last) = out.pop() {
        out.push(ellipsis_end(last, limit));
    }
    out
}

/// `line` with `…` at its end, inside `limit` columns.
fn ellipsis_end(line: Line<'static>, limit: u16) -> Line<'static> {
    let mut pieces: Vec<Piece> = line
        .spans
        .into_iter()
        .map(|s| Piece {
            text: s.content.into_owned(),
            style: s.style,
        })
        .collect();
    pieces.push(plain("…"));
    clip(pieces, limit)
}

/// The tab at `body`: the screen is `screen_height` rows high.
pub(crate) fn draw(frame: &mut Frame<'_>, body: Rect, screen_height: u16, model: &Model) {
    let index = model.selected();
    let Some(tab) = model.tabs().get(index) else {
        return;
    };
    let row = model.tabs().row(index);
    let failure = model.failure_of(index);
    let a = areas(body, screen_height, row.is_some(), failure);
    let buf = frame.buffer_mut();
    if let Some(failure) = failure {
        let cap = usize::from(a.failure.height);
        let lines = failure_lines(failure, a.failure.width, cap, row.is_some());
        put(buf, a.failure, &lines);
    }
    if row.is_none() {
        put(buf, a.log, &placeholder(model, tab, a.log.width));
    } else if let Some(pane) = model.pane() {
        log::draw(buf, a.log, pane);
    }
    let (Some(row), Some(view)) = (row, model.view()) else {
        return;
    };
    let after_gone;
    let row = if tab.gone {
        after_gone = gone_row(row);
        &after_gone
    } else {
        row
    };
    let shown = Shown { view, tab, row };
    match a.panel {
        Panel::None => {}
        Panel::Side(area) => side_panel(buf, area, &shown),
        Panel::Bottom { area, rows } => bottom_panel(buf, area, rows, &shown),
    }
}

/// The last row of an instance that is gone: stopped, with no holders and no countdown. The
/// row itself is from before it went.
fn gone_row(row: &InstanceRow) -> InstanceRow {
    let mut gone = row.clone();
    gone.instance.state = InstanceState::Stopped {
        reason: StopReason::Swept,
    };
    gone.holders.clear();
    gone.linger_left = None;
    gone
}

/// The instance of a tab with what the panel needs to say about it.
struct Shown<'a> {
    view: &'a ProjectView,
    tab: &'a Tab,
    row: &'a InstanceRow,
}

/// What a tab with no instance says in the log area.
fn placeholder(model: &Model, tab: &Tab, limit: u16) -> Vec<Line<'static>> {
    let (Some(view), Some(service)) = (model.view(), tab.service.as_ref()) else {
        return Vec::new();
    };
    let name = &tab.name;
    let Some(run) = newest_run(view, service).filter(|r| r.state == RunState::Running) else {
        return wrapped(&format!("{name} has no instance yet."), dim(), limit);
    };
    let text = match run.record.latest().get(service) {
        Some(DevRunStep::Planned { waits_for }) if !waits_for.is_empty() => format!(
            "Waiting for {} to be ready. Output shows here when {name} starts.",
            names(waits_for)
        ),
        _ => format!("Starting {name}. Output shows here once it runs."),
    };
    wrapped(&text, dim(), limit)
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
pub(crate) fn checkout_text(view: &ProjectView, root: &Path, is_primary: bool) -> String {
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
    if tab.gone {
        return vec![piece("stopped", color), piece(" · gone", dim())];
    }
    vec![piece(state_word(&row.instance), color)]
}

fn branch_pieces(row: &InstanceRow) -> Vec<Piece> {
    vec![plain(
        row.instance
            .branch
            .clone()
            .unwrap_or_else(|| "none".to_owned()),
    )]
}

type Field = (&'static str, Vec<Piece>);

/// The fields of the panel that both forms have.
struct Common {
    state: Field,
    you: Field,
    url: Field,
    branch: Field,
    started_by: Field,
    uptime: Field,
}

fn common(shown: &Shown<'_>) -> Common {
    let Shown { view, tab, row } = *shown;
    Common {
        state: ("state", state_pieces(tab, row)),
        you: ("you", relation_text(row.relation)),
        url: ("url", vec![plain(row.instance.url.clone())]),
        branch: ("branch", branch_pieces(row)),
        started_by: ("started by", vec![plain(started_by(view, row))]),
        uptime: ("uptime", vec![plain(short(row.uptime))]),
    }
}

/// The fields of the bottom panel, the important ones first.
fn main_fields(shown: &Shown<'_>) -> Vec<Field> {
    let c = common(shown);
    vec![c.state, c.url, c.you, c.branch, c.started_by, c.uptime]
}

/// The fields of the side panel, in order.
fn fields(shown: &Shown<'_>) -> Vec<Field> {
    let Shown { view, row, .. } = *shown;
    let inst = &row.instance;
    let c = common(shown);
    let checkout = vec![plain(checkout_text(
        view,
        &inst.key.checkout,
        inst.is_primary,
    ))];
    let linger = match row.linger_left {
        Some(left) => format!("ends in {}", short(left)),
        None => format!("{} after last holder", short(inst.linger)),
    };
    let mut out: Vec<Field> = vec![
        c.state,
        c.you,
        c.url,
        c.branch,
        ("checkout", checkout),
        c.started_by,
        c.uptime,
        ("linger", vec![plain(linger)]),
    ];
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
        let prefix = vec![piece(pad(label, LABEL), dim())];
        lines.extend(hanging(&prefix, &value, inner.width));
    }
    lines.push(Line::default());
    lines.push(line_of(vec![piece("holders", dim())]));
    if row.holders.is_empty() {
        lines.push(line_of(vec![piece(no_holders(row), dim())]));
    }
    let room = usize::from(inner.height).saturating_sub(lines.len());
    lines.extend(holder_block(&row.holders, inner.width, room));
    put(buf, inner, &lines);
}

/// The lines of the holders in `room` rows: all of them, or as many as leave one row for
/// `+N more`.
fn holder_block(holders: &[HolderRow], limit: u16, room: usize) -> Vec<Line<'static>> {
    let groups: Vec<Vec<Line<'static>>> = holders.iter().map(|h| holder_lines(h, limit)).collect();
    if groups.iter().map(Vec::len).sum::<usize>() <= room {
        return groups.concat();
    }
    let mut taken = 0;
    let mut shown = 0;
    for group in &groups {
        if taken + group.len() + 1 > room {
            break;
        }
        taken += group.len();
        shown += 1;
    }
    let mut out: Vec<Line<'static>> = groups.into_iter().take(shown).flatten().collect();
    let more = holders.len() - shown;
    out.push(line_of(vec![piece(format!("+{more} more"), dim())]));
    out
}

/// The liveness and the time left of a holder: `live · 11h 58m left`.
fn status_pieces(holder: &HolderRow) -> Vec<Piece> {
    let mut status = vec![plain(holder.line.liveness.as_str())];
    if let Some(left) = holder.time_left {
        status.push(plain(format!(" · {}", text::time_left(left))));
    }
    status
}

/// A holder: the label (the caller's in blue) and the status at the value column of the
/// fields when the label fits there; then the note and the mismatch below, at that column.
fn holder_lines(holder: &HolderRow, limit: u16) -> Vec<Line<'static>> {
    let line = &holder.line;
    let label = text::clean(&line.label);
    let prefix = if width(&label) < LABEL {
        vec![label_piece(&pad(&label, LABEL), line.is_caller)]
    } else {
        vec![label_piece(&label, line.is_caller), plain("  ")]
    };
    let mut lines = hanging(&prefix, &status_pieces(holder), limit);
    let indent = [plain(" ".repeat(LABEL))];
    if let Some(note) = &line.note {
        lines.extend(hanging(
            &indent,
            &[piece(format!("\"{note}\""), dim())],
            limit,
        ));
    }
    if let Some(names) = line.mismatch.as_ref().filter(|m| !m.is_empty()) {
        let text = format!("differs: {}", names.join(", "));
        lines.extend(hanging(&indent, &[piece(text, dim())], limit));
    }
    lines
}

/// One holder in a row: `you@pts/3 live · 11h 58m left`.
fn holder_entry(holder: &HolderRow) -> Vec<Piece> {
    let mut out = vec![label_piece(&holder.line.label, holder.line.is_caller)];
    out.push(plain(" "));
    out.extend(status_pieces(holder));
    out
}

/// A cell of the bottom panel: the label and the value.
fn cell(label: &str, value: &[Piece]) -> Vec<Piece> {
    let mut pieces = vec![piece(pad(label, BOTTOM_LABEL), dim())];
    pieces.extend(value.iter().cloned());
    pieces
}

/// The fields in rows of two cells; a field that does not fit half the width has a row to
/// itself.
fn pack(fields: Vec<Field>, total: u16) -> Vec<Vec<Vec<Piece>>> {
    let half = usize::from(total / 2);
    let mut rows: Vec<Vec<Vec<Piece>>> = Vec::new();
    let mut pending: Option<Vec<Piece>> = None;
    for (label, value) in fields {
        let c = cell(label, &value);
        let fits = cells(&c) < half;
        match (pending.take(), fits) {
            (Some(left), true) => rows.push(vec![left, c]),
            (Some(left), false) => {
                rows.push(vec![left]);
                rows.push(vec![c]);
            }
            (None, true) => pending = Some(c),
            (None, false) => rows.push(vec![c]),
        }
    }
    rows.extend(pending.map(|c| vec![c]));
    rows
}

/// The bottom panel: two columns of fields, then the holders.
fn bottom_panel(buf: &mut Buffer, area: Rect, rows: u16, shown: &Shown<'_>) {
    let area = buf.area.intersection(area);
    if area.height == 0 {
        return;
    }
    buf.set_string(area.x, area.y, "─".repeat(usize::from(area.width)), dim());
    let content = indented(Rect::new(area.x, area.y + 1, area.width, area.height - 1));
    let row = shown.row;
    if rows == 1 {
        put(buf, content, &[one_row(shown, content.width)]);
        return;
    }
    let field_rows = (rows - 1).min(BOTTOM_FIELD_ROWS);
    let half = content.width / 2;
    let packed = pack(main_fields(shown), content.width);
    for (n, cells_of_row) in packed.into_iter().take(usize::from(field_rows)).enumerate() {
        let y = content.y + u16::try_from(n).unwrap_or(0);
        let single = cells_of_row.len() == 1;
        for (col, c) in cells_of_row.into_iter().enumerate() {
            let (x, room) = match (col, single) {
                (0, true) => (content.x, content.width),
                (0, false) => (content.x, half),
                (_, _) => (content.x + half, content.width - half),
            };
            buf.set_line(x, y, &clip(c, room), room);
        }
    }
    let below = Rect::new(
        content.x,
        content.y + field_rows,
        content.width,
        content.height.saturating_sub(field_rows),
    );
    put(
        buf,
        below,
        &bottom_holders(row, usize::from(rows - field_rows), below.width),
    );
}

/// The one row of a small screen: state, url and the holders as far as they fit.
fn one_row(shown: &Shown<'_>, limit: u16) -> Line<'static> {
    let row = shown.row;
    let mut pieces = vec![piece("state ", dim())];
    pieces.extend(state_pieces(shown.tab, row));
    pieces.push(piece("  url ", dim()));
    pieces.push(plain(row.instance.url.clone()));
    pieces.push(piece("  holders ", dim()));
    if row.holders.is_empty() {
        pieces.push(piece(no_holders(row), dim()));
    }
    for (n, h) in row.holders.iter().enumerate() {
        if n > 0 {
            pieces.push(plain(", "));
        }
        pieces.extend(holder_entry(h));
    }
    clip(pieces, limit)
}

/// The holders in `rows` rows: one each, `+N more` when they do not fit.
fn bottom_holders(row: &InstanceRow, rows: usize, limit: u16) -> Vec<Line<'static>> {
    let label = |first: bool| {
        if first {
            piece(pad("holders", BOTTOM_LABEL), dim())
        } else {
            plain(" ".repeat(BOTTOM_LABEL))
        }
    };
    if row.holders.is_empty() {
        return vec![line_of(vec![label(true), piece(no_holders(row), dim())])];
    }
    let fits = row.holders.len() <= rows;
    let shown = if fits {
        row.holders.len()
    } else {
        rows.saturating_sub(1)
    };
    let mut lines: Vec<Line<'static>> = row
        .holders
        .iter()
        .take(shown)
        .enumerate()
        .map(|(n, h)| clip([vec![label(n == 0)], holder_entry(h)].concat(), limit))
        .collect();
    if !fits {
        let more = row.holders.len() - shown;
        lines.push(line_of(vec![
            label(shown == 0),
            piece(format!("+{more} more"), dim()),
        ]));
    }
    lines
}

#[cfg(test)]
mod tests;
