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
        released: Vec::new(),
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
        variant: None,
        with_env: false,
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

fn released_failure() -> AppError {
    AppError::Readiness {
        service: ServiceName("web".into()),
        outcome: ReadinessOutcome::TimedOut,
        log_tail: vec!["boom".into()],
        released: vec![timeshare_app::error::Released {
            service: ServiceName("api".into()),
            instance: InstanceId("demo.api.1.0".into()),
            stops_at: None,
            failed: false,
        }],
    }
}

#[test]
fn what_a_failed_up_released_is_a_detail_row_and_not_a_second_message() {
    let text = rich_error(&released_failure(), &look(80, false));
    assert_eq!(
        text,
        "  ✖ web did not become ready: timed out\n    api stays up: other sessions hold it\n    \
         a retry on another port may be running; check timeshare ls\n    │ boom\n"
    );
}

#[test]
fn a_recorded_failure_that_released_something_shows_it_once() {
    let e = released_failure();
    let recorded = DevRunFailure {
        code: e.code().to_owned(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        hint_commands: Vec::new(),
        text: crate::commands::up::up_error_text(&e),
    };
    assert_eq!(
        rich_recorded(&recorded, &look(80, false)),
        rich_error(&e, &look(80, false))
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

#[test]
fn a_not_found_error_is_a_sentence_and_says_where_to_look() {
    let text = rich_error(
        &AppError::NotFound("service 'nope'".into()),
        &look(100, false),
    );
    assert_eq!(
        text,
        "  ✖ service 'nope' was not found\n    try  timeshare ls\n"
    );
    let sentence = rich_error(
        &AppError::NotFound("no instance of api to stop".into()),
        &look(100, false),
    );
    assert_eq!(
        sentence,
        "  ✖ no instance of api to stop\n    try  timeshare ls\n"
    );
    let other = rich_error(
        &AppError::NotFound("no claim to annotate".into()),
        &look(100, false),
    );
    assert_eq!(other, "  ✖ no claim to annotate\n");
}

#[test]
fn a_not_found_error_keeps_its_plain_text_and_hints() {
    let e = AppError::NotFound("service 'nope'".into());
    assert_eq!(crate::output::error_text(&e), "timeshare: service 'nope'\n");
    assert_eq!(e.hint_commands(), Vec::<String>::new());
    assert_eq!(e.to_string(), "service 'nope'");
}

#[test]
fn a_message_of_several_lines_keeps_them_and_the_blanks_of_each() {
    let e = AppError::Internal("bad toml at line 3\n  x = \n      ^ expected a value".into());
    let text = rich_error(&e, &look(100, false));
    assert_eq!(
        text,
        "  ✖ bad toml at line 3\n      x =\n          ^ expected a value\n"
    );
}

#[test]
fn a_long_row_of_the_log_has_the_gutter_on_every_row_and_a_command_is_never_broken() {
    let tail = "word ".repeat(30);
    let text = rich_error(&not_ready(&[tail.trim()]), &look(40, false));
    let gutter: Vec<&str> = text.lines().filter(|r| r.contains('│')).collect();
    assert!(gutter.len() > 2, "{text}");
    let after: Vec<&str> = text
        .lines()
        .skip_while(|r| !r.contains('│'))
        .take_while(|r| r.contains('│'))
        .collect();
    assert_eq!(after.len(), gutter.len(), "{text}");
    let long = AppError::AgentSession {
        instead: "a-very-long-command-name-that-passes-forty-columns",
    };
    let text = rich_error(&long, &look(40, false));
    assert!(
        text.contains("    try  timeshare a-very-long-command-name-that-passes-forty-columns\n"),
        "{text}"
    );
}

#[test]
fn error_for_picks_the_text_by_the_look() {
    let e = AppError::NotFound("service 'x'".into());
    let plain = |e: &AppError| format!("plain {e}");
    assert_eq!(error_for(&Look::PLAIN, &e, plain), "plain service 'x'");
    assert!(error_for(&look(80, false), &e, plain).starts_with("  ✖ "));
}

fn cargo_failure() -> AppError {
    AppError::External {
        tool: "cargo".into(),
        message: "exited with exit status: 101\n   Compiling a v1.0.0\nerror[E0425]: cannot find `x` in this scope\n --> src/lib.rs:1:1\n  |\n1 | x\n  | ^ not found\n\nerror[E0308]: mismatched types\n --> src/lib.rs:5:1\n\nerror: could not compile `a`".into(),
    }
}

#[test]
fn a_failure_of_cargo_has_the_first_error_line_as_its_headline_and_the_rest_below() {
    let text = rich_error(&cargo_failure(), &look(80, false));
    let rows = rows(&text);
    assert_eq!(
        rows[0], "  ✖ error[E0425]: cannot find `x` in this scope",
        "{text}"
    );
    assert!(
        rows.contains(&"    Compiling a v1.0.0") || rows.iter().any(|r| r.contains("Compiling a")),
        "{text}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("error: could not compile `a`")),
        "{text}"
    );
    assert!(rows.iter().any(|r| r.contains("^ not found")), "{text}");
}

#[test]
fn the_blank_line_between_two_diagnostics_stays_and_none_starts_or_ends_the_rows() {
    let text = rich_error(&cargo_failure(), &look(80, false));
    let rows = rows(&text);
    let mismatched = rows.iter().position(|r| r.contains("E0308")).unwrap_or(0);
    assert_eq!(rows[mismatched - 1], "", "{text}");
    assert_ne!(rows.last().copied(), Some(""), "{text}");
    assert!(!rows[1].is_empty(), "{text}");
}

#[test]
fn a_message_without_an_error_line_is_as_it_was() {
    let e = AppError::External {
        tool: "claude".into(),
        message: "no network\nsecond line".into(),
    };
    let text = rich_error(&e, &look(80, false));
    assert!(text.starts_with("  ✖ claude: no network\n"), "{text}");
}
