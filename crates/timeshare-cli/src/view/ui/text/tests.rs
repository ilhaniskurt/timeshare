use super::*;
use ratatui::style::Style;
use ratatui::text::Line;
use std::time::Duration;

#[test]
fn short_times_are_seconds_then_minutes_then_hours() {
    let cases = [
        (0, "0s"),
        (42, "42s"),
        (59, "59s"),
        (60, "1m"),
        (300, "5m"),
        (3_540, "59m"),
        (3_600, "1h 0m"),
        (72 * 60, "1h 12m"),
        (718 * 60, "11h 58m"),
    ];
    for (secs, text) in cases {
        assert_eq!(short(Duration::from_secs(secs)), text, "{secs} s");
    }
}

#[test]
fn a_time_left_reads_like_the_help_of_the_session() {
    use timeshare_app::usecases::project_view::TimeLeft;
    let m = |n| Duration::from_mins(n);
    assert_eq!(time_left(TimeLeft::HumanExpiry(m(718))), "11h 58m left");
    assert_eq!(time_left(TimeLeft::Hold(m(22))), "hold 22m left");
    assert_eq!(time_left(TimeLeft::Park(m(18))), "parks in 18m");
}

#[test]
fn an_age_is_the_short_time_and_ago() {
    assert_eq!(ago(Duration::from_mins(3)), "3m ago");
    assert_eq!(ago(Duration::from_secs(42)), "42s ago");
}

fn rows_of(lines: &[Line<'_>]) -> Vec<String> {
    lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn a_prefix_that_leaves_no_room_is_wrapped_with_the_rest() {
    let label = "L".repeat(60);
    let prefix = [piece(label.clone(), Style::default()), plain("  ")];
    let rest = [plain("live · hold 22m left")];
    let rows = rows_of(&hanging(&prefix, &rest, 40));
    assert!(rows.iter().all(|r| width(r) <= 40), "{rows:?}");
    let joined: String = rows.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ");
    assert!(
        joined.contains(&label) || joined.replace(' ', "").contains(&label),
        "{rows:?}"
    );
    assert!(
        joined.replace(' ', "").contains("live·hold22mleft"),
        "{rows:?}"
    );
    assert!(rows.len() <= 4, "{rows:?}");
}

#[test]
fn a_prefix_that_leaves_room_hangs() {
    let prefix = [piece("abc", Style::default()), plain("  ")];
    let rest = [plain("one two three four five six")];
    let rows = rows_of(&hanging(&prefix, &rest, 20));
    assert_eq!(rows[0], "abc  one two three");
    assert_eq!(rows[1], "     four five six");
}

#[test]
fn a_hanging_text_breaks_at_blanks_and_cuts_only_a_word_that_is_too_long() {
    let prefix = [plain("ab ")];
    let rest = [plain("xx yyyyyyyyyyyyyyy z")];
    let rows = rows_of(&hanging(&prefix, &rest, 16));
    assert_eq!(rows, ["ab xx", "   yyyyyyyyyyyyy", "   yy z"]);
    // The rows after the first never start with a blank.
    for row in &rows[1..] {
        let rest: String = row.chars().skip(3).collect();
        assert!(!rest.starts_with(' '), "{row:?}");
    }
}

#[test]
fn width_counts_clusters_not_chars() {
    assert_eq!(width("abc"), 3);
    assert_eq!(width("漢字"), 4);
    assert_eq!(width("❤\u{fe0f}"), 2);
    assert_eq!(width("e\u{301}"), 1);
}

#[test]
fn pad_fills_display_cells_not_chars() {
    assert_eq!(pad("漢字", 6), "漢字  ");
    assert_eq!(pad("api", 6), "api   ");
    assert_eq!(pad("toolong", 3), "toolong");
}

#[test]
fn clip_cuts_at_the_width_and_says_so() {
    let line = clip(vec![plain("hello "), plain("world")], 8);
    assert_eq!(rows_of(&[line]), ["hello w…"]);
    let whole = clip(vec![plain("hello")], 5);
    assert_eq!(rows_of(&[whole]), ["hello"]);
    let wide = clip(vec![plain("漢字漢")], 4);
    assert_eq!(rows_of(&[wide]), ["漢…"]);
}

#[test]
fn control_characters_become_spaces() {
    assert_eq!(clean("a\nb\tc\x1b[0m"), "a b c [0m");
    assert_eq!(plain("x\ny").text, "x y");
}

#[test]
fn a_blank_run_that_does_not_fit_makes_no_row() {
    let rows = |text: &str, limit| {
        rows_of(
            &wrap_words(&[plain(text)], limit, limit)
                .into_iter()
                .map(line_of)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(rows("abcde fghij ", 11), ["abcde fghij"]);
    assert_eq!(rows("abcde fghij      ", 11), ["abcde fghij"]);
    // A long run of blanks at the start is dropped, not cut into rows of blanks.
    assert_eq!(rows(&format!("{}x", " ".repeat(30)), 11), ["x"]);
    assert_eq!(rows("abcde  fghij", 11), ["abcde", "fghij"]);
    assert_eq!(rows("abcde fghijk lmn ", 11), ["abcde", "fghijk lmn "]);
    // A blank run that does not fit still separates the words.
    assert_eq!(rows("a  b", 2), ["a", "b"]);
    // Blanks that fit stay: a text that fills the row with its last blank is one row.
    assert_eq!(rows("abcde fghi ", 11), ["abcde fghi "]);
    for text in ["", " ", "   ", "a ", " a"] {
        for limit in 1..6 {
            assert!(
                wrap_words(&[plain(text)], limit, limit)
                    .iter()
                    .all(|r| !r.is_empty() || text.trim().is_empty()),
                "{text:?} {limit}"
            );
        }
    }
}

#[test]
fn no_wrapped_row_is_empty_unless_the_text_is() {
    for limit in 1..14_u16 {
        for text in ["ab cd ef gh ", "abcdefghijklm ", "a  b   c    d", " x y z "] {
            let rows = wrap_words(&[plain(text)], limit, limit);
            assert!(
                rows.iter().all(|r| !r.is_empty()),
                "{text:?} at {limit}: {rows:?}"
            );
            assert!(
                rows.iter().all(|r| cells(r) <= usize::from(limit).max(1)),
                "{text:?} at {limit}"
            );
        }
    }
}

#[test]
fn the_first_row_of_a_word_wrap_can_be_wider_than_the_others() {
    let rows = wrap_words(&[plain("one two three four five")], 13, 8);
    let text: Vec<String> = rows
        .iter()
        .map(|r| r.iter().map(|p| p.text.as_str()).collect())
        .collect();
    assert_eq!(text, ["one two three", "four", "five"]);
}
