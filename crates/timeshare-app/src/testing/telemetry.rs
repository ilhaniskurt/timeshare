use super::lock_of;
use crate::ports::store::StoreError;
use crate::ports::telemetry::{Period, PeriodKey, ResourceProbe, TelemetryStore, Usage};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Tallies, Tally};

/// Telemetry tallies kept in memory, one set per day.
#[derive(Default)]
pub struct MemTelemetry(Mutex<BTreeMap<Day, Tallies>>);

impl MemTelemetry {
    /// Everything recorded so far, summed over all days.
    pub fn snapshot(&self) -> Tallies {
        let mut all = Tallies::default();
        for t in lock_of(&self.0).values() {
            all.merge(t);
        }
        all
    }
}

impl TelemetryStore for MemTelemetry {
    fn add(&self, day: Day, project: Option<&ProjectId>, delta: &Tally) -> Result<(), StoreError> {
        lock_of(&self.0).entry(day).or_default().add(project, delta);
        Ok(())
    }

    fn load(&self, from: Option<Day>) -> Result<Vec<Period>, StoreError> {
        Ok(lock_of(&self.0)
            .iter()
            .filter(|(day, _)| from.is_none_or(|f| **day >= f))
            .map(|(day, tallies)| Period {
                key: PeriodKey::Day(*day),
                tallies: tallies.clone(),
            })
            .collect())
    }

    fn root(&self) -> PathBuf {
        PathBuf::from("/telemetry")
    }
}

/// Resource use set by the test; unknown groups read as `None`.
#[derive(Default)]
pub struct FakeResourceProbe {
    usage: Mutex<BTreeMap<u32, Usage>>,
    calls: AtomicUsize,
}

impl FakeResourceProbe {
    pub fn set(&self, pgid: u32, u: Usage) {
        lock_of(&self.usage).insert(pgid, u);
    }

    /// How many times `sample_group` has been called.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ResourceProbe for FakeResourceProbe {
    fn sample_group(&self, pgid: u32) -> Option<Usage> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        lock_of(&self.usage).get(&pgid).copied()
    }
}
