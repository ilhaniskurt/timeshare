//! The JSON telemetry store on a real temp directory.

use serde_json::json;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use timeshare_app::ports::telemetry::{Period, PeriodKey, TelemetryStore};
use timeshare_app::testing::TestResult;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Month, Tallies, Tally};
use timeshare_infra::JsonTelemetryStore;

#[track_caller]
fn day(s: &str) -> TestResult<Day> {
    Day::parse(s).ok_or_else(|| format!("not a day: {s}").into())
}

#[track_caller]
fn month(s: &str) -> TestResult<Month> {
    Month::parse(s).ok_or_else(|| format!("not a month: {s}").into())
}

fn x(n: u64) -> Tally {
    let mut t = Tally::default();
    t.add("x", n);
    t
}

fn project(name: &str) -> ProjectId {
    ProjectId(name.into())
}

#[track_caller]
fn store_on(root: &Path, today: &str) -> TestResult<JsonTelemetryStore> {
    let today = day(today)?;
    Ok(JsonTelemetryStore::with_today(
        root.to_path_buf(),
        move || today,
    ))
}

#[track_caller]
fn write_envelope(path: &Path, value: &serde_json::Value) -> TestResult {
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    fs::write(path, json!({"schema": 2, "value": value}).to_string())?;
    Ok(())
}

fn total(periods: &[Period]) -> u64 {
    periods.iter().map(|p| p.tallies.global.get("x")).sum()
}

#[test]
fn add_then_load_roundtrip() -> TestResult {
    let dir = tempfile::tempdir()?;
    let d = day("2026-11-25")?;
    let store = store_on(dir.path(), "2026-11-25")?;
    let p = project("p");
    store.add(d, Some(&p), &x(1))?;
    store.add(d, Some(&p), &x(1))?;
    store.add(d, None, &x(1))?;
    let periods = store.load(None)?;
    assert_eq!(periods.len(), 1);
    assert_eq!(periods[0].key, PeriodKey::Day(d));
    assert_eq!(periods[0].tallies.projects[&p].get("x"), 2);
    assert_eq!(periods[0].tallies.global.get("x"), 3);
    assert_eq!(store.root(), dir.path());
    Ok(())
}

#[test]
fn load_on_a_missing_root_is_empty_and_creates_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("telemetry");
    let store = store_on(&root, "2026-11-25")?;
    assert_eq!(store.load(None)?, Vec::<Period>::new());
    assert!(!root.exists());
    Ok(())
}

#[test]
fn old_days_fold_into_month() -> TestResult {
    let dir = tempfile::tempdir()?;
    let p = project("p");
    for (d, n) in [("2026-07-01", 3), ("2026-07-02", 4)] {
        store_on(dir.path(), d)?.add(day(d)?, Some(&p), &x(n))?;
    }
    let store = store_on(dir.path(), "2026-11-25")?;
    store.add(day("2026-11-25")?, None, &x(1))?;
    assert!(!dir.path().join("days/2026-07-01.json").exists());
    assert!(!dir.path().join("days/2026-07-02.json").exists());
    assert!(dir.path().join("days/2026-11-25.json").exists());
    let text = fs::read_to_string(dir.path().join("months/2026-07.json"))?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let tallies: Tallies = serde_json::from_value(value["value"]["tallies"].clone())?;
    assert_eq!(tallies.global.get("x"), 7);
    assert_eq!(tallies.projects[&p].get("x"), 7);
    let periods = store.load(None)?;
    assert_eq!(total(&periods), 8);
    assert_eq!(periods[0].key, PeriodKey::Month(month("2026-07")?));
    assert_eq!(periods[1].key, PeriodKey::Day(day("2026-11-25")?));
    Ok(())
}

#[test]
fn fold_is_idempotent_after_crash() -> TestResult {
    let dir = tempfile::tempdir()?;
    // A crash after the month file was written, before the day file was deleted.
    write_envelope(
        &dir.path().join("months/2026-07.json"),
        &json!({"tallies": {"global": {"counters": {"x": 5}}}, "folded_days": ["2026-07-01"]}),
    )?;
    write_envelope(
        &dir.path().join("days/2026-07-01.json"),
        &json!({"global": {"counters": {"x": 5}}}),
    )?;
    let store = store_on(dir.path(), "2026-11-25")?;
    // Before the fold the day is not counted twice either.
    assert_eq!(total(&store.load(None)?), 5);
    store.add(day("2026-11-25")?, None, &x(1))?;
    assert!(!dir.path().join("days/2026-07-01.json").exists());
    assert_eq!(total(&store.load(None)?), 6);
    Ok(())
}

#[test]
fn torn_day_file_is_skipped_and_rewritten() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("days/2026-11-25.json");
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    fs::write(&path, r#"{"sche"#)?;
    let store = store_on(dir.path(), "2026-11-25")?;
    assert_eq!(store.load(None)?, Vec::<Period>::new());
    store.add(day("2026-11-25")?, None, &x(2))?;
    assert_eq!(total(&store.load(None)?), 2);
    let text = fs::read_to_string(&path)?;
    serde_json::from_str::<serde_json::Value>(&text)?;
    Ok(())
}

#[test]
fn unknown_schema_file_is_skipped() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("days/2026-11-24.json");
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    fs::write(
        &path,
        json!({"schema": 3, "value": {"global": {"counters": {"x": 9}}}}).to_string(),
    )?;
    let store = store_on(dir.path(), "2026-11-25")?;
    store.add(day("2026-11-25")?, None, &x(1))?;
    let periods = store.load(None)?;
    assert_eq!(periods.len(), 1);
    assert_eq!(total(&periods), 1);
    Ok(())
}

#[test]
fn load_from_filters() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_envelope(
        &dir.path().join("months/2026-06.json"),
        &json!({"tallies": {"global": {"counters": {"x": 10}}}, "folded_days": ["2026-06-30"]}),
    )?;
    write_envelope(
        &dir.path().join("months/2026-07.json"),
        &json!({"tallies": {"global": {"counters": {"x": 20}}}, "folded_days": ["2026-07-01"]}),
    )?;
    let store = store_on(dir.path(), "2026-11-25")?;
    for d in ["2026-11-20", "2026-11-24", "2026-11-25"] {
        store.add(day(d)?, None, &x(1))?;
    }
    let keys = |from: Option<&str>| -> TestResult<Vec<PeriodKey>> {
        let from = from.map(day).transpose()?;
        Ok(store.load(from)?.into_iter().map(|p| p.key).collect())
    };
    assert_eq!(keys(None)?.len(), 5);
    // 2026-07-15 is inside July: the whole month is included, June is not.
    assert_eq!(
        keys(Some("2026-07-15"))?,
        vec![
            PeriodKey::Month(month("2026-07")?),
            PeriodKey::Day(day("2026-11-20")?),
            PeriodKey::Day(day("2026-11-24")?),
            PeriodKey::Day(day("2026-11-25")?),
        ]
    );
    assert_eq!(
        keys(Some("2026-11-24"))?,
        vec![
            PeriodKey::Day(day("2026-11-24")?),
            PeriodKey::Day(day("2026-11-25")?)
        ]
    );
    Ok(())
}

#[test]
fn a_failed_add_is_logged_to_errors_log() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = store_on(dir.path(), "2026-11-25")?;
    store.add(day("2026-11-25")?, None, &x(1))?;
    // A non-empty directory where the day file must go makes the rename fail.
    let blocked = dir.path().join("days/2026-11-24.json");
    fs::create_dir_all(blocked.join("sub"))?;
    assert!(store.add(day("2026-11-24")?, None, &x(1)).is_err());
    let log = fs::read_to_string(dir.path().join("errors.log"))?;
    assert_eq!(log.lines().count(), 1);
    assert!(log.starts_with("2026-11-24 "), "{log}");
    Ok(())
}

#[test]
fn errors_log_over_the_cap_gets_no_more_lines() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = store_on(dir.path(), "2026-11-25")?;
    store.add(day("2026-11-25")?, None, &x(1))?;
    let log = dir.path().join("errors.log");
    let full = "e\n".repeat(512 * 1024 + 1);
    fs::write(&log, &full)?;
    let blocked = dir.path().join("days/2026-11-24.json");
    fs::create_dir_all(blocked.join("sub"))?;
    assert!(store.add(day("2026-11-24")?, None, &x(1)).is_err());
    assert_eq!(fs::read_to_string(&log)?, full);
    Ok(())
}

#[test]
fn a_day_file_of_schema_1_is_read_and_upgraded_by_the_next_add() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("days/2026-11-25.json");
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    fs::write(
        &path,
        json!({"schema": 1, "value": {"global": {"counters": {"x": 9}}}}).to_string(),
    )?;
    let store = store_on(dir.path(), "2026-11-25")?;
    assert_eq!(total(&store.load(None)?), 9);

    store.add(day("2026-11-25")?, None, &x(1))?;
    assert_eq!(total(&store.load(None)?), 10);
    let text = fs::read_to_string(&path)?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text)?["schema"],
        timeshare_infra::STATE_SCHEMA
    );
    Ok(())
}

#[test]
fn newer_schema_today_file_is_kept() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("days/2026-11-25.json");
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    let newer = json!({"schema": 3, "value": {"global": {"counters": {"x": 9}}}}).to_string();
    fs::write(&path, &newer)?;
    let store = store_on(dir.path(), "2026-11-25")?;
    assert!(store.add(day("2026-11-25")?, None, &x(1)).is_err());
    assert_eq!(fs::read_to_string(&path)?, newer);
    let log = fs::read_to_string(dir.path().join("errors.log"))?;
    assert_eq!(log.lines().count(), 1);
    assert!(log.starts_with("2026-11-25 "), "{log}");
    Ok(())
}

#[test]
fn concurrent_adds_are_not_lost() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = Arc::new(store_on(dir.path(), "2026-11-25")?);
    let d = day("2026-11-25")?;
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                for _ in 0..50 {
                    store.add(d, None, &x(1))?;
                }
                TestResult::Ok(())
            })
        })
        .collect();
    for t in threads {
        t.join().map_err(|_| "worker thread panicked")??;
    }
    assert_eq!(total(&store.load(None)?), 400);
    Ok(())
}
