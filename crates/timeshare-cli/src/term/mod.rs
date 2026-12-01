//! Terminal output for people: which streams are rich ([`look`]), lines of styled text, tables
//! and marks ([`table`]), and a live area on stderr ([`live`]). The cell widths, the cleaning
//! of control characters and the clipping are the ones of the viewer (`view::ui::text`), so
//! the two agree on what fits. Colors are the named ANSI ones.

pub(crate) mod live;
pub(crate) mod look;
pub(crate) mod table;

use crate::view::ansi::Piece;
use crate::view::ui::text::{bold, cells, clip, colored, dim, piece, wrap_words};
use crossterm::style::{Attribute, Color as Ink, SetAttribute, SetForegroundColor};
use look::Look;
use ratatui::style::{Color, Style};

/// How a piece of text looks. Good, warn and bad are the colors of the states in the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    Bold,
    Dim,
    /// The grey of a stopped state, as the viewer draws it.
    Grey,
    Good,
    Warn,
    Bad,
    Info,
}

impl Tone {
    const ALL: [Self; 8] = [
        Self::Plain,
        Self::Bold,
        Self::Dim,
        Self::Grey,
        Self::Good,
        Self::Warn,
        Self::Bad,
        Self::Info,
    ];

    /// The style that the helpers of the viewer know.
    fn style(self) -> Style {
        match self {
            Self::Plain => Style::default(),
            Self::Bold => bold(),
            Self::Dim => dim(),
            Self::Grey => colored(Color::DarkGray),
            Self::Good => colored(Color::Green),
            Self::Warn => colored(Color::Yellow),
            Self::Bad => colored(Color::Red),
            Self::Info => colored(Color::Cyan),
        }
    }

    /// The tone that made `style`; a style that no tone made is plain.
    fn of(style: Style) -> Self {
        Self::ALL
            .into_iter()
            .find(|t| t.style() == style)
            .unwrap_or(Self::Plain)
    }

    /// The SGR that starts this tone. The colors are the named ones, as the viewer draws them.
    fn open(self) -> String {
        let ink = match self {
            Self::Plain => return String::new(),
            Self::Bold => return SetAttribute(Attribute::Bold).to_string(),
            Self::Dim => return SetAttribute(Attribute::Dim).to_string(),
            Self::Grey => Ink::DarkGrey,
            Self::Good => Ink::DarkGreen,
            Self::Warn => Ink::DarkYellow,
            Self::Bad => Ink::DarkRed,
            Self::Info => Ink::DarkCyan,
        };
        SetForegroundColor(ink).to_string()
    }
}

/// A line of text in tones. Text from outside goes in through [`Line::text`], which cleans
/// control characters, so no line holds an escape of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Line {
    pieces: Vec<Piece>,
}

impl Line {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// This line and `text` in `tone` after it.
    pub(crate) fn text(mut self, tone: Tone, text: impl Into<String>) -> Self {
        let piece = piece(text, tone.style());
        if !piece.text.is_empty() {
            self.pieces.push(piece);
        }
        self
    }

    /// This line and the pieces of `other` after it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "tables use it, in the next commit")
    )]
    pub(crate) fn append(mut self, other: Self) -> Self {
        self.pieces.extend(other.pieces);
        self
    }

    /// The columns that the text takes.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "tables use it, in the next commit")
    )]
    pub(crate) fn width(&self) -> usize {
        cells(&self.pieces)
    }

    /// The line in at most `look.width` columns: a longer text is cut and ends with `…`. The
    /// SGR is there only with color.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the commands use it, in the next commit")
    )]
    pub(crate) fn render(&self, look: &Look) -> String {
        self.render_measured(look).0
    }

    /// [`Line::render`] and the columns that the text takes, without the SGR.
    pub(crate) fn render_measured(&self, look: &Look) -> (String, usize) {
        let clipped = clip(self.pieces.clone(), columns(look.width));
        let text = sgr(
            clipped.spans.iter().map(|s| (s.content.as_ref(), s.style)),
            look.color,
        );
        (text, clipped.width())
    }

    /// The line in rows of at most `look.width` columns, broken at blanks (a word longer than a
    /// row is cut), for text that must not be lost. A row
    /// after the first starts with `indent` blanks (at most the width less two). Only a wide
    /// character in a row of one column is wider than the width.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "errors and warnings use it, in the next commit")
    )]
    pub(crate) fn render_wrapped(&self, look: &Look, indent: usize) -> Vec<String> {
        let width = look.width.max(1);
        let indent = indent.min(width.saturating_sub(2));
        let rows = wrap_words(&self.pieces, columns(width), columns(width - indent));
        rows.iter()
            .enumerate()
            .map(|(n, row)| {
                let body = sgr(row.iter().map(|p| (p.text.as_str(), p.style)), look.color);
                if n == 0 {
                    body
                } else {
                    format!("{}{body}", " ".repeat(indent))
                }
            })
            .collect()
    }
}

fn columns(width: usize) -> u16 {
    u16::try_from(width).unwrap_or(u16::MAX)
}

/// `parts` as text, each part in the SGR of its tone when `color` is on.
fn sgr<'a>(parts: impl Iterator<Item = (&'a str, Style)>, color: bool) -> String {
    let mut out = String::new();
    for (text, style) in parts {
        let open = if color {
            Tone::of(style).open()
        } else {
            String::new()
        };
        out.push_str(&open);
        out.push_str(text);
        if !open.is_empty() {
            out.push_str(&SetAttribute(Attribute::Reset).to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests;
