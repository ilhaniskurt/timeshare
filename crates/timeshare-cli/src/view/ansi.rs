//! The escape filter: one log line (bytes) to styled text. SGR colors and modifiers stay;
//! every other control sequence, C0 and C1 control and DEL is dropped.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use vte::{Params, Parser, Perform};

/// The tab stops of the filter, in columns.
const TAB: usize = 8;

/// A run of text in one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) text: String,
    pub(crate) style: Style,
}

/// The pieces of one line, from the default style. A piece is never empty, and two
/// neighbours never share a style. A line without text has no pieces.
pub(crate) fn styled(line: &[u8]) -> Vec<Piece> {
    if is_printable_ascii(line) {
        return if line.is_empty() {
            Vec::new()
        } else {
            vec![Piece {
                text: String::from_utf8_lossy(line).into_owned(),
                style: Style::default(),
            }]
        };
    }
    // Valid UTF-8 first: `vte` runs a lone byte 0x80..=0x9f as a C1 control, which would
    // drop it, and it drops a sequence that the line cuts off.
    let text = String::from_utf8_lossy(line);
    let mut filter = Filter::default();
    Parser::new().advance(&mut filter, text.as_bytes());
    filter.pieces
}

/// The text of [`styled`] without the styles.
pub(crate) fn plain(line: &[u8]) -> String {
    if is_printable_ascii(line) {
        return String::from_utf8_lossy(line).into_owned();
    }
    styled(line).into_iter().map(|p| p.text).collect()
}

/// Such a line has no escape, no control and no tab: it is its own text.
fn is_printable_ascii(line: &[u8]) -> bool {
    line.iter().all(|b| matches!(b, 0x20..=0x7e))
}

/// The colors and modifiers that SGR has set so far.
#[derive(Default, Clone, Copy)]
struct Sgr {
    fg: Option<Color>,
    bg: Option<Color>,
    modifiers: Modifier,
}

impl Sgr {
    fn style(self) -> Style {
        let mut style = Style::default().add_modifier(self.modifiers);
        if let Some(fg) = self.fg {
            style = style.fg(fg);
        }
        if let Some(bg) = self.bg {
            style = style.bg(bg);
        }
        style
    }

    fn apply(&mut self, code: u16) {
        let modifier = match code {
            0 => return *self = Self::default(),
            1 => Modifier::BOLD,
            2 => Modifier::DIM,
            3 => Modifier::ITALIC,
            4 => Modifier::UNDERLINED,
            7 => Modifier::REVERSED,
            9 => Modifier::CROSSED_OUT,
            22 => return self.modifiers.remove(Modifier::BOLD | Modifier::DIM),
            23 => return self.modifiers.remove(Modifier::ITALIC),
            24 => return self.modifiers.remove(Modifier::UNDERLINED),
            27 => return self.modifiers.remove(Modifier::REVERSED),
            29 => return self.modifiers.remove(Modifier::CROSSED_OUT),
            30..=37 | 90..=97 => return self.fg = basic_color(code),
            39 => return self.fg = None,
            40..=47 | 100..=107 => return self.bg = basic_color(code),
            49 => return self.bg = None,
            _ => return,
        };
        self.modifiers.insert(modifier);
    }
}

/// The color of the codes 30 to 37, 40 to 47, 90 to 97 and 100 to 107.
fn basic_color(code: u16) -> Option<Color> {
    Some(match code % 10 {
        0 if code >= 90 => Color::DarkGray,
        1 if code >= 90 => Color::LightRed,
        2 if code >= 90 => Color::LightGreen,
        3 if code >= 90 => Color::LightYellow,
        4 if code >= 90 => Color::LightBlue,
        5 if code >= 90 => Color::LightMagenta,
        6 if code >= 90 => Color::LightCyan,
        7 if code >= 90 => Color::White,
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        _ => return None,
    })
}

/// A color from the values after 38 or 48: `5;n` or `2;r;g;b` (`2;cs;r;g;b` after colons).
fn extended_color(values: &[u16]) -> Option<Color> {
    let byte = |v: &u16| u8::try_from(*v).ok();
    match values {
        [5, n] => Some(Color::Indexed(byte(n)?)),
        [2, r, g, b] | [2, _, r, g, b] => Some(Color::Rgb(byte(r)?, byte(g)?, byte(b)?)),
        _ => None,
    }
}

#[derive(Default)]
struct Filter {
    pieces: Vec<Piece>,
    sgr: Sgr,
    /// The display column, for the tab stops.
    column: usize,
}

impl Filter {
    fn push(&mut self, text: &str) {
        let style = self.sgr.style();
        match self.pieces.last_mut() {
            Some(last) if last.style == style => last.text.push_str(text),
            _ => self.pieces.push(Piece {
                text: text.to_owned(),
                style,
            }),
        }
    }

    fn set_graphics(&mut self, params: &Params) {
        let list: Vec<&[u16]> = params.iter().collect();
        if list.is_empty() {
            return self.sgr.apply(0);
        }
        let mut at = 0;
        while at < list.len() {
            at += self.set_one(&list[at..]);
        }
    }

    /// Applies the parameter at the head of `rest` and returns how many it used.
    fn set_one(&mut self, rest: &[&[u16]]) -> usize {
        match rest[0] {
            // The colon form: `38:5:n`, with the values in the same parameter.
            [code @ (38 | 48 | 58), values @ ..] if !values.is_empty() => {
                self.set_extended(*code, values);
                1
            }
            // The semicolon form: the values are the next parameters.
            [code @ (38 | 48 | 58)] => {
                let wanted = match rest.get(1) {
                    Some([5]) => 2,
                    Some([2]) => 4,
                    _ => 0,
                };
                let values: Vec<u16> = rest[1..]
                    .iter()
                    .take(wanted)
                    .flat_map(|p| p.iter().copied())
                    .collect();
                self.set_extended(*code, &values);
                1 + wanted.min(rest.len() - 1)
            }
            [4, 0, ..] => {
                self.sgr.apply(24);
                1
            }
            [code, ..] => {
                self.sgr.apply(*code);
                1
            }
            [] => 1,
        }
    }

    /// Sets the color of 38 (text) or 48 (background). 58 (underline) is read and dropped.
    fn set_extended(&mut self, code: u16, values: &[u16]) {
        let Some(color) = extended_color(values) else {
            return;
        };
        match code {
            38 => self.sgr.fg = Some(color),
            48 => self.sgr.bg = Some(color),
            _ => {}
        }
    }
}

impl Perform for Filter {
    fn print(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        let mut buf = [0; 4];
        let text: &str = c.encode_utf8(&mut buf);
        self.column += Span::raw(text).width();
        self.push(text);
    }

    fn execute(&mut self, byte: u8) {
        if byte == b'\t' {
            let fill = TAB - self.column % TAB;
            self.column += fill;
            self.push(&" ".repeat(fill));
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if action == 'm' && intermediates.is_empty() && !ignore {
            self.set_graphics(params);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use ratatui::style::{Color, Modifier, Style};

    /// The pieces of the parser run directly, without the fast path of `styled`.
    fn parsed(line: &[u8]) -> Vec<Piece> {
        let text = String::from_utf8_lossy(line);
        let mut filter = Filter::default();
        Parser::new().advance(&mut filter, text.as_bytes());
        filter.pieces
    }

    fn text_of(pieces: &[Piece]) -> String {
        pieces.iter().map(|p| p.text.as_str()).collect()
    }

    fn piece(text: &str, style: Style) -> Piece {
        Piece {
            text: text.to_owned(),
            style,
        }
    }

    #[test]
    fn sgr_colors_stay() {
        let red = Style::default().fg(Color::Red);
        assert_eq!(
            styled(b"\x1b[31mred\x1b[0m plain"),
            vec![piece("red", red), piece(" plain", Style::default())]
        );
        assert_eq!(
            styled(b"\x1b[92;44mx"),
            vec![piece(
                "x",
                Style::default().fg(Color::LightGreen).bg(Color::Blue)
            )]
        );
        assert_eq!(
            styled(b"\x1b[38;5;200;48;5;17mx"),
            vec![piece(
                "x",
                Style::default()
                    .fg(Color::Indexed(200))
                    .bg(Color::Indexed(17))
            )]
        );
        assert_eq!(
            styled(b"\x1b[38;2;10;20;30mx\x1b[39my"),
            vec![
                piece("x", Style::default().fg(Color::Rgb(10, 20, 30))),
                piece("y", Style::default())
            ]
        );
        assert_eq!(
            styled(b"\x1b[48:2::1:2:3mx"),
            vec![piece("x", Style::default().bg(Color::Rgb(1, 2, 3)))]
        );
    }

    #[test]
    fn sgr_modifiers_come_and_go() {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let both = bold.add_modifier(Modifier::UNDERLINED);
        assert_eq!(
            styled(b"\x1b[1mb\x1b[4mu\x1b[22mn\x1b[m!"),
            vec![
                piece("b", bold),
                piece("u", both),
                piece("n", Style::default().add_modifier(Modifier::UNDERLINED)),
                piece("!", Style::default()),
            ]
        );
        assert_eq!(
            styled(b"\x1b[1;2mx\x1b[22my"),
            vec![
                piece(
                    "x",
                    Style::default().add_modifier(Modifier::BOLD | Modifier::DIM)
                ),
                piece("y", Style::default())
            ]
        );
        // An empty parameter list is a reset.
        assert_eq!(
            styled(b"\x1b[31m\x1b[mx"),
            vec![piece("x", Style::default())]
        );
    }

    #[test]
    fn each_line_starts_with_the_default_style() {
        assert_eq!(
            styled(b"\x1b[31;1mred"),
            vec![piece(
                "red",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            )]
        );
        assert_eq!(styled(b"next"), vec![piece("next", Style::default())]);
    }

    #[test]
    fn broken_colors_change_nothing() {
        for code in [
            &b"\x1b[38;5mx"[..],
            b"\x1b[38;5;999mx",
            b"\x1b[38;2;1;2mx",
            b"\x1b[99mx",
            // The underline color is not kept, and its values are not codes.
            b"\x1b[58;5;1mx",
            b"\x1b[58;2;1;2;3mx",
            b"\x1b[58:5:1mx",
            b"\x1b[58:2::1:2:3mx",
        ] {
            assert_eq!(styled(code), vec![piece("x", Style::default())], "{code:?}");
        }
    }

    #[test]
    fn cursor_and_clear_codes_are_dropped() {
        for code in [
            &b"\x1b[2J"[..],
            b"\x1b[H",
            b"\x1b[1;1H",
            b"\x1b[?25l",
            b"\x1b[K",
            b"\x1b]0;a title\x07",
            b"\x1b]0;a title\x1b\\",
            b"\x1bc",
            b"\x1b7",
            b"\x1bPdata\x1b\\",
        ] {
            let mut line = b"ab".to_vec();
            line.extend_from_slice(code);
            line.extend_from_slice(b"cd");
            assert_eq!(plain(&line), "abcd", "{code:?}");
        }
        assert_eq!(styled(b"\x1b[2J"), Vec::<Piece>::new());
    }

    #[test]
    fn other_csi_codes_do_not_change_the_style() {
        // `J`, `H` and `K` have parameters that look like SGR codes (2, 1, 4, 5).
        for code in [
            &b"\x1b[2J"[..],
            b"\x1b[1;4H",
            b"\x1b[5K",
            b"\x1b[?1m",
            b"\x1b[1 m",
        ] {
            let mut line = b"x".to_vec();
            line.extend_from_slice(code);
            line.push(b'y');
            assert_eq!(
                styled(&line),
                vec![piece("xy", Style::default())],
                "{code:?}"
            );
        }
    }

    #[test]
    fn an_unfinished_escape_at_the_line_end_is_dropped() {
        for tail in [
            &b"\x1b"[..],
            b"\x1b[",
            b"\x1b[3",
            b"\x1b[38;5;",
            b"\x1b]0;title",
        ] {
            let mut line = b"ok".to_vec();
            line.extend_from_slice(tail);
            assert_eq!(plain(&line), "ok", "{tail:?}");
        }
    }

    #[test]
    fn controls_are_dropped() {
        assert_eq!(
            plain("a\u{85}b\u{9b}c\x7fd\x07e\x08f\x0bg".as_bytes()),
            "abcdefg"
        );
    }

    #[test]
    fn invalid_utf8_is_replaced() {
        assert_eq!(plain(b"a\xffb"), "a\u{fffd}b");
        assert_eq!(plain(b"\xc3(x"), "\u{fffd}(x");
        assert_eq!(plain("caf\u{e9}".as_bytes()), "caf\u{e9}");
    }

    #[test]
    fn a_truncated_sequence_at_the_line_end_is_replaced() {
        assert_eq!(plain(b"ab\xc3"), "ab\u{fffd}");
        assert_eq!(plain(b"ab\xe4\xb8"), "ab\u{fffd}");
        assert_eq!(plain(b"\xf0\x9f\x98"), "\u{fffd}");
        assert_eq!(plain(b"\x1b[31mab\xe4"), "ab\u{fffd}");
    }

    #[test]
    fn a_lone_byte_that_looks_like_a_c1_control_is_replaced_and_the_real_one_is_dropped() {
        // The byte 0x85 alone is not UTF-8. The character U+0085 (the bytes c2 85) is a
        // C1 control. `vte` calls `execute` for both, so the filter makes the text valid
        // first: the first is a replacement, the second is dropped.
        assert_eq!(plain(b"a\x85b\x9bc"), "a\u{fffd}b\u{fffd}c");
        assert_eq!(plain("a\u{85}b\u{9b}c".as_bytes()), "abc");
    }

    #[test]
    fn tab_is_expanded_to_eight() {
        assert_eq!(plain(b"a\tb"), "a       b");
        assert_eq!(plain(b"\tx"), "        x");
        assert_eq!(plain(b"12345678\tx"), "12345678        x");
        // Width, not bytes or chars: the wide character takes two columns.
        assert_eq!(plain("\u{4e16}\tx".as_bytes()), "\u{4e16}      x");
        // Escape codes take no column.
        assert_eq!(plain(b"\x1b[31ma\x1b[0m\tb"), "a       b");
    }

    proptest! {
        #[test]
        fn output_has_no_control_chars(line in proptest::collection::vec(any::<u8>(), 0..300)) {
            let text = plain(&line);
            prop_assert!(!text.chars().any(char::is_control), "{text:?}");
        }

        #[test]
        fn output_of_escape_soup_has_no_control_chars(
            parts in proptest::collection::vec(
                prop_oneof![
                    Just(b"\x1b[".to_vec()),
                    Just(b"\x1b]".to_vec()),
                    Just(b"\x1b".to_vec()),
                    Just(b"31;1m".to_vec()),
                    Just(b"\x07".to_vec()),
                    Just(b"\t".to_vec()),
                    Just(b"\xc2\x9b".to_vec()),
                    Just(b"text".to_vec()),
                    proptest::collection::vec(any::<u8>(), 0..4),
                ],
                0..30,
            )
        ) {
            let line = parts.concat();
            prop_assert!(!plain(&line).chars().any(char::is_control));
        }

        #[test]
        fn styled_and_plain_equal_the_parser_on_any_bytes(
            line in proptest::collection::vec(any::<u8>(), 0..300)
        ) {
            prop_assert_eq!(styled(&line), parsed(&line));
            prop_assert_eq!(plain(&line), text_of(&parsed(&line)));
        }

        // The fast path takes only printable ASCII: its text is the parser's.
        #[test]
        fn styled_and_plain_equal_the_parser_on_printable_ascii(line in "[ -~]{0,200}") {
            prop_assert_eq!(styled(line.as_bytes()), parsed(line.as_bytes()));
            prop_assert_eq!(plain(line.as_bytes()), text_of(&parsed(line.as_bytes())));
        }

        #[test]
        fn styled_and_plain_equal_the_parser_on_text_with_escapes(
            line in "[ -~\t]{0,20}(\x1b\\[[0-9;]{0,6}[mJ][ -~]{0,20}){0,4}"
        ) {
            prop_assert_eq!(styled(line.as_bytes()), parsed(line.as_bytes()));
            prop_assert_eq!(plain(line.as_bytes()), text_of(&parsed(line.as_bytes())));
        }

        #[test]
        fn pieces_are_never_empty_and_differ_from_their_neighbour(
            line in proptest::collection::vec(any::<u8>(), 0..300)
        ) {
            let pieces = styled(&line);
            prop_assert!(pieces.iter().all(|p| !p.text.is_empty()));
            prop_assert!(pieces.windows(2).all(|w| w[0].style != w[1].style));
        }
    }
}
