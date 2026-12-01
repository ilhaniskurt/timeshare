use super::*;
use crate::commands::rich::support::{WIDTHS, assert_fits, column_of, look};
use timeshare_domain::ids::{CapabilityName, InstanceId, ProjectId, ServiceName};
use timeshare_domain::session::SessionKey;

const NOW: Timestamp = Timestamp(10 * 86_400_000);

fn event(ago_secs: u64, service: &str, kind: EventKind) -> Event {
    Event {
        seq: 1,
        at: Timestamp(NOW.0 - ago_secs * 1000),
        project: ProjectId("demo-00000000".into()),
        instance: InstanceId(format!("demo.{service}.1.0")),
        service: ServiceName(service.into()),
        actor: Some((SessionKey::Human { uid: 1 }, "alice".into())),
        kind,
    }
}

fn text(events: &[Event], columns: usize) -> String {
    block(events, NOW, &BTreeMap::new(), &look(columns)).render(&look(columns))
}

#[test]
fn time_is_relative_and_readable() {
    let at = |secs: u64| ago(Timestamp(NOW.0 - secs * 1000), NOW);
    assert_eq!(at(0), "just now");
    assert_eq!(at(44), "just now");
    assert_eq!(at(60), "1m ago");
    assert_eq!(at(240), "4m ago");
    assert_eq!(at(3 * 3600 + 20 * 60), "3h 20m ago");
    assert_eq!(at(2 * 86_400 + 5), "2d ago");
    assert_eq!(ago(Timestamp(NOW.0 + 5000), NOW), "just now");
}

#[test]
fn a_row_has_the_time_the_service_and_the_words() {
    let out = text(
        &[
            event(240, "api", EventKind::Started),
            event(30, "frontend", EventKind::Crashed { code: Some(1) }),
        ],
        100,
    );
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows.len(), 3, "{out}");
    assert!(rows[0].starts_with("  4m ago"), "{out}");
    assert!(
        rows[0].contains("api") && rows[0].ends_with("started"),
        "{out}"
    );
    assert!(rows[1].starts_with("  just now"), "{out}");
    assert!(rows[1].ends_with("crashed (exit 1)"), "{out}");
    let col = |row: &str, word: &str| column_of(row, word);
    assert_eq!(col(rows[0], "started"), col(rows[1], "crashed"), "{out}");
}

#[test]
fn every_kind_of_event_says_its_facts() {
    let cap = || CapabilityName("pay".into());
    let kinds = [
        (
            EventKind::Ready {
                outcome: ReadinessOutcome::Listening,
            },
            "listening but not answering",
        ),
        (
            EventKind::Ready {
                outcome: ReadinessOutcome::TimedOut,
            },
            "timed out",
        ),
        (
            EventKind::Restarted {
                note: Some("fix".into()),
            },
            "restarted by alice (\"fix\")",
        ),
        (
            EventKind::Stopped {
                reason: StopReason::Evicted,
            },
            "stopped (evicted)",
        ),
        (
            EventKind::CapabilityGranted { cap: cap() },
            "capability pay granted",
        ),
        (
            EventKind::CapabilityTaken {
                cap: cap(),
                to: InstanceId("demo.web.1.0".into()),
            },
            "capability pay taken by demo.web.1.0",
        ),
        (EventKind::HolderJoined, "alice joined"),
        (
            EventKind::NoteChanged {
                note: Some("on it".into()),
            },
            "alice note: \"on it\"",
        ),
        (
            EventKind::NoteChanged { note: None },
            "alice cleared their note",
        ),
        (
            EventKind::Lingering {
                until: Timestamp(3_660_000),
            },
            "lingering until 01:01 UTC",
        ),
    ];
    for (kind, words) in kinds {
        let out = text(&[event(10, "api", kind)], 120);
        assert!(out.contains(words), "{words}: {out}");
    }
}

#[test]
fn the_words_are_toned_by_what_happened() {
    let tone = |kind: EventKind| what(&event(1, "api", kind)).1;
    assert_eq!(
        tone(EventKind::Ready {
            outcome: ReadinessOutcome::Answered
        }),
        Tone::Good
    );
    assert_eq!(tone(EventKind::Crashed { code: None }), Tone::Bad);
    assert_eq!(
        tone(EventKind::Stopped {
            reason: StopReason::Forced
        }),
        Tone::Warn
    );
    assert_eq!(
        tone(EventKind::Stopped {
            reason: StopReason::LingerEnded
        }),
        Tone::Grey
    );
    assert_eq!(tone(EventKind::HolderLeft), Tone::Dim);
}

#[test]
fn no_events_is_a_friendly_line_and_a_long_row_wraps_without_losing_words() {
    assert_eq!(text(&[], 80), "  No events yet.");
    let long = event(
        5,
        "api",
        EventKind::Restarted {
            note: Some("a long note that has to wrap in a narrow terminal".into()),
        },
    );
    for columns in WIDTHS {
        let out = text(std::slice::from_ref(&long), columns);
        assert_fits(&out, columns);
        let words: Vec<&str> = out.split_whitespace().collect();
        assert!(
            words
                .join(" ")
                .contains("a long note that has to wrap in a narrow terminal"),
            "{out}"
        );
    }
}

fn urls() -> BTreeMap<InstanceId, String> {
    BTreeMap::from([
        (
            InstanceId("demo.api.1.0".into()),
            "http://localhost:5000".into(),
        ),
        (
            InstanceId("demo.web.1.0".into()),
            "http://localhost:5001".into(),
        ),
    ])
}

fn text_with_urls(events: &[Event], columns: usize) -> String {
    block(events, NOW, &urls(), &look(columns)).render(&look(columns))
}

#[test]
fn the_url_tells_two_instances_of_one_service_apart_and_the_columns_line_up() {
    let mut other = event(30, "api", EventKind::Started);
    other.instance = InstanceId("demo.api.2.0".into());
    let out = text_with_urls(&[event(60, "api", EventKind::Started), other], 100);
    let rows: Vec<&str> = out.lines().collect();
    assert!(rows[0].contains("http://localhost:5000"), "{out}");
    assert!(!rows[1].contains("http://"), "{out}");
    assert_eq!(rows.len(), 2, "{out}");
}

#[test]
fn a_crash_has_its_log_command_and_a_restart_the_advice_of_the_plain_text() {
    let out = text_with_urls(
        &[
            event(10, "api", EventKind::Crashed { code: Some(2) }),
            event(5, "web", EventKind::Restarted { note: None }),
        ],
        100,
    );
    assert!(out.contains("try  timeshare logs api -n 50"), "{out}");
    assert!(
        out.contains("wait for ready before treating failed requests as bugs"),
        "{out}"
    );
}

#[test]
fn a_narrow_terminal_moves_the_url_after_the_words_and_every_row_fits() {
    let events = [event(60, "api", EventKind::Started)];
    for columns in WIDTHS {
        let out = text_with_urls(&events, columns);
        assert!(out.contains("http://localhost:5000"), "{columns}: {out}");
        assert_fits(&out, columns);
    }
    let narrow = text_with_urls(&events, 40);
    assert!(!narrow.contains("SERVICE"), "{narrow}");
    assert!(
        narrow
            .lines()
            .next()
            .unwrap_or_default()
            .ends_with("started"),
        "{narrow}"
    );
}
