//! The system clock and the uuid id source.

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timeshare_app::ports::clock::Clock;
use timeshare_app::ports::ids::IdSource;
use timeshare_app::testing::TestResult;
use timeshare_domain::dev_run::DevRunId;
use timeshare_infra::{SystemClock, UuidIds};

#[test]
fn clock_reports_epoch_millis_and_sleeps() -> TestResult {
    let before = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let start = SystemClock.now();
    SystemClock.sleep(Duration::from_millis(20));
    let end = SystemClock.now();
    assert!(start.0 >= before);
    assert!(end.since(start) >= Duration::from_millis(20));
    Ok(())
}

#[test]
fn generations_are_unique_uuid_v4() {
    let ids = UuidIds;
    let seen: HashSet<String> = (0..100).map(|_| ids.generation().0).collect();
    assert_eq!(seen.len(), 100);
    for id in &seen {
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4', "version nibble of {id}");
    }
}

#[test]
fn dev_run_ids_are_unique_file_names() {
    let ids = UuidIds;
    let seen: HashSet<String> = (0..100).map(|_| ids.dev_run().0).collect();
    assert_eq!(seen.len(), 100);
    for id in &seen {
        assert_eq!(id.len(), 36);
        assert!(DevRunId::parse(id).is_ok(), "{id}");
    }
}
