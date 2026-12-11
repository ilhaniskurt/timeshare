#![cfg(feature = "testing")]
//! The telemetry wrapper over its store and the fakes behind it.

use std::path::PathBuf;
use std::sync::Arc;
use timeshare_app::ports::store::StoreError;
use timeshare_app::ports::telemetry::{Period, ResourceProbe, TelemetryStore, Usage};
use timeshare_app::telemetry::Telemetry;
use timeshare_app::testing::{FakeResourceProbe, TestResult, World};
use timeshare_domain::guard::GuardShape;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Fact, Tally};
use timeshare_domain::time::Timestamp;

const NOW: Timestamp = Timestamp(1_764_028_800_000);

fn pid() -> ProjectId {
    ProjectId::derive("demo", std::path::Path::new("/w/main/.git"))
}

fn denied() -> Fact {
    Fact::GuardDenied {
        shape: GuardShape::Direct,
        subagent: false,
    }
}

#[test]
fn record_folds_into_today() -> TestResult {
    let world = World::default().with_telemetry();
    world.clock().set(NOW);
    let deps = world.deps();
    let t = deps.telemetry.as_ref().ok_or("no telemetry")?;
    t.record(NOW, Some(&pid()), &denied());
    t.record(NOW, Some(&pid()), &denied());
    let tallies = world.telemetry();
    let project = &tallies.projects[&pid()];
    assert_eq!(project.get("guard.denied"), 2);
    assert_eq!(project.first_seen, Some(NOW));
    assert_eq!(tallies.global.get("guard.denied"), 2);
    Ok(())
}

#[test]
fn world_without_telemetry_has_none() {
    assert!(World::default().deps().telemetry.is_none());
}

struct FailingStore;

impl TelemetryStore for FailingStore {
    fn add(&self, _: Day, _: Option<&ProjectId>, _: &Tally) -> Result<(), StoreError> {
        Err(StoreError::Io("disk full".into()))
    }
    fn load(&self, _: Option<Day>) -> Result<Vec<Period>, StoreError> {
        Err(StoreError::Io("disk full".into()))
    }
    fn root(&self) -> PathBuf {
        PathBuf::new()
    }
}

#[test]
fn record_ignores_store_errors() {
    let t = Telemetry {
        store: Arc::new(FailingStore),
        probe: Arc::new(FakeResourceProbe::default()),
    };
    t.record(NOW, None, &denied());
}

#[test]
fn fake_probe_returns_none_for_unknown_pgid() {
    let probe = FakeResourceProbe::default();
    assert_eq!(probe.sample_group(7), None);
    assert_eq!(probe.calls(), 1);
    let u = Usage {
        rss_bytes: 10,
        cpu_ms: 20,
    };
    probe.set(7, u);
    assert_eq!(probe.sample_group(7), Some(u));
    assert_eq!(probe.calls(), 2);
}
