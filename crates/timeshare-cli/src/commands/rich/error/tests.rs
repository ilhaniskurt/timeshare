use super::*;
use crate::view::ui::text::width;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::resolution::{MismatchEntry, MismatchReport};

fn look(width: usize, color: bool) -> Look {
    Look {
        rich: true,
        color,
        width,
    }
}

fn not_ready(log: &[&str]) -> AppError {
    AppError::Readiness {
        service: ServiceName("api".into()),
        outcome: ReadinessOutcome::TimedOut,
        log_tail: log.iter().map(|l| (*l).to_owned()).collect(),
    }
}

fn mismatch() -> AppError {
    AppError::Unresolved {
        reports: vec![MismatchReport {
            service: ServiceName("api".into()),
            candidates: vec![MismatchEntry {
                instance: InstanceId("demo.api.2.0".into()),
                groups: vec!["deps".into()],
                notes: vec![("s-ab12".into(), "editing map SSE".into())],
            }],
        }],
        requested: vec![ServiceName("api".into())],
    }
}

fn rows(text: &str) -> Vec<&str> {
    text.lines().collect()
}

#[test]
fn a_plain_error_is_a_mark_and_its_message() {
    let text = rich_error(
        &AppError::NotFound("no service \"nope\"".into()),
        &look(80, false),
    );
    assert_eq!(text, "  ✖ no service \"nope\"\n");
}

#[test]
fn hints_are_try_rows_under_the_message() {
    let text = rich_error(&mismatch(), &look(100, false));
    let rows = rows(&text);
    assert_eq!(
        rows[0],
        "  ✖ running instances differ from this checkout: api"
    );
    assert!(
        rows.contains(&"    api: demo.api.2.0 differs in deps"),
        "{text}"
    );
    assert!(
        rows.contains(&"      s-ab12: \"editing map SSE\""),
        "{text}"
    );
    assert!(
        rows.contains(&"    try  timeshare up api --shared"),
        "{text}"
    );
    assert!(rows.contains(&"    try  timeshare up api --here"), "{text}");
}

#[test]
fn the_log_tail_sits_behind_a_gutter_without_escape_codes_of_its_own() {
    let text = rich_error(
        &not_ready(&["\x1b[31mboom\x1b[0m", "second"]),
        &look(80, false),
    );
    let rows = rows(&text);
    assert_eq!(rows[0], "  ✖ api did not become ready: timed out");
    assert_eq!(
        rows[1],
        "    a retry on another port may be running; check timeshare ls"
    );
    assert_eq!(rows[2], "    │ boom");
    assert_eq!(rows[3], "    │ second");
    assert!(!text.contains('\x1b'), "{text:?}");
}

#[test]
fn without_a_tail_there_is_no_gutter() {
    let text = rich_error(&not_ready(&[]), &look(80, false));
    assert!(!text.contains('│'), "{text}");
}

#[test]
fn color_marks_the_cross_red_and_dims_the_gutter() {
    crossterm::style::Colored::set_ansi_color_disabled(false);
    let text = rich_error(&not_ready(&["boom"]), &look(80, true));
    assert!(text.contains("\x1b[38;5;1m✖"), "{text:?}");
    assert!(text.contains("\x1b[2m│ "), "{text:?}");
}

#[test]
fn no_row_passes_the_width_at_40_80_and_120() {
    let tail = "a very long line of a compiler that goes on and on and on without end".repeat(2);
    for e in [
        not_ready(&[&tail]),
        mismatch(),
        AppError::Internal(tail.clone()),
    ] {
        for columns in [40, 80, 120] {
            let text = rich_error(&e, &look(columns, false));
            assert!(
                text.lines().all(|row| width(row) <= columns),
                "{columns}: {text}"
            );
        }
    }
}

#[test]
fn the_text_of_a_long_message_is_kept_whole() {
    let message = "the quick brown fox jumps over the lazy dog ".repeat(3);
    let text = rich_error(&AppError::Usage(message.trim().into()), &look(40, false));
    let words: Vec<&str> = text.split_whitespace().filter(|w| *w != "✖").collect();
    assert_eq!(words.join(" "), message.trim());
}

#[test]
fn a_recorded_failure_renders_from_its_code_message_hints_and_text() {
    let e = not_ready(&["boom"]);
    let recorded = DevRunFailure {
        code: e.code().to_owned(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        hint_commands: vec!["timeshare logs api".into()],
        text: "timeshare: api did not become ready: timed out\n  log:\n    boom\n  try: timeshare logs api\n"
            .to_owned(),
    };
    let text = rich_recorded(&recorded, &look(80, false));
    assert_eq!(
        text,
        "  ✖ api did not become ready: timed out\n    │ boom\n    try  timeshare logs api\n"
    );
}

#[test]
fn a_recorded_failure_of_an_unknown_text_keeps_its_lines() {
    let recorded = DevRunFailure {
        code: "internal".into(),
        exit_code: 1,
        message: "the message".into(),
        hint_commands: Vec::new(),
        text: "timeshare other\n  more\n".into(),
    };
    let text = rich_recorded(&recorded, &look(80, false));
    assert_eq!(text, "  ✖ the message\n    more\n");
}
