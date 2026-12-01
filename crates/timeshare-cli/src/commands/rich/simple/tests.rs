use super::*;
use crate::commands::rich::support::{assert_fits, look};

fn render(block: &Block, columns: usize) -> String {
    block.render(&look(columns))
}

#[test]
fn leave_says_what_was_left_or_that_nothing_was() {
    assert_eq!(render(&leave(&[]), 80), "  Nothing to leave.");
    let out = render(&leave(&["demo.api.1.0".into(), "demo.web.1.0".into()]), 80);
    assert_eq!(out, "  ✔ left demo.api.1.0, demo.web.1.0");
}

#[test]
fn hold_says_for_how_long_and_until_when_in_utc() {
    let now = Timestamp(1_000_000);
    let until = now.plus(Duration::from_mins(90)).0;
    let out = render(&hold(until, now), 80);
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows[0], "  ✔ this session counts as live for 1h 30m");
    assert!(rows[1].starts_with("    until 1970-01-01T"), "{out}");
    assert!(rows[1].ends_with("Z (UTC)"), "{out}");
}

#[test]
fn a_note_is_set_or_cleared() {
    assert_eq!(render(&note(true), 80), "  ✔ note set");
    assert_eq!(render(&note(false), 80), "  ✔ note cleared");
}

#[test]
fn sweep_counts_each_kind_and_lists_warnings() {
    let view = SweepView {
        released_sessions: 2,
        reaped: vec!["a".into()],
        killed_orphans: Vec::new(),
        deleted_files: 5,
        warnings: vec!["could not remove x".into()],
    };
    let out = render(&sweep(&view), 80);
    for row in [
        "  ✔ swept",
        "    sessions released  2",
        "    instances reaped   1",
        "    orphans killed     0",
        "    files deleted      5",
        "  ! could not remove x",
    ] {
        assert!(out.lines().any(|r| r == row), "{row}: {out}");
    }
    for columns in [40, 80, 120] {
        assert_fits(&render(&sweep(&view), columns), columns);
    }
}

#[test]
fn init_names_the_file_and_the_next_step() {
    let out = render(&init("/srv/demo/timeshare.toml"), 80);
    assert!(out.starts_with("  ✔ wrote /srv/demo/timeshare.toml"), "{out}");
    assert!(out.ends_with("  try  timeshare doctor"), "{out}");
}
