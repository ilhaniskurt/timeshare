//! The grid of Home: one set of column starts for every box of the screen, and the box
//! around the rows of a section. The columns are a lead (the tab number and the mark), then
//! A, B, C, D and the rest E, with a gap between them. A text that spans C to the end starts
//! where C starts.

use crate::view::ansi::Piece;
use crate::view::ui::GUTTER;
use crate::view::ui::text::{cells, clip, dim, hanging, line_of, piece, plain};
use ratatui::text::Line;

const GAP: usize = 3;
/// The least and the most cells of the columns A, B, C and D (B: see `B_SHARED_MAX`).
const A: (usize, usize) = (10, 24);
const B: (usize, usize) = (8, 14);
/// The most cells of B when the activity shares it with the kind.
const B_SHARED_MAX: usize = 16;
const C: (usize, usize) = (8, 34);
const D: (usize, usize) = (10, 18);
/// The least width of the last column.
const E_MIN: usize = 10;
/// The least width of the lead: a number, a blank, a mark and a blank.
const LEAD_MIN: usize = 4;
/// From this width the screen has boxes, column C, column D.
const BOX_FROM: u16 = 50;
const C_FROM: u16 = 110;
const D_FROM: u16 = 80;
/// The columns left of the content of a row: the gutter, the border and a blank.
const INDENT: usize = GUTTER as usize + 2;

/// Which parts of the grid a screen of a given width has.
#[derive(Clone, Copy, Debug)]
pub(super) struct Mode {
    pub(super) c: bool,
    pub(super) d: bool,
    pub(super) boxed: bool,
}

impl Mode {
    pub(super) const fn of(limit: u16) -> Self {
        Self {
            c: limit >= C_FROM,
            d: limit >= D_FROM,
            boxed: limit >= BOX_FROM,
        }
    }
}

/// The cells of a table row; a cell that a screen has no column for is left out.
#[derive(Default)]
pub(super) struct Cells {
    pub(super) a: Vec<Piece>,
    pub(super) b: Vec<Piece>,
    pub(super) c: Vec<Piece>,
    pub(super) d: Vec<Piece>,
    pub(super) e: Vec<Piece>,
}

/// One row of a section.
pub(super) enum Row {
    /// Cells in the columns. A header row sets no width.
    Table {
        lead: Vec<Piece>,
        cells: Cells,
        header: bool,
    },
    Span(Span),
    /// A text from the first column after the lead to the end.
    Note {
        lead: Vec<Piece>,
        text: Vec<Piece>,
    },
    Blank,
}

/// A in A, B in B, and a text from C to the end; it wraps with a hanging indent, or is cut.
pub(super) struct Span {
    pub(super) lead: Vec<Piece>,
    pub(super) a: Vec<Piece>,
    pub(super) b: Vec<Piece>,
    pub(super) text: Vec<Piece>,
    pub(super) wrap: bool,
}

/// A titled group of rows.
pub(super) struct Section {
    pub(super) title: Vec<Piece>,
    pub(super) rows: Vec<Row>,
}

/// The widest cell of each column.
#[derive(Default)]
struct Widest {
    lead: usize,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
}

impl Widest {
    fn see(&mut self, row: &Row) {
        match row {
            Row::Table {
                lead,
                cells: c,
                header: false,
            } => {
                self.lead = self.lead.max(cells(lead));
                self.a = self.a.max(cells(&c.a));
                self.b = self.b.max(cells(&c.b));
                self.c = self.c.max(cells(&c.c));
                self.d = self.d.max(cells(&c.d));
            }
            Row::Span(span) => {
                self.lead = self.lead.max(cells(&span.lead));
                self.a = self.a.max(cells(&span.a));
                self.b = self.b.max(cells(&span.b));
            }
            Row::Note { lead, .. } => self.lead = self.lead.max(cells(lead)),
            Row::Table { header: true, .. } | Row::Blank => {}
        }
    }
}

/// The column widths of the screen.
pub(super) struct Grid {
    mode: Mode,
    content: usize,
    lead: usize,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
}

impl Grid {
    /// The grid for all `sections` on a screen `limit` columns wide: the widths come from the
    /// content, between the least and the most of each column, and give way when the screen
    /// is too narrow for them.
    pub(super) fn of(sections: &[Section], limit: u16) -> Self {
        let mut widest = Widest::default();
        sections
            .iter()
            .flat_map(|s| &s.rows)
            .for_each(|row| widest.see(row));
        let mode = Mode::of(limit);
        let mut grid = Self {
            mode,
            content: usize::from(limit).saturating_sub(2 * INDENT),
            lead: widest.lead.max(LEAD_MIN),
            a: widest.a.clamp(A.0, A.1),
            b: widest.b.clamp(B.0, if mode.c { B.1 } else { B_SHARED_MAX }),
            c: widest.c.clamp(C.0, C.1),
            d: widest.d.clamp(D.0, D.1),
        };
        grid.shrink();
        grid
    }

    fn shrink(&mut self) {
        while self.x_e() + E_MIN > self.content {
            let (mode, a, b, c, d) = (self.mode, self.a, self.b, self.c, self.d);
            if mode.c && c > C.0 {
                self.c -= 1;
            } else if a > A.0 {
                self.a -= 1;
            } else if mode.d && d > D.0 {
                self.d -= 1;
            } else if b > B.0 {
                self.b -= 1;
            } else {
                break;
            }
        }
    }

    /// Where C is, or would be: the start of a spanning text.
    fn x_span(&self) -> usize {
        self.lead + self.a + GAP + self.b + GAP
    }

    fn x_d(&self) -> usize {
        if self.mode.c {
            self.x_span() + self.c + GAP
        } else {
            self.x_span()
        }
    }

    fn x_e(&self) -> usize {
        if self.mode.d {
            self.x_d() + self.d + GAP
        } else {
            self.x_d()
        }
    }

    /// The rows of the screen that a row of a section takes.
    fn render(&self, row: &Row) -> Vec<Vec<Piece>> {
        match row {
            Row::Table { lead, cells, .. } => vec![self.table(lead, cells)],
            Row::Span(span) => self.span(span),
            Row::Note { lead, text } => {
                let prefix = fit(lead, self.lead);
                self.spanning(prefix, text, true)
            }
            Row::Blank => vec![Vec::new()],
        }
    }

    fn table(&self, lead: &[Piece], c: &Cells) -> Vec<Piece> {
        let gap = || plain(" ".repeat(GAP));
        let mut out = fit(lead, self.lead);
        out.extend(fit(&c.a, self.a));
        out.push(gap());
        out.extend(fit(&c.b, self.b));
        out.push(gap());
        if self.mode.c {
            out.extend(fit(&c.c, self.c));
            out.push(gap());
        }
        if self.mode.d {
            out.extend(fit(&c.d, self.d));
            out.push(gap());
        }
        out.extend(pieces_of(&clip(
            c.e.clone(),
            columns(self.content.saturating_sub(self.x_e())),
        )));
        out
    }

    fn span(&self, span: &Span) -> Vec<Vec<Piece>> {
        let gap = || plain(" ".repeat(GAP));
        let mut prefix = fit(&span.lead, self.lead);
        prefix.extend(fit(&span.a, self.a));
        prefix.push(gap());
        prefix.extend(fit(&span.b, self.b));
        prefix.push(gap());
        self.spanning(prefix, &span.text, span.wrap)
    }

    fn spanning(&self, prefix: Vec<Piece>, text: &[Piece], wrap: bool) -> Vec<Vec<Piece>> {
        let limit = columns(self.content);
        if wrap {
            return hanging(&prefix, text, limit)
                .iter()
                .map(pieces_of)
                .collect();
        }
        let all: Vec<Piece> = prefix.into_iter().chain(text.iter().cloned()).collect();
        vec![pieces_of(&clip(all, limit))]
    }

    /// The lines of `section` on a screen `limit` columns wide: in a box, or under a title
    /// line when the screen is too narrow for a box.
    pub(super) fn section(&self, section: &Section, limit: u16) -> Vec<Line<'static>> {
        let body: Vec<Vec<Piece>> = section.rows.iter().flat_map(|r| self.render(r)).collect();
        if !self.mode.boxed {
            return Self::titled(section, body, limit);
        }
        let edge = dim();
        let box_width = usize::from(limit).saturating_sub(2 * GUTTER as usize);
        let title = pieces_of(&clip(
            section.title.clone(),
            columns(box_width.saturating_sub(5)),
        ));
        let fill = box_width.saturating_sub(cells(&title) + 4);
        let mut top = vec![plain(" "), piece("╭ ", edge)];
        top.extend(title);
        top.extend([
            piece(" ", edge),
            piece("─".repeat(fill), edge),
            piece("╮", edge),
        ]);
        let mut out = vec![line_of(top)];
        for row in body {
            let mut pieces = vec![plain(" "), piece("│ ", edge)];
            pieces.extend(fit(&row, self.content));
            pieces.push(piece(" │", edge));
            out.push(line_of(pieces));
        }
        let bottom = format!("╰{}╯", "─".repeat(box_width.saturating_sub(2)));
        out.push(line_of(vec![plain(" "), piece(bottom, edge)]));
        out
    }

    fn titled(section: &Section, body: Vec<Vec<Piece>>, limit: u16) -> Vec<Line<'static>> {
        let room = columns(usize::from(limit).saturating_sub(GUTTER as usize));
        let mut out = vec![line_of(
            [
                vec![plain(" ")],
                pieces_of(&clip(section.title.clone(), room)),
            ]
            .concat(),
        )];
        for row in body {
            out.push(line_of([vec![plain(" ".repeat(INDENT))], row].concat()));
        }
        out
    }
}

fn columns(cells: usize) -> u16 {
    u16::try_from(cells).unwrap_or(u16::MAX)
}

/// `pieces` cut to `width` cells and filled with blanks up to them.
fn fit(pieces: &[Piece], width: usize) -> Vec<Piece> {
    let mut out = pieces_of(&clip(pieces.to_vec(), columns(width)));
    let used = cells(&out);
    out.push(plain(" ".repeat(width.saturating_sub(used))));
    out
}

fn pieces_of(line: &Line<'_>) -> Vec<Piece> {
    line.spans
        .iter()
        .map(|s| Piece {
            text: s.content.to_string(),
            style: s.style,
        })
        .collect()
}
