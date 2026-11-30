use crate::ports::store::StoreError;
use std::path::PathBuf;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Month, Tallies, Tally};

/// Which span of time a [`Period`] covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeriodKey {
    Day(Day),
    Month(Month),
}

/// The tallies stored for one day or one month.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Period {
    pub key: PeriodKey,
    pub tallies: Tallies,
}

/// Durable telemetry tallies, one set per UTC day, older days folded into months.
pub trait TelemetryStore: Send + Sync {
    /// Adds `delta` to `day`, globally and for `project` when given.
    fn add(&self, day: Day, project: Option<&ProjectId>, delta: &Tally) -> Result<(), StoreError>;
    /// Every day at or after `from` and every month whose last day is at or after `from`.
    /// `None` loads everything. A file that cannot be read is skipped.
    fn load(&self, from: Option<Day>) -> Result<Vec<Period>, StoreError>;
    /// The directory the tallies live in.
    fn root(&self) -> PathBuf;
}

/// Memory and CPU use of a process group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub rss_bytes: u64,
    pub cpu_ms: u64,
}

/// Reads the resource use of a process group.
pub trait ResourceProbe: Send + Sync {
    /// `None` when the group cannot be read.
    fn sample_group(&self, pgid: u32) -> Option<Usage>;
}
