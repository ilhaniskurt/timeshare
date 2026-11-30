//! Telemetry facts, tallies, histograms and UTC days.

mod day;
mod fact;
mod histogram;
pub mod metric;
mod tally;

pub use day::{Day, Month, Since};
pub use fact::{Channel, Fact, ReadyFailure, ReapKind, UpOutcome, fold};
pub use histogram::Histogram;
pub use tally::{Tallies, Tally};

/// Day files older than this many days fold into month files.
pub const DAY_FILE_DAYS: u32 = 90;
