//! The rows that a command prints for a human: indented by two columns, with one blank row
//! between groups and none at the start or the end.

use super::look::Look;
use super::{Line, Tone};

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
    /// Facts, each whole, in rows: a row breaks between two facts and never inside one that
    /// fits, and no row starts or ends with the separator.
    Facts {
        facts: Vec<Line>,
        lead: usize,
    },
    /// Wrapped text behind a gutter that is on every row, also on the rows after the first.
    Gutter {
        line: Line,
        lead: usize,
        gutter: Line,
    },
    /// A row that is never cut or broken, so that it can be copied (a command).
    Long {
        line: Line,
        lead: usize,
    },
}

/// Between two facts of a row.
const SEPARATOR: &str = " · ";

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

    /// `facts` in dim rows `lead` blanks in: a row breaks between facts, with ` · `, and never
    /// leaves the separator at the start or the end of a row. A fact wider than the row wraps.
    pub(crate) fn facts(&mut self, lead: usize, facts: Vec<Line>) -> &mut Self {
        if !facts.is_empty() {
            self.rows.push(Row::Facts { facts, lead });
        }
        self
    }

    /// `line` wrapped, `lead` blanks in, with `gutter` in front of every row.
    pub(crate) fn guttered(&mut self, lead: usize, gutter: Line, line: Line) -> &mut Self {
        self.rows.push(Row::Gutter { line, lead, gutter });
        self
    }

    /// A row that is not cut or wrapped, `lead` blanks in: a command that a person copies. The
    /// terminal wraps it if it must.
    pub(crate) fn long(&mut self, lead: usize, line: Line) -> &mut Self {
        self.rows.push(Row::Long { line, lead });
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
                Row::Facts { facts, lead } => fact_rows(facts, *lead, &inner),
                Row::Gutter { line, lead, gutter } => {
                    let gutter_width = gutter.width();
                    let room = Look {
                        width: inner.width.saturating_sub(lead + gutter_width).max(1),
                        ..inner
                    };
                    let front = format!("{}{}", " ".repeat(*lead), gutter.render(&inner));
                    line.render_wrapped(&room, 0)
                        .into_iter()
                        .map(|r| format!("{front}{r}"))
                        .collect()
                }
                Row::Long { line, lead } => {
                    let unlimited = Look {
                        width: usize::from(u16::MAX),
                        ..inner
                    };
                    vec![format!("{}{}", " ".repeat(*lead), line.render(&unlimited))]
                }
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

/// The rows of `facts`, packed: as many facts in a row as fit with the separators.
fn fact_rows(facts: &[Line], lead: usize, inner: &Look) -> Vec<String> {
    let room = Look {
        width: inner.width.saturating_sub(lead).max(1),
        ..*inner
    };
    let separator = Line::new().text(Tone::Dim, SEPARATOR);
    let gap = separator.width();
    let pad = " ".repeat(lead);
    let mut rows: Vec<String> = Vec::new();
    let mut current: Option<(Line, usize)> = None;
    let flush = |current: &mut Option<(Line, usize)>, rows: &mut Vec<String>| {
        if let Some((line, _)) = current.take() {
            rows.push(format!("{pad}{}", line.render(&room)));
        }
    };
    for fact in facts {
        let width = fact.width();
        if width > room.width {
            flush(&mut current, &mut rows);
            rows.extend(
                fact.render_wrapped(&room, 0)
                    .into_iter()
                    .map(|r| format!("{pad}{r}")),
            );
            continue;
        }
        current = match current.take() {
            Some((line, used)) if used + gap + width <= room.width => Some((
                line.append(separator.clone()).append(fact.clone()),
                used + gap + width,
            )),
            Some(full) => {
                current = Some(full);
                flush(&mut current, &mut rows);
                Some((fact.clone(), width))
            }
            None => Some((fact.clone(), width)),
        };
    }
    flush(&mut current, &mut rows);
    rows
}

#[cfg(test)]
mod tests;
