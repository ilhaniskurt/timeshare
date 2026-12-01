use super::*;
use crate::commands::rich::support::{assert_fits, look};

fn view(result: SetupResult, restart: bool) -> SetupView {
    SetupView {
        harness: "cc",
        result,
        marketplace: Some("github.com/org/timeshare".into()),
        plugin_version: Some("0.2.0".into()),
        restart,
    }
}

fn text(v: &SetupView, columns: usize) -> String {
    block(v).render(&look(columns))
}

#[test]
fn a_set_up_plugin_shows_its_version_and_marketplace() {
    let out = text(&view(SetupResult::SetUp, false), 100);
    assert!(out.starts_with("  ✔ cc set up"), "{out}");
    assert!(out.contains("plugin       0.2.0"), "{out}");
    assert!(
        out.contains("marketplace  github.com/org/timeshare"),
        "{out}"
    );
}

#[test]
fn what_was_done_has_a_check_mark_and_a_restart_is_a_warning() {
    for (result, words) in [
        (
            SetupResult::Installed,
            "cc set up from github.com/org/timeshare",
        ),
        (
            SetupResult::Replaced,
            "cc replaced with github.com/org/timeshare",
        ),
        (
            SetupResult::AlreadySetUp,
            "cc already set up from github.com/org/timeshare",
        ),
        (SetupResult::Removed, "cc removed"),
    ] {
        let out = text(&view(result, true), 100);
        assert!(out.starts_with("  ✔ "), "{out}");
        assert!(out.contains(words), "{words}: {out}");
        assert!(
            out.ends_with("  ! restart Claude Code to load the plugin"),
            "{out}"
        );
    }
}

#[test]
fn a_plugin_that_is_not_there_says_what_to_run() {
    let not = text(&view(SetupResult::NotSetUp, false), 100);
    assert!(not.contains("○ cc not set up"), "{not}");
    assert!(not.ends_with("try  timeshare setup cc"), "{not}");
    let partial = text(&view(SetupResult::Partial, false), 100);
    assert!(
        partial.contains("! cc marketplace added from github.com/org/timeshare"),
        "{partial}"
    );
    assert!(
        partial.contains("The plugin is not installed."),
        "{partial}"
    );
    assert!(partial.ends_with("try  timeshare setup cc"), "{partial}");
    assert_eq!(
        text(&view(SetupResult::Declined, false), 100),
        "  cc: nothing changed"
    );
}

#[test]
fn every_row_fits_at_40() {
    for result in [
        SetupResult::SetUp,
        SetupResult::Partial,
        SetupResult::Installed,
    ] {
        assert_fits(&text(&view(result, true), 40), 40);
    }
}
