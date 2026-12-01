use super::*;
use crate::term::look::Look;
use crate::view::ui::text::width;
use timeshare_domain::instance::StopReason;

const PLAIN: Look = Look::PLAIN;
const WIDE: Look = Look {
    rich: true,
    color: false,
    width: 200,
};

fn cell(text: &str) -> Line {
    Line::new().text(Tone::Plain, text)
}

fn text_of(lines: &[Line]) -> Vec<String> {
    lines.iter().map(|l| l.render(&WIDE)).collect()
}

#[test]
fn a_table_aligns_its_columns_and_leaves_the_last_unpadded() {
    let rows = vec![
        vec![cell("api"), cell("ready"), cell("you")],
        vec![cell("frontend"), cell("starting"), cell("alice")],
    ];
    let lines = text_of(&table(&["SERVICE", "STATE", "HELD BY"], rows));
    assert_eq!(
        lines,
        [
            "SERVICE   STATE     HELD BY",
            "api       ready     you",
            "frontend  starting  alice",
        ]
    );
}

#[test]
fn a_table_measures_in_display_cells() {
    let rows = vec![vec![cell("日本"), cell("x")], vec![cell("ab"), cell("y")]];
    let lines = text_of(&table(&["A", "B"], rows));
    assert_eq!(lines[0], "A     B");
    assert_eq!(lines[1], "日本  x");
    assert_eq!(lines[2], "ab    y");
}

#[test]
fn a_row_with_fewer_cells_ends_early_and_a_longer_row_widens_the_table() {
    let rows = vec![
        vec![cell("one")],
        vec![cell("two"), cell("b"), cell("extra")],
    ];
    let lines = text_of(&table(&["A", "B"], rows));
    assert_eq!(lines, ["A    B", "one", "two  b  extra"]);
}

#[test]
fn a_table_without_rows_is_its_header() {
    assert_eq!(text_of(&table(&["A", "B"], Vec::new())), ["A  B"]);
}

#[test]
fn a_cell_keeps_its_own_tone() {
    let rows = vec![vec![Line::new().text(Tone::Good, "ready"), cell("x")]];
    let lines = table(&["S", "T"], rows);
    let look = Look {
        color: true,
        ..WIDE
    };
    crossterm::style::Colored::set_ansi_color_disabled(false);
    assert!(
        lines[1]
            .render(&look)
            .starts_with("\x1b[38;5;2mready\x1b[0m")
    );
}

#[test]
fn a_section_is_a_bold_title() {
    assert_eq!(section("Install").render(&PLAIN), "Install");
    assert_eq!(section("Install").width(), 7);
}

#[test]
fn the_marks_are_one_cell_each() {
    let marks = [mark::ok(), mark::fail(), mark::warn(), mark::pending()];
    let text: Vec<String> = marks.iter().map(|m| m.render(&PLAIN)).collect();
    assert_eq!(text, ["✔", "✖", "!", "○"]);
    assert!(marks.iter().all(|m| m.width() == 1));
}

#[test]
fn the_spinner_turns_through_ten_frames_and_starts_again() {
    let frames: Vec<String> = (0..11).map(|n| mark::spinner(n).render(&PLAIN)).collect();
    assert_eq!(frames[0], frames[10]);
    let mut distinct = frames[..10].to_vec();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 10);
    assert!(frames.iter().all(|f| width(f) == 1));
}

#[test]
fn a_state_is_a_dot_and_its_word_in_the_color_of_the_viewer() {
    crossterm::style::Colored::set_ansi_color_disabled(false);
    let look = Look {
        color: true,
        ..WIDE
    };
    let green = state_line(InstanceState::Ready, None).render(&look);
    assert_eq!(without_resets(&green), "● ready");
    assert!(green.contains("\x1b[38;5;2m●"), "{green:?}");
    let yellow = state_line(InstanceState::Starting, None).render(&look);
    assert!(yellow.contains("\x1b[38;5;3m●"), "{yellow:?}");
    assert!(
        state_line(InstanceState::Restarting, None)
            .render(&look)
            .contains("\x1b[38;5;3m")
    );
    let red = state_line(InstanceState::Crashed, Some(1)).render(&look);
    assert!(red.contains("\x1b[38;5;1m●"), "{red:?}");
    assert_eq!(without_resets(&red), "● crashed (exit 1)");
    let stopped = InstanceState::Stopped {
        reason: StopReason::Requested,
    };
    let grey = state_line(stopped, None).render(&look);
    assert!(grey.contains("\x1b[38;5;8m●"), "{grey:?}");
    assert!(without_resets(&grey).starts_with("● stopped ("), "{grey:?}");
}

fn without_resets(s: &str) -> String {
    let mut out = String::new();
    let mut in_escape = false;
    for c in s.chars() {
        match (in_escape, c) {
            (false, '\x1b') => in_escape = true,
            (true, 'm') => in_escape = false,
            (true, _) => {}
            (false, _) => out.push(c),
        }
    }
    out
}

#[test]
fn a_bar_shows_done_tip_and_rest() {
    let text = |done, total, cells| bar(done, total, cells).render(&PLAIN);
    assert_eq!(text(214, 331, 15), "━━━━━━━━━╸─────");
    assert_eq!(text(0, 10, 4), "────");
    assert_eq!(text(5, 10, 4), "━━╸─");
    assert_eq!(text(10, 10, 4), "━━━━");
    assert_eq!(text(11, 10, 4), "━━━━");
    assert_eq!(text(1, 100, 4), "╸───");
    assert_eq!(text(3, 0, 4), "────");
    assert_eq!(text(5, 10, 0), "");
}

#[test]
fn a_bar_of_a_big_count_does_not_overflow() {
    let line = bar(u64::MAX - 1, u64::MAX, 10);
    assert_eq!(line.width(), 10);
}

#[test]
fn a_bar_is_always_as_wide_as_asked() {
    for (done, total, cells) in [(0, 0, 0), (1, 3, 7), (2, 3, 7), (3, 3, 7), (9, 3, 7)] {
        assert_eq!(bar(done, total, cells).width(), cells, "{done}/{total}");
    }
}

#[test]
fn a_path_under_home_starts_with_a_tilde() {
    let home = Path::new("/home/ilhan");
    let cases = [
        ("/home/ilhan/source/rota", "~/source/rota"),
        ("/home/ilhan", "~"),
        ("/home/ilhanx/a", "/home/ilhanx/a"),
        ("/srv/rota", "/srv/rota"),
    ];
    for (path, shown) in cases {
        assert_eq!(under_home(Path::new(path), Some(home)), shown, "{path}");
    }
}

#[test]
fn a_path_stays_as_it_is_without_a_home_or_with_a_home_of_root() {
    assert_eq!(under_home(Path::new("/a/b"), None), "/a/b");
    assert_eq!(under_home(Path::new("/a/b"), Some(Path::new("/"))), "/a/b");
}

#[test]
fn a_grid_is_a_table_without_a_header() {
    let rows = vec![vec![cell("a"), cell("long")], vec![cell("bbb"), cell("x")]];
    assert_eq!(text_of(&grid(rows)), ["a    long", "bbb  x"]);
    assert_eq!(grid(Vec::new()).len(), 0);
}

fn column(header: &'static str, keep: u8, cells: &[&str]) -> Column {
    Column::new(header, keep, cells.iter().map(|c| cell(c)).collect())
}

fn three() -> Vec<Column> {
    vec![
        column("NAME", ALWAYS, &["api", "web"]),
        column("NOTE", 1, &["aaaaaaaaaa", "b"]),
        column("MORE", 2, &["cccccccccc", "d"]),
    ]
}

#[test]
fn a_table_that_fits_keeps_every_column() {
    let fitted = fit(three(), true, 80);
    let lines = text_of(&fitted.lines);
    assert_eq!(lines[0], "NAME  NOTE        MORE");
    assert_eq!(lines[1], "api   aaaaaaaaaa  cccccccccc");
    assert_eq!(fitted.kept, ["NAME", "NOTE", "MORE"]);
}

#[test]
fn the_least_important_column_goes_first_and_one_that_is_always_kept_stays() {
    let fitted = fit(three(), true, 20);
    assert_eq!(
        text_of(&fitted.lines),
        ["NAME  MORE", "api   cccccccccc", "web   d"]
    );
    assert_eq!(fitted.kept, ["NAME", "MORE"]);
    let narrow = fit(three(), true, 5);
    assert_eq!(text_of(&narrow.lines), ["NAME", "api", "web"]);
    assert_eq!(narrow.kept, ["NAME"]);
}

#[test]
fn a_column_with_a_compact_form_shows_it_before_it_goes() {
    let columns = || {
        vec![
            column("NAME", ALWAYS, &["api"]),
            column("STATE", 1, &["● starting"]).compact("", vec![cell("●")]),
        ]
    };
    assert_eq!(
        text_of(&fit(columns(), true, 30).lines)[1],
        "api   ● starting"
    );
    let compact = fit(columns(), true, 8);
    assert_eq!(text_of(&compact.lines)[1], "api   ●");
    assert_eq!(compact.kept, ["NAME", ""]);
    let gone = fit(columns(), true, 4);
    assert_eq!(text_of(&gone.lines)[1], "api");
    assert_eq!(gone.kept, ["NAME"]);
}

#[test]
fn a_header_counts_in_the_width_of_its_column_only_when_the_table_has_one() {
    let columns = |text: &'static str| vec![column("A-LONG-HEADER", ALWAYS, &[text])];
    assert_eq!(fit(columns("x"), true, 80).lines[0].width(), 13);
    assert_eq!(fit(columns("x"), false, 80).lines[0].width(), 1);
}

#[test]
fn a_state_word_is_a_dot_in_its_color() {
    crossterm::style::Colored::set_ansi_color_disabled(false);
    let look = Look {
        color: true,
        ..WIDE
    };
    for (word, code) in [
        ("ready", "38;5;2"),
        ("starting", "38;5;3"),
        ("restarting", "38;5;3"),
        ("crashed", "38;5;1"),
        ("stopped", "38;5;8"),
        ("stopping", "38;5;8"),
    ] {
        let shown = state_word_line(word).render(&look);
        assert!(
            shown.contains(&format!("\x1b[{code}m●")),
            "{word}: {shown:?}"
        );
        assert_eq!(without_resets(&shown), format!("● {word}"));
    }
}
