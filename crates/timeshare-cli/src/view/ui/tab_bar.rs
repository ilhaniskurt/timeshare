//! The tab bar: `0 Home`, the tabs of this checkout, `┊`, the tabs of other checkouts. It
//! scrolls to keep the selected tab (and the one after it) in view, with `‹` and `›` at the
//! cut ends, and gives the columns of each tab to the hit map.

use crate::view::ansi::Piece;
use crate::view::model::{HitMap, Model};
use crate::view::tabs::Tab;
use crate::view::ui::text::{self, cells, dim, line_of, piece, plain};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use timeshare_app::usecases::project_view::{Relation, RunState};

/// One tab as drawn: its pieces and their columns.
struct Label {
    pieces: Vec<Piece>,
    width: usize,
}

/// The tab bar in `area`; the hit map has the columns of the tabs that are visible.
pub fn draw(frame: &mut Frame<'_>, area: Rect, model: &Model) -> HitMap {
    let tabs = model.tabs();
    let labels: Vec<Label> = tabs
        .tabs()
        .iter()
        .enumerate()
        .map(|(i, tab)| label(model, i, tab))
        .collect();
    let split = tabs.split();
    let area = frame.buffer_mut().area.intersection(area);
    let mut hits = HitMap {
        row: area.y,
        cells: Vec::new(),
    };
    if area.width == 0 || area.height == 0 {
        return hits;
    }
    let width = usize::from(area.width);
    let sep = |i: usize| usize::from(i == split && i < labels.len() && i > 0);
    let span =
        |from: usize, to: usize| -> usize { (from..=to).map(|i| labels[i].width + sep(i)).sum() };
    let last = labels.len() - 1;
    let scrolled = span(0, last) > width;
    let room = if scrolled {
        width.saturating_sub(2)
    } else {
        width
    };
    let sel = tabs.selected().min(last);
    let start = (0..=sel)
        .find(|s| span(*s, (sel + 1).min(last)) - sep(*s) <= room)
        .unwrap_or(sel);
    let mut end = sel;
    while end < last && span(start, end + 1) - sep(start) <= room {
        end += 1;
    }
    let mut x = area.x;
    let buf = frame.buffer_mut();
    if scrolled {
        let mark = if start > 0 { "‹" } else { " " };
        buf.set_string(x, area.y, mark, dim());
        x += 1;
    }
    for (i, l) in labels.iter().enumerate().take(end + 1).skip(start) {
        if sep(i) == 1 && i > start {
            buf.set_string(x, area.y, "┊", dim());
            x += 1;
        }
        let right = area.right().saturating_sub(u16::from(scrolled));
        let room = right.saturating_sub(x);
        let drawn = u16::try_from(l.width).unwrap_or(u16::MAX).min(room);
        buf.set_line(x, area.y, &line_of(l.pieces.clone()), drawn);
        hits.cells.push((x..x + drawn, i));
        x += drawn;
    }
    if scrolled && end < last {
        buf.set_string(area.right() - 1, area.y, "›", dim());
    }
    hits
}

fn label(model: &Model, index: usize, tab: &Tab) -> Label {
    let mut pieces = vec![plain(" "), plain(index.to_string()), plain(" ")];
    let name_style = match model.tabs().row(index) {
        Some(row) => {
            pieces.push(piece(
                text::mark(row.relation),
                text::instance_style(row, tab.gone),
            ));
            pieces.push(plain(" "));
            if row.relation == Relation::ViewOnly {
                dim()
            } else {
                Style::default()
            }
        }
        None if tab.service.is_some() => planned_style(model, tab),
        None => Style::default(),
    };
    pieces.push(piece(tab.name.clone(), name_style));
    if tab.crash_unseen {
        pieces.push(piece(" !", Style::new().fg(Color::Red)));
    } else if tab.unread {
        pieces.push(piece(" •", Style::new().fg(Color::Yellow)));
    }
    pieces.push(plain(" "));
    if index == model.tabs().selected() {
        for p in &mut pieces {
            p.style = p.style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
    }
    Label {
        width: cells(&pieces),
        pieces,
    }
}

/// A tab with no instance: yellow while a running dev run plans it, dim otherwise.
fn planned_style(model: &Model, tab: &Tab) -> Style {
    let planned = model
        .view()
        .zip(tab.service.as_ref())
        .is_some_and(|(view, service)| {
            view.runs
                .iter()
                .rev()
                .find(|r| r.record.checkout == view.here && r.record.covers(service))
                .is_some_and(|r| r.state == RunState::Running)
        });
    if planned {
        Style::new().fg(Color::Yellow)
    } else {
        dim()
    }
}

#[cfg(test)]
mod tests;
