//! The output of a tab: the loaded lines wrapped to the pane, with the matches of the search
//! and the selected lines marked.

use crate::view::ansi::Piece;
use crate::view::log_pane::{LogPane, wrap};
use crate::view::ui::text::{line_of, piece};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

pub fn draw(buf: &mut Buffer, area: Rect, pane: &LogPane) {
    let area = buf.area.intersection(area);
    let visible = pane.visible(area.height);
    let needle = pane.needle().filter(|n| !n.is_empty());
    let selection = pane.selection();
    let mut y = 0;
    for (i, line) in visible.lines.iter().enumerate() {
        if y >= area.height {
            break;
        }
        let pieces = match needle {
            Some(n) => highlight(&line.pieces, n, pane.matched() == Some(line.line.pos)),
            None => line.pieces.clone(),
        };
        let selected = selection.is_some_and(|(a, b)| a <= line.line.pos && line.line.pos <= b);
        let skip = if i == 0 { visible.skip } else { 0 };
        for row in wrap(&pieces, area.width).into_iter().skip(skip) {
            if y >= area.height {
                break;
            }
            buf.set_line(area.x, area.y + y, &line_of(row), area.width);
            if selected {
                let row_area = Rect::new(area.x, area.y + y, area.width, 1);
                buf.set_style(row_area, Style::new().bg(Color::DarkGray));
            }
            y += 1;
        }
    }
}

/// `c` in lowercase when that is one character.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// The pieces with each match of `needle` (any case) marked: the current match in black on
/// yellow, the others reversed.
fn highlight(pieces: &[Piece], needle: &str, current: bool) -> Vec<Piece> {
    let chars: Vec<(char, Style)> = pieces
        .iter()
        .flat_map(|p| p.text.chars().map(|c| (c, p.style)))
        .collect();
    let want: Vec<char> = needle.chars().map(fold).collect();
    let folded: Vec<char> = chars.iter().map(|(c, _)| fold(*c)).collect();
    let mark = if current {
        Style::new().fg(Color::Black).bg(Color::Yellow)
    } else {
        Style::new().add_modifier(Modifier::REVERSED)
    };
    let mut marked = vec![false; chars.len()];
    let mut at = 0;
    while at + want.len() <= folded.len() {
        if folded[at..at + want.len()] == want[..] {
            marked[at..at + want.len()].fill(true);
            at += want.len();
        } else {
            at += 1;
        }
    }
    let mut out: Vec<Piece> = Vec::new();
    for ((c, style), hit) in chars.into_iter().zip(marked) {
        let style = if hit { style.patch(mark) } else { style };
        match out.last_mut() {
            Some(last) if last.style == style => last.text.push(c),
            _ => out.push(piece(c.to_string(), style)),
        }
    }
    out
}
