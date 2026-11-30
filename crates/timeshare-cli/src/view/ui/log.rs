//! The output of a tab: the loaded lines wrapped to the pane, with the matches of the search
//! and the selected lines marked.

use crate::view::ansi::Piece;
use crate::view::log_pane::{LogPane, wrap};
use crate::view::ui::text::line_of;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

/// The look of a selected line. Both colors are set, so that no color of the log can melt
/// into it.
fn selected_style() -> Style {
    Style::new().fg(Color::White).bg(Color::Blue)
}

/// The rows of one line as drawn. The line is cut first, with the pieces that the model
/// counts its rows on; the matches and the selection only change the style of whole clusters
/// afterwards, so they never move a cut.
pub(super) fn styled_rows(
    pieces: &[Piece],
    limit: u16,
    mark: Option<(&str, bool)>,
    selected: bool,
) -> Vec<Vec<Piece>> {
    let rows = wrap(pieces, limit);
    let clusters: Vec<(usize, String, Style)> = rows
        .iter()
        .enumerate()
        .flat_map(|(n, row)| {
            row.iter().flat_map(move |p| {
                Span::raw(p.text.as_str())
                    .styled_graphemes(Style::default())
                    .map(|g| (n, g.symbol.to_owned(), p.style))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let marked = mark.map_or_else(
        || vec![false; clusters.len()],
        |(needle, _)| matched_clusters(&clusters, needle),
    );
    let current = mark.is_some_and(|(_, current)| current);
    let match_style = if current {
        Style::new().fg(Color::Black).bg(Color::Yellow)
    } else {
        Style::new().add_modifier(Modifier::REVERSED)
    };
    let mut out: Vec<Vec<Piece>> = vec![Vec::new(); rows.len()];
    for ((n, symbol, style), hit) in clusters.into_iter().zip(marked) {
        let mut style = style;
        if selected {
            style = style.patch(selected_style());
        }
        if hit {
            style = style.patch(match_style);
        }
        match out[n].last_mut() {
            Some(last) if last.style == style => last.text.push_str(&symbol),
            _ => out[n].push(Piece {
                text: symbol,
                style,
            }),
        }
    }
    out
}

/// `c` in lowercase when that is one character.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// Which clusters hold a character of a match of `needle` (any case).
fn matched_clusters(clusters: &[(usize, String, Style)], needle: &str) -> Vec<bool> {
    let chars: Vec<(char, usize)> = clusters
        .iter()
        .enumerate()
        .flat_map(|(i, (_, symbol, _))| symbol.chars().map(move |c| (fold(c), i)))
        .collect();
    let want: Vec<char> = needle.chars().map(fold).collect();
    let mut marked = vec![false; clusters.len()];
    if want.is_empty() {
        return marked;
    }
    let mut at = 0;
    while at + want.len() <= chars.len() {
        if chars[at..at + want.len()]
            .iter()
            .map(|(c, _)| *c)
            .eq(want.iter().copied())
        {
            for (_, owner) in &chars[at..at + want.len()] {
                marked[*owner] = true;
            }
            at += want.len();
        } else {
            at += 1;
        }
    }
    marked
}

pub(crate) fn draw(buf: &mut Buffer, area: Rect, pane: &LogPane) {
    let area = buf.area.intersection(area);
    let visible = pane.visible(area.height);
    let needle = pane.needle().filter(|n| !n.is_empty());
    let selection = pane.selection();
    let mut y = 0;
    for (i, line) in visible.lines.iter().enumerate() {
        if y >= area.height {
            break;
        }
        let selected = selection.is_some_and(|(a, b)| a <= line.line.pos && line.line.pos <= b);
        let mark = needle.map(|n| (n, pane.matched() == Some(line.line.pos)));
        let skip = if i == 0 { visible.skip } else { 0 };
        let rows = styled_rows(&line.pieces, area.width, mark, selected);
        for row in rows.into_iter().skip(skip) {
            if y >= area.height {
                break;
            }
            if selected {
                buf.set_style(
                    Rect::new(area.x, area.y + y, area.width, 1),
                    selected_style(),
                );
            }
            buf.set_line(area.x, area.y + y, &line_of(row), area.width);
            y += 1;
        }
    }
}

#[cfg(test)]
mod tests;
