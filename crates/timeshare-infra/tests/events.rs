//! The JSONL event log on a real temp directory.

mod common;

use common::{MIB, read_json};
use serde_json::{Value, json};
use std::fs;
use timeshare_app::ports::events::EventLog;
use timeshare_app::ports::store::StoreError;
use timeshare_app::testing::TestResult;
use timeshare_domain::event::{Event, EventKind, NewEvent};
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName};
use timeshare_domain::time::Timestamp;
use timeshare_infra::JsonlEventLog;

fn event(note: &str) -> NewEvent {
    NewEvent {
        at: Timestamp(5),
        project: ProjectId("app-00000000".into()),
        instance: InstanceId("app-00000000.web.00000000.0".into()),
        service: ServiceName("web".into()),
        actor: None,
        kind: EventKind::Restarted {
            note: Some(note.into()),
        },
    }
}

#[track_caller]
fn note_of(e: &Event) -> TestResult<&str> {
    let EventKind::Restarted { note: Some(n) } = &e.kind else {
        return Err(format!("unexpected kind {:?}", e.kind).into());
    };
    Ok(n)
}

fn seqs(events: &[Event]) -> Vec<u64> {
    events.iter().map(|e| e.seq).collect()
}

/// The events with a seq above `seq`.
#[track_caller]
fn after(log: &JsonlEventLog, seq: u64) -> TestResult<Vec<Event>> {
    let mut found = Vec::new();
    log.visit_after(seq, &mut |e| found.push(e.clone()))?;
    Ok(found)
}

/// Events of about 1 MiB each: the sixth append finds `events.jsonl` over 5 MiB.
#[track_caller]
fn append_big(log: &JsonlEventLog, count: usize) -> TestResult {
    let big = "x".repeat(MIB);
    for _ in 0..count {
        log.append(event(&big))?;
    }
    Ok(())
}

#[test]
fn events_seq_monotonic_across_rotation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    assert_eq!(log.last_seq()?, 0);
    let big = "x".repeat(MIB);

    let mut got = Vec::new();
    for _ in 0..12 {
        got.push(log.append(event(&big))?);
        assert_eq!(log.last_seq()?, *got.last().ok_or("no seq was appended")?);
    }

    assert_eq!(got, (1..=12).collect::<Vec<u64>>());
    assert!(dir.path().join("events.1.jsonl").exists());
    assert_eq!(
        read_json(&dir.path().join("seq"))?,
        json!({"schema": 2, "value": 12})
    );
    // Two rotations leave only the newest rotated file: 1..=5 are gone, 6..=10 are kept.
    let all = after(&log, 0)?;
    assert_eq!(seqs(&all), (6..=12).collect::<Vec<u64>>());
    Ok(())
}

#[test]
fn last_seq_reads_the_counter_not_the_log() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    log.append(event("b"))?;
    fs::write(
        dir.path().join("events.jsonl"),
        "garbage that is no event\n",
    )?;

    assert_eq!(log.last_seq()?, 2);
    let fresh = JsonlEventLog::new(dir.path().to_path_buf());
    assert_eq!(fresh.append(event("c"))?, 3);
    Ok(())
}

#[test]
fn events_after_skips_the_older_events() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    assert_eq!(after(&log, 0)?, vec![]);
    for note in ["a", "b", "c", "d"] {
        log.append(event(note))?;
    }

    let after_one = after(&log, 1)?;
    assert_eq!(seqs(&after_one), vec![2, 3, 4]);
    assert_eq!(after_one[0].at, Timestamp(5));
    assert_eq!(note_of(&after(&log, 0)?[2])?, "c");
    assert_eq!(after(&log, 4)?, vec![]);
    Ok(())
}

#[test]
fn events_after_visits_each_event_once_in_order_across_rotation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    append_big(&log, 8)?;
    // events.1.jsonl holds 1..=5, events.jsonl holds 6..=8.

    assert_eq!(seqs(&after(&log, 2)?), vec![3, 4, 5, 6, 7, 8]);
    assert_eq!(seqs(&after(&log, 5)?), vec![6, 7, 8]);
    assert_eq!(after(&log, 8)?, vec![]);
    Ok(())
}

#[test]
fn event_lines_carry_the_schema_and_a_future_one_is_skipped() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    let text = fs::read_to_string(dir.path().join("events.jsonl"))?;
    let line: Value = serde_json::from_str(text.trim_end())?;
    assert_eq!(line["schema"], 2);
    assert_eq!(line["value"]["seq"], 1);

    fs::write(
        dir.path().join("events.jsonl"),
        text.replace("\"schema\":2", "\"schema\":3"),
    )?;
    assert_eq!(after(&log, 0)?, vec![]);
    Ok(())
}

#[test]
fn a_torn_last_line_is_skipped_and_the_next_append_starts_a_new_line() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    let path = dir.path().join("events.jsonl");
    let mut torn = fs::read(&path)?;
    torn.extend_from_slice(br#"{"schema":2,"value":{"seq":"#);
    fs::write(&path, torn)?;

    assert_eq!(seqs(&after(&log, 0)?), vec![1]);
    log.append(event("b"))?;
    assert_eq!(seqs(&after(&log, 0)?), vec![1, 2]);
    Ok(())
}

#[test]
fn seq_recovers_after_seq_file_deleted() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    for note in ["a", "b", "c"] {
        log.append(event(note))?;
    }
    fs::remove_file(dir.path().join("seq"))?;

    assert_eq!(log.last_seq()?, 3);
    assert_eq!(log.append(event("d"))?, 4);
    assert_eq!(
        read_json(&dir.path().join("seq"))?,
        json!({"schema": 2, "value": 4})
    );
    Ok(())
}

#[test]
fn seq_recovers_from_the_rotated_file_when_the_current_one_is_gone() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    append_big(&log, 6)?;
    // events.1.jsonl holds 1..=5, events.jsonl holds 6.
    fs::remove_file(dir.path().join("seq"))?;
    assert_eq!(log.append(event("after"))?, 7);

    fs::remove_file(dir.path().join("seq"))?;
    fs::remove_file(dir.path().join("events.jsonl"))?;
    assert_eq!(log.append(event("again"))?, 6);
    Ok(())
}

#[test]
fn seq_recovery_reads_past_a_torn_last_line_and_long_lines() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    log.append(event(&"x".repeat(MIB)))?;
    let path = dir.path().join("events.jsonl");
    let mut text = fs::read(&path)?;
    text.extend_from_slice(br#"{"schema":2,"value":{"seq":"#);
    fs::write(&path, text)?;
    fs::remove_file(dir.path().join("seq"))?;

    assert_eq!(log.append(event("c"))?, 3);
    Ok(())
}

#[test]
fn seq_recovers_from_garbage_seq_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    for note in ["a", "b", "c"] {
        log.append(event(note))?;
    }
    fs::write(dir.path().join("seq"), "garbage")?;

    assert_eq!(log.last_seq()?, 3);
    assert_eq!(log.append(event("d"))?, 4);
    assert_eq!(
        read_json(&dir.path().join("seq"))?,
        json!({"schema": 2, "value": 4})
    );
    Ok(())
}

#[test]
fn a_log_and_seq_file_of_schema_1_are_read_and_continued() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    log.append(event("b"))?;
    // Both files as a build of schema 1 wrote them.
    let lines = dir.path().join("events.jsonl");
    let text = fs::read_to_string(&lines)?;
    assert_eq!(text.matches("\"schema\":2").count(), 2);
    fs::write(&lines, text.replace("\"schema\":2", "\"schema\":1"))?;
    fs::write(dir.path().join("seq"), r#"{"schema":1,"value":2}"#)?;

    assert_eq!(log.last_seq()?, 2);
    assert_eq!(seqs(&after(&log, 0)?), vec![1, 2]);
    assert_eq!(log.append(event("c"))?, 3);
    assert_eq!(seqs(&after(&log, 0)?), vec![1, 2, 3]);
    assert_eq!(
        read_json(&dir.path().join("seq"))?,
        json!({"schema": timeshare_infra::STATE_SCHEMA, "value": 3}),
        "the counter is written in this schema"
    );
    Ok(())
}

#[test]
fn a_seq_file_of_a_future_schema_is_an_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    fs::write(dir.path().join("seq"), r#"{"schema":4,"value":9}"#)?;

    assert_eq!(
        log.last_seq(),
        Err(StoreError::Schema { found: 4, ours: 2 })
    );
    assert_eq!(
        log.append(event("b")),
        Err(StoreError::Schema { found: 4, ours: 2 })
    );
    Ok(())
}

#[test]
fn torn_line_inside_multibyte_char_is_skipped() -> TestResult {
    let dir = tempfile::tempdir()?;
    let log = JsonlEventLog::new(dir.path().to_path_buf());
    log.append(event("a"))?;
    log.append(event("caf\u{e9}"))?;
    let path = dir.path().join("events.jsonl");
    let bytes = fs::read(&path)?;
    // Cut the second line after the first byte of the two-byte "\u{e9}".
    let cut = bytes
        .iter()
        .position(|b| *b == 0xc3)
        .ok_or("the log has no 0xc3 byte")?
        + 1;
    let mut torn = bytes[..cut].to_vec();
    // A whole line of invalid UTF-8 and a line of the wrong shape sit in the file too.
    torn.extend_from_slice(b"\n\xff\xfe\n{\"schema\":2,\"value\":{\"seq\":\"x\"}}\n");
    fs::write(&path, torn)?;

    assert_eq!(seqs(&after(&log, 0)?), vec![1]);
    assert_eq!(log.append(event("b"))?, 3);
    assert_eq!(seqs(&after(&log, 0)?), vec![1, 3]);
    Ok(())
}
