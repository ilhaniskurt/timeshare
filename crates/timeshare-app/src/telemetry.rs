//! Records telemetry facts into the store.

use crate::ports::telemetry::{ResourceProbe, TelemetryStore};
use std::sync::Arc;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Fact, Tally, fold};
use timeshare_domain::time::Timestamp;

/// The telemetry store and the resource probe, present only when telemetry is on.
#[derive(Clone)]
pub struct Telemetry {
    pub store: Arc<dyn TelemetryStore>,
    pub probe: Arc<dyn ResourceProbe>,
}

impl Telemetry {
    /// Adds `fact` to the tallies of the day of `now`. A store error is dropped.
    pub fn record(&self, now: Timestamp, project: Option<&ProjectId>, fact: &Fact) {
        self.record_all(now, project, std::slice::from_ref(fact));
    }

    /// Like [`Telemetry::record`] for each of `facts`, with one store write. No facts, no
    /// write.
    pub(crate) fn record_all(&self, now: Timestamp, project: Option<&ProjectId>, facts: &[Fact]) {
        if facts.is_empty() {
            return;
        }
        let mut tally = Tally::default();
        for fact in facts {
            fold(&mut tally, fact);
        }
        tally.seen(now);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "telemetry must never fail a command"
        )]
        let _ = self.store.add(Day::of(now), project, &tally);
    }
}
