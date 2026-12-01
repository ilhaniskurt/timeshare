//! The rows that a command prints for a human: indented by two columns, with one blank row
//! between groups and none at the start or the end.

use super::Line;
use super::look::Look;

/// The blanks in front of every row.
pub(crate) const INDENT: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Blank,
    /// A row that is cut with `…` when it is too wide.
    Clip(Line),
    /// A row that wraps: every row starts `lead` blanks in, and the rows after the first
    /// `hang` blanks further.
    Wrap {
        line: Line,
        lead: usize,
        hang: usize,
    },
}

/// Rows of text for one stream. A block holds data, not bytes: [`Block::render`] makes the
/// text for the look of the stream that prints it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Block {
    rows: Vec<Row>,
}

impl Block {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A row that is cut when it is too wide: for data that has a more important part first.
    pub(crate) fn line(&mut self, line: Line) -> &mut Self {
        self.rows.push(Row::Clip(line));
        self
    }

    /// Each of `lines` as [`Block::line`].
    pub(crate) fn lines(&mut self, lines: impl IntoIterator<Item = Line>) -> &mut Self {
        self.rows.extend(lines.into_iter().map(Row::Clip));
        self
    }

    /// A row that wraps at blanks, for text that must not be lost. The rows after the first
    /// start with `hang` blanks.
    pub(crate) fn wrapped(&mut self, line: Line, hang: usize) -> &mut Self {
        self.wrapped_in(0, line, hang)
    }

    /// [`Block::wrapped`] where every row starts `lead` blanks in. The blanks are not part of
    /// the line, so a word that has to be cut at the start of a row cannot lose them.
    pub(crate) fn wrapped_in(&mut self, lead: usize, line: Line, hang: usize) -> &mut Self {
        self.rows.push(Row::Wrap { line, lead, hang });
        self
    }

    /// A blank row. Blanks at the start or the end, and a second blank in a row, are not printed.
    pub(crate) fn gap(&mut self) -> &mut Self {
        self.rows.push(Row::Blank);
        self
    }

    /// The rows of `other` after these.
    pub(crate) fn append(&mut self, other: Self) -> &mut Self {
        self.rows.extend(other.rows);
        self
    }

    /// True when nothing but blanks is in the block.
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.iter().all(|row| matches!(row, Row::Blank))
    }

    /// The block as text for `look`, rows joined with a newline and no newline at the end.
    /// Every row fits `look.width` columns, as far as the wrapping of [`Line::render_wrapped`]
    /// guarantees it.
    pub(crate) fn render(&self, look: &Look) -> String {
        let inner = Look {
            width: look.width.saturating_sub(INDENT).max(1),
            ..*look
        };
        let pad = " ".repeat(INDENT);
        let mut out: Vec<String> = Vec::new();
        let mut blank = false;
        for row in &self.rows {
            let rows = match row {
                Row::Blank => {
                    blank = !out.is_empty();
                    continue;
                }
                Row::Clip(line) => vec![line.render(&inner)],
                Row::Wrap { line, lead, hang } => {
                    let room = Look {
                        width: inner.width.saturating_sub(*lead).max(1),
                        ..inner
                    };
                    let lead = " ".repeat(*lead);
                    line.render_wrapped(&room, *hang)
                        .into_iter()
                        .map(|r| format!("{lead}{r}"))
                        .collect()
                }
            };
            if blank {
                out.push(String::new());
                blank = false;
            }
            out.extend(rows.into_iter().map(|r| format!("{pad}{r}")));
        }
        out.join("\n")
    }
}

#[cfg(test)]
mod tests;
