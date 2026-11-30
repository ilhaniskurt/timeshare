//! What opens over the body: the help, the restart question, the profile list, and the
//! search box (which takes the footer row).

use crate::view::keys::HELP;
use crate::view::model::{Confirm, Model, Overlay};
use crate::view::ui::text::{
    bold, colored, dim, hanging, line_of, piece, plain, put, put_right, wrapped,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Widget};
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_domain::resolution::Mode;

/// The widest box.
const BOX_MAX: u16 = 100;

/// Draws the overlay of `model`: boxes in `body`, the search box on the `footer` row.
pub fn draw(frame: &mut Frame<'_>, body: Rect, footer: Rect, model: &Model) {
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
    let line = line_of(vec![plain("/ "), plain(text), piece("▏", dim())]);
    put(frame.buffer_mut(), area, &[line]);
    let hint = line_of(vec![piece("Enter search · Esc cancel", dim())]);
    put_right(frame.buffer_mut(), area, &hint);
}

/// A box of `width` x `lines.len() + 2` in the middle of `body`, with `title`; the rows
/// that do not fit are cut.
fn boxed(
    frame: &mut Frame<'_>,
    body: Rect,
    title: &str,
    width: u16,
    lines: &[Line<'static>],
) -> Rect {
    let body = frame.buffer_mut().area.intersection(body);
    let width = width.min(body.width);
    let wanted = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let height = wanted.min(body.height);
    let area = Rect::new(
        body.x + (body.width - width) / 2,
        body.y + (body.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered().title(format!(" {title} "));
    let inner = block.inner(area);
    Clear.render(area, frame.buffer_mut());
    block.render(area, frame.buffer_mut());
    put(frame.buffer_mut(), inner, lines);
    inner
}

fn help(frame: &mut Frame<'_>, body: Rect) {
    let width = body.width.min(BOX_MAX);
    let inner = usize::from(width.saturating_sub(2));
    let keys_w = HELP
        .iter()
        .map(|r| r.keys.chars().count())
        .max()
        .unwrap_or(0)
        .min(inner / 2);
    let mut lines = Vec::new();
    for row in HELP {
        let keys: String = row.keys.chars().take(keys_w).collect();
        let prefix = vec![piece(format!("{keys:<keys_w$}"), bold()), plain("  ")];
        lines.extend(hanging(
            &prefix,
            &[plain(row.action)],
            width.saturating_sub(2),
        ));
    }
    lines.push(line_of(vec![piece("Esc or ? closes this", dim())]));
    boxed(frame, body, "Keys", width, &lines);
}

fn confirm_box(frame: &mut Frame<'_>, body: Rect, confirm: &Confirm) {
    let width = body.width.min(60);
    let inner = width.saturating_sub(2);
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
    lines.push(Line::default());
    lines.push(line_of(vec![
        piece("y restart", colored(Color::Yellow)),
        piece(" · Esc cancel", dim()),
    ]));
    boxed(frame, body, "Restart", width, &lines);
}

fn mode_word(mode: Mode) -> &'static str {
    match mode {
        Mode::Auto => "auto",
        Mode::Shared => "shared",
        Mode::Here => "here",
    }
}

fn profiles(frame: &mut Frame<'_>, body: Rect, model: &Model, selected: &str) {
    let list: &[ProfileView] = model.view().map_or(&[], |v| v.profiles.as_slice());
    let width = body.width.min(70);
    let name_w = list
        .iter()
        .map(|p| p.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for p in list {
        let services: Vec<&str> = p.services.iter().map(|s| s.0.as_str()).collect();
        let text = format!(
            " {:<name_w$}  {}  ({}) ",
            p.name,
            services.join(", "),
            mode_word(p.mode)
        );
        let style = if p.name == selected {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        lines.push(line_of(vec![piece(text, style)]));
    }
    lines.push(Line::default());
    lines.push(line_of(vec![piece(
        "↑↓ choose · Enter launch · Esc cancel",
        dim(),
    )]));
    boxed(frame, body, "Launch a profile", width, &lines);
}

#[cfg(test)]
mod tests;
