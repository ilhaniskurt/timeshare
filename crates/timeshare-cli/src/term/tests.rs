use super::*;
use crate::view::ui::text::width;
use proptest::prelude::*;

const COLOR: Look = Look {
    rich: true,
    color: true,
    width: 40,
};
const NO_COLOR: Look = Look {
    rich: true,
    color: false,
    width: 40,
};

/// The environment of a developer can say `NO_COLOR`, which crossterm reads on its own.
fn ink_on() {
    crossterm::style::Colored::set_ansi_color_disabled(false);
}

/// `s` without the SGR that this module writes. Any other escape stays in the text.
fn without_sgr(s: &str) -> String {
    let mut parts = s.split('\x1b');
    let mut out = parts.next().unwrap_or("").to_owned();
    for part in parts {
        let after = part
            .strip_prefix('[')
            .and_then(|rest| rest.split_once('m'))
            .filter(|(params, _)| params.chars().all(|c| c.is_ascii_digit() || c == ';'));
        if let Some((_, text)) = after {
            out.push_str(text);
        } else {
            out.push('\x1b');
            out.push_str(part);
        }
    }
    out
}

#[test]
fn every_tone_is_found_again_by_its_style() {
    for tone in Tone::ALL {
        assert_eq!(Tone::of(tone.style()), tone);
    }
}

#[test]
fn a_line_without_color_is_its_text() {
    let line = Line::new()
        .text(Tone::Good, "ok")
        .text(Tone::Plain, " ")
        .text(Tone::Bold, "api");
    assert_eq!(line.render(&NO_COLOR), "ok api");
}

#[test]
fn a_line_with_color_wraps_each_toned_piece_in_sgr_and_a_reset() {
    ink_on();
    let line = Line::new()
        .text(Tone::Good, "ok")
        .text(Tone::Plain, " plain");
    assert_eq!(line.render(&COLOR), "\x1b[38;5;2mok\x1b[0m plain");
}

#[test]
fn the_tones_use_named_colors_bold_and_dim() {
    ink_on();
    let sgr_of = |tone| Line::new().text(tone, "x").render(&COLOR);
    assert_eq!(sgr_of(Tone::Good), "\x1b[38;5;2mx\x1b[0m");
    assert_eq!(sgr_of(Tone::Warn), "\x1b[38;5;3mx\x1b[0m");
    assert_eq!(sgr_of(Tone::Bad), "\x1b[38;5;1mx\x1b[0m");
    assert_eq!(sgr_of(Tone::Info), "\x1b[38;5;6mx\x1b[0m");
    assert_eq!(sgr_of(Tone::Bold), "\x1b[1mx\x1b[0m");
    assert_eq!(sgr_of(Tone::Dim), "\x1b[2mx\x1b[0m");
}

#[test]
fn control_characters_of_outside_text_become_blanks() {
    ink_on();
    let line = Line::new().text(Tone::Plain, "a\x1b[31mb\nc\r\x07d");
    let text = line.render(&COLOR);
    assert!(!text.contains('\x1b') && !text.contains('\n') && !text.contains('\r'));
    assert!(without_sgr(&text).contains("a [31mb c  d"), "{text:?}");
}

#[test]
fn a_long_line_is_cut_with_an_ellipsis_inside_the_width() {
    let look = Look {
        width: 5,
        ..NO_COLOR
    };
    assert_eq!(
        Line::new().text(Tone::Plain, "abcdefgh").render(&look),
        "abcd…"
    );
    assert_eq!(
        Line::new().text(Tone::Plain, "abcde").render(&look),
        "abcde"
    );
}

#[test]
fn a_wide_character_is_never_cut_in_two() {
    let look = Look {
        width: 5,
        ..NO_COLOR
    };
    let text = Line::new().text(Tone::Plain, "日本語日本語").render(&look);
    assert_eq!(text, "日本…");
    assert!(width(&text) <= 5);
}

#[test]
fn a_cut_line_keeps_the_tone_of_what_is_left() {
    ink_on();
    let look = Look { width: 6, ..COLOR };
    let line = Line::new()
        .text(Tone::Good, "ok")
        .text(Tone::Dim, "a long dim tail");
    let text = line.render(&look);
    assert_eq!(without_sgr(&text), "oka l…");
    assert!(text.starts_with("\x1b[38;5;2mok\x1b[0m\x1b[2m"), "{text:?}");
}

#[test]
fn a_width_of_one_still_draws_without_a_panic() {
    let look = Look {
        width: 1,
        ..NO_COLOR
    };
    assert_eq!(Line::new().text(Tone::Plain, "abc").render(&look), "…");
    assert_eq!(Line::new().render(&look), "");
}

#[test]
fn wrapped_rows_lose_no_text_and_hang_by_the_indent() {
    let look = Look {
        width: 12,
        ..NO_COLOR
    };
    let words = "the quick brown fox jumps over the lazy dog";
    let rows = Line::new()
        .text(Tone::Plain, words)
        .render_wrapped(&look, 2);
    assert!(rows.len() > 1);
    assert!(rows.iter().all(|r| width(r) <= 12), "{rows:?}");
    assert!(rows[1..].iter().all(|r| r.starts_with("  ")), "{rows:?}");
    let letters = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    assert_eq!(letters(&rows.concat()), letters(words));
}

#[test]
fn wrapped_rows_break_at_blanks_and_a_long_word_is_cut_inside() {
    let look = Look {
        width: 12,
        ..NO_COLOR
    };
    let rows = Line::new()
        .text(Tone::Plain, "the quick brown fox")
        .render_wrapped(&look, 2);
    assert_eq!(rows, ["the quick", "  brown fox"]);
    let rows = Line::new()
        .text(Tone::Plain, "see /very/long/path/to/a/file now")
        .render_wrapped(&look, 2);
    assert_eq!(rows, ["see", "  /very/long", "  /path/to/a", "  /file now"]);
}

#[test]
fn a_wrapped_indent_wider_than_the_width_is_cut_down() {
    let look = Look {
        width: 4,
        ..NO_COLOR
    };
    let rows = Line::new()
        .text(Tone::Plain, "abcdefghij")
        .render_wrapped(&look, 9);
    assert!(rows.iter().all(|r| width(r) <= 4), "{rows:?}");
    assert_eq!(rows.concat().replace(' ', ""), "abcdefghij");
}

#[test]
fn a_line_that_has_no_text_wraps_to_one_empty_row() {
    assert_eq!(Line::new().render_wrapped(&NO_COLOR, 2), [String::new()]);
}

fn lines() -> impl Strategy<Value = Line> {
    let piece = (0..Tone::ALL.len(), any::<String>());
    proptest::collection::vec(piece, 0..6).prop_map(|pieces| {
        pieces
            .into_iter()
            .fold(Line::new(), |line, (n, text)| line.text(Tone::ALL[n], text))
    })
}

/// Lines of the text that logs and names hold: letters, wide and combining characters, emoji,
/// blanks and control characters. The row breaks of `wrap_hanging` are by the clusters of
/// ratatui, which for some rare scripts (marks that follow a mark) measure differently than the
/// row as a whole.
fn tame_lines() -> impl Strategy<Value = Line> {
    let piece = (
        0..Tone::ALL.len(),
        "[a-zA-Z0-9 \\t\\n\u{1b}\\[;m日本語é\u{301}😀-]{0,40}",
    );
    proptest::collection::vec(piece, 0..6).prop_map(|pieces| {
        pieces
            .into_iter()
            .fold(Line::new(), |line, (n, text)| line.text(Tone::ALL[n], text))
    })
}

proptest! {
    #[test]
    fn a_rendered_line_fits_its_width_and_holds_only_our_sgr(
        line in lines(),
        cols in 1usize..60,
        color in any::<bool>(),
    ) {
        ink_on();
        let look = Look { rich: true, color, width: cols };
        let text = line.render(&look);
        let bare = without_sgr(&text);
        prop_assert!(width(&bare) <= cols, "{text:?} in {cols}");
        prop_assert!(!bare.chars().any(char::is_control), "{text:?}");
        if !color {
            prop_assert_eq!(&bare, &text);
        }
    }

    #[test]
    fn wrapped_rows_fit_their_width_and_hold_only_our_sgr(
        line in tame_lines(),
        cols in 2usize..60,
        indent in 0usize..8,
    ) {
        ink_on();
        let look = Look { rich: true, color: true, width: cols };
        for row in line.render_wrapped(&look, indent) {
            let bare = without_sgr(&row);
            prop_assert!(width(&bare) <= cols, "{row:?} in {cols}");
            prop_assert!(!bare.chars().any(char::is_control), "{row:?}");
        }
    }
}
