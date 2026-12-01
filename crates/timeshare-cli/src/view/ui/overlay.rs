//! What opens over the body: the help, the restart question, the profile list, and the
//! search box (which takes the footer row). A box that is higher than the body cuts its
//! rows and keeps its last lines (the keys that close it).

use crate::view::ansi::Piece;
use crate::view::keys::HELP;
use crate::view::model::{Confirm, Model, Overlay};
use crate::view::ui::text::{
    bold, cells, colored, dim, hanging, line_of, pad, piece, plain, put, put_right, tail, width,
    wrapped,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_domain::resolution::Mode;

/// The widest box.
const BOX_MAX: u16 = 102;
/// The blank cells between a border and the text, at each side.
const PAD: u16 = 1;
/// The hint of the search box.
const SEARCH_HINT: &str = "Enter search · Esc cancel";

/// Draws the overlay of `model`: boxes in `body`, the search box on the `footer` row.
pub(crate) fn draw(frame: &mut Frame<'_>, body: Rect, footer: Rect, model: &Model) {
    match model.overlay() {
        Overlay::None => {}
        Overlay::Search(text) => search_box(frame, footer, text),
        Overlay::Help => help(frame, body),
        Overlay::Confirm(confirm) => confirm_box(frame, body, confirm),
        Overlay::Profiles(selected) => profiles(frame, body, model, selected),
    }
}

fn search_box(frame: &mut Frame<'_>, footer: Rect, text: &str) {
    let area = frame.buffer_mut().area.intersection(footer);
    if area.area() == 0 {
        return;
    }
    Clear.render(area, frame.buffer_mut());
    let hint = line_of(vec![piece(SEARCH_HINT, dim())]);
    let hint_cells = u16::try_from(hint.width()).unwrap_or(u16::MAX);
    let with_hint = area.width >= hint_cells.saturating_add(16);
    let reserved = if with_hint {
        usize::from(hint_cells) + 2
    } else {
        0
    };
    // "/ ", the cursor and the hint have their room; the text shows its end.
    let room = usize::from(area.width).saturating_sub(3 + reserved);
    let shown = tail(text, room);
    let line = line_of(vec![plain("/ "), plain(shown), piece("▏", dim())]);
    put(frame.buffer_mut(), area, &[line]);
    if with_hint {
        put_right(frame.buffer_mut(), area, &hint);
    }
}

/// The columns of text in a box `box_width` wide: the border and the padding are not text.
fn text_width(box_width: u16) -> u16 {
    box_width.saturating_sub(2 + 2 * PAD)
}

/// `line` after the padding of the box.
fn padded(line: Line<'static>) -> Line<'static> {
    let mut spans = vec![ratatui::text::Span::raw(" ".repeat(usize::from(PAD)))];
    spans.extend(line.spans);
    Line::from(spans)
}

/// The rows of a box of `body` that its content can use, with `footer_rows` below.
fn room(body: Rect, footer_rows: usize) -> usize {
    usize::from(body.height).saturating_sub(2 + footer_rows)
}

/// What a box shows.
#[derive(Clone, Copy)]
struct BoxSpec<'a> {
    title: &'a str,
    width: u16,
    content: &'a [Line<'static>],
    footer: &'a [Line<'static>],
}

/// A box of `box_width` columns in the middle of `body`, with `title`. `footer` stays at
/// the bottom; the rows of `content` that do not fit are cut.
fn boxed(frame: &mut Frame<'_>, body: Rect, spec: &BoxSpec<'_>) {
    let BoxSpec {
        title,
        width: box_width,
        content,
        footer,
    } = *spec;
    let body = frame.buffer_mut().area.intersection(body);
    let box_width = box_width.min(body.width);
    let wanted = u16::try_from(content.len() + footer.len() + 2).unwrap_or(u16::MAX);
    let height = wanted.min(body.height);
    let area = Rect::new(
        body.x + (body.width - box_width) / 2,
        body.y + (body.height - height) / 2,
        box_width,
        height,
    );
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(dim())
        .title_style(Style::new().remove_modifier(Modifier::DIM))
        .title(format!(" {title} "));
    let inner = block.inner(area);
    Clear.render(area, frame.buffer_mut());
    block.render(area, frame.buffer_mut());
    let footer_rows = u16::try_from(footer.len())
        .unwrap_or(u16::MAX)
        .min(inner.height);
    let content_area = Rect::new(inner.x, inner.y, inner.width, inner.height - footer_rows);
    let footer_area = Rect::new(
        inner.x,
        inner.bottom() - footer_rows,
        inner.width,
        footer_rows,
    );
    put(frame.buffer_mut(), content_area, content);
    let skipped = footer.len() - usize::from(footer_rows);
    put(frame.buffer_mut(), footer_area, &footer[skipped..]);
}

fn help(frame: &mut Frame<'_>, body: Rect) {
    let box_width = body.width.min(BOX_MAX);
    let text = text_width(box_width);
    let inner = usize::from(text);
    let keys_w = HELP
        .iter()
        .map(|r| width(r.keys))
        .max()
        .unwrap_or(0)
        .min(inner / 2);
    let mut lines = Vec::new();
    for row in HELP {
        let keys: String = head_fit(row.keys, keys_w);
        let prefix = vec![piece(pad(&keys, keys_w), bold()), plain("  ")];
        lines.extend(
            hanging(&prefix, &[plain(row.action)], text)
                .into_iter()
                .map(padded),
        );
    }
    let footer = vec![padded(line_of(vec![piece("Esc or ? closes this", dim())]))];
    let spec = BoxSpec {
        title: "Keys",
        width: box_width,
        content: &lines,
        footer: &footer,
    };
    boxed(frame, body, &spec);
}

/// The start of `s` that fits in `limit` columns.
fn head_fit(s: &str, limit: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if width(&format!("{out}{c}")) > limit {
            break;
        }
        out.push(c);
    }
    out
}

fn confirm_box(frame: &mut Frame<'_>, body: Rect, confirm: &Confirm) {
    let box_width = body.width.min(62);
    let inner = text_width(box_width);
    let others = confirm.holders.join(", ");
    let verb = if confirm.holders.len() == 1 {
        "holds"
    } else {
        "hold"
    };
    let mut lines = wrapped(&format!("Restart {}?", confirm.name), bold(), inner);
    lines.extend(wrapped(
        &format!("{others} also {verb} it."),
        Style::default(),
        inner,
    ));
    let lines: Vec<Line<'static>> = lines.into_iter().map(padded).collect();
    let footer = vec![padded(line_of(vec![
        piece("y restart", colored(Color::Yellow)),
        piece(" · Esc cancel", dim()),
    ]))];
    let spec = BoxSpec {
        title: "Restart",
        width: box_width,
        content: &lines,
        footer: &footer,
    };
    boxed(frame, body, &spec);
}

pub(crate) fn mode_word(mode: Mode) -> &'static str {
    match mode {
        Mode::Auto => "auto",
        Mode::Shared => "shared",
        Mode::Here => "here",
    }
}

/// The rows of one profile, marked when it is the selected one.
fn profile_rows(p: &ProfileView, name_w: usize, selected: bool, limit: u16) -> Vec<Line<'static>> {
    let style = if selected {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };
    let services: Vec<&str> = p.services.iter().map(|s| s.0.as_str()).collect();
    let prefix = vec![piece(pad(&p.name, name_w), style), piece("  ", style)];
    let rest = vec![piece(
        format!("{}  ({}) ", services.join(", "), mode_word(p.mode)),
        style,
    )];
    let rows = hanging(&prefix, &rest, limit);
    if selected {
        rows.into_iter()
            .map(|row| marked(row, style, limit))
            .collect()
    } else {
        rows.into_iter().map(padded).collect()
    }
}

/// `row` in `style` from the first to the last cell inside the border: the padding, the text
/// of `limit` columns with its indent, and the padding.
fn marked(row: Line<'static>, style: Style, limit: u16) -> Line<'static> {
    let side = || piece(" ".repeat(usize::from(PAD)), style);
    let mut pieces: Vec<Piece> = row
        .spans
        .into_iter()
        .map(|s| piece(s.content.into_owned(), style))
        .collect();
    let used = cells(&pieces);
    pieces.insert(0, side());
    pieces.push(piece(
        " ".repeat(usize::from(limit).saturating_sub(used)),
        style,
    ));
    pieces.push(side());
    line_of(pieces)
}

fn profiles(frame: &mut Frame<'_>, body: Rect, model: &Model, selected: &str) {
    let list: &[ProfileView] = model.view().map_or(&[], |v| v.profiles.as_slice());
    let box_width = body.width.min(72);
    let limit = text_width(box_width);
    let name_w = list
        .iter()
        .map(|p| width(&p.name))
        .max()
        .unwrap_or(0)
        .min(20);
    let groups: Vec<Vec<Line<'static>>> = list
        .iter()
        .map(|p| profile_rows(p, name_w, p.name == selected, limit))
        .collect();
    let footer = vec![padded(line_of(vec![piece(
        "↑↓ choose · Enter launch · Esc cancel",
        dim(),
    )]))];
    let avail = room(body, footer.len());
    let at = list.iter().position(|p| p.name == selected).unwrap_or(0);
    // The first group from which the selected one still fits in the box.
    let upto = at.min(groups.len().saturating_sub(1));
    let fits = |from: &usize| {
        groups
            .get(*from..=upto)
            .is_some_and(|g| g.iter().map(Vec::len).sum::<usize>() <= avail)
    };
    let start = (0..=upto).find(fits).unwrap_or(upto);
    let lines: Vec<Line<'static>> = groups.into_iter().skip(start).flatten().collect();
    let spec = BoxSpec {
        title: "Launch a profile",
        width: box_width,
        content: &lines,
        footer: &footer,
    };
    boxed(frame, body, &spec);
}

#[cfg(test)]
mod tests;
