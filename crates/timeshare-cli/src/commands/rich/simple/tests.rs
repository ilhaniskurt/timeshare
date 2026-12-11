use super::*;
use crate::commands::leave::{KeptView, LingeringView};
use crate::commands::rich::support::{assert_fits, look};
use timeshare_app::testing::TestResult;

fn render(block: &Block, columns: usize) -> String {
    block.render(&look(columns))
}

fn view(left: &[&str]) -> LeaveView {
    let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
    LeaveView {
        left: ids(left),
        stopped: Vec::new(),
        kept: Vec::new(),
        lingering: Vec::new(),
        warnings: Vec::new(),
    }
}

const NOW: Timestamp = Timestamp(1_000_000);

#[test]
fn leave_says_what_was_left_or_that_nothing_was() {
    assert_eq!(render(&leave(&view(&[]), NOW), 80), "  Nothing to leave.");
    let out = render(&leave(&view(&["demo.api.1.0", "demo.web.1.0"]), NOW), 80);
    assert_eq!(out, "  ✔ left demo.api.1.0, demo.web.1.0");
}

#[test]
fn leave_now_shows_what_stops_and_who_keeps_the_rest_up() {
    let mut v = view(&["demo.api.1.0", "demo.web.1.0"]);
    v.stopped = vec!["demo.api.1.0".into()];
    v.kept = vec![KeptView {
        instance: "demo.web.1.0".into(),
        holders: vec!["s-ab12".into(), "alice".into()],
        reason: None,
    }];
    let out = render(&leave(&v, NOW), 80);
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows[0], "  ✔ left demo.api.1.0, demo.web.1.0", "{out}");
    assert_eq!(rows[1], "  ✔ stopping demo.api.1.0", "{out}");
    assert!(rows[2].contains("demo.web.1.0"), "{out}");
    assert!(out.contains("held by s-ab12, alice"), "{out}");
}

#[test]
fn leave_now_shows_the_reason_of_an_instance_that_did_not_stop() {
    let mut v = view(&["demo.api.1.0"]);
    v.kept = vec![KeptView {
        instance: "demo.api.1.0".into(),
        holders: Vec::new(),
        reason: Some("demo.api.1.0 is still stopping".into()),
    }];
    v.warnings = vec!["demo.api.1.0 is still stopping".into()];
    let out = render(&leave(&v, NOW), 80);
    assert!(out.contains("not stopped: demo.api.1.0 is still stopping"), "{out}");
    assert!(!out.contains("held by"), "{out}");
}

#[test]
fn a_kept_entry_has_a_reason_in_json_only_when_the_stop_did_not_happen() -> TestResult {
    let held = serde_json::to_value(KeptView {
        instance: "demo.web.1.0".into(),
        holders: vec!["s-ab12".into()],
        reason: None,
    })?;
    assert_eq!(
        held,
        serde_json::json!({"instance": "demo.web.1.0", "holders": ["s-ab12"]})
    );
    let stuck = serde_json::to_value(KeptView {
        instance: "demo.api.1.0".into(),
        holders: Vec::new(),
        reason: Some("demo.api.1.0 is still stopping".into()),
    })?;
    assert_eq!(
        stuck,
        serde_json::json!({
            "instance": "demo.api.1.0",
            "holders": [],
            "reason": "demo.api.1.0 is still stopping"
        })
    );
    Ok(())
}

#[test]
fn leave_shows_what_lingers_and_for_how_long() {
    let mut v = view(&["demo.api.1.0"]);
    v.lingering = vec![LingeringView {
        instance: "demo.api.1.0".into(),
        port: 3001,
        until: NOW.plus(Duration::from_secs(119)).0,
    }];
    let out = render(&leave(&v, NOW), 80);
    assert!(out.contains("demo.api.1.0"), "{out}");
    assert!(out.contains("port 3001") && out.contains("1m 59s"), "{out}");
}

#[test]
fn leave_rows_fit_a_narrow_terminal() {
    let mut v = view(&["demo.api.1.0", "demo.web.1.0", "demo.worker.1.0"]);
    v.stopped = vec!["demo.api.1.0".into()];
    v.kept = vec![KeptView {
        instance: "demo.web.1.0".into(),
        holders: vec!["a-long-session-label".into(), "another-long-label".into()],
        reason: None,
    }];
    v.lingering = vec![LingeringView {
        instance: "demo.worker.1.0".into(),
        port: 3002,
        until: NOW.plus(Duration::from_mins(2)).0,
    }];
    v.warnings = vec!["could not notify the supervisor of demo.api.1.0: boom".into()];
    for columns in [40, 80, 120] {
        assert_fits(&render(&leave(&v, NOW), columns), columns);
    }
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
