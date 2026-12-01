//! What the tests of the renderers share: the looks they render for and the checks on the text.

use crate::term::look::Look;
use crate::view::ui::text::width;

/// A rich look without color: the text of a terminal that has `NO_COLOR`.
pub(super) fn look(width: usize) -> Look {
    Look {
        rich: true,
        color: false,
        width,
    }
}

/// The widths the output is checked at.
pub(super) const WIDTHS: [usize; 3] = [40, 80, 120];

/// Fails the test unless no row of `text` is wider than `columns`, has an escape or has a blank at its end.
#[track_caller]
pub(super) fn assert_fits(text: &str, columns: usize) {
    for row in text.lines() {
        assert!(width(row) <= columns, "{columns} columns: {row:?}\n{text}");
        assert!(!row.contains('\x1b'), "{row:?}");
        assert_eq!(row, row.trim_end(), "a blank at the end of {row:?}");
    }
    assert!(!text.starts_with('\n') && !text.ends_with('\n'), "{text:?}");
}

/// The column (in characters) where `needle` starts in `row`.
pub(super) fn column_of(row: &str, needle: &str) -> Option<usize> {
    row.split_once(needle)
        .map(|(before, _)| before.chars().count())
}
