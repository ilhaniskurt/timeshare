use crate::ports::store::StoreError;
use timeshare_domain::event::{Event, NewEvent};

/// The append-only event log.
pub trait EventLog: Send + Sync {
    /// Appends `e` and returns its `seq`. Seqs start at 1.
    fn append(&self, e: NewEvent) -> Result<u64, StoreError>;
    /// Calls `visit` with each event that has a seq above `seq`, in order.
    fn visit_after(&self, seq: u64, visit: &mut dyn FnMut(&Event)) -> Result<(), StoreError>;
    /// The highest seq so far, or 0.
    fn last_seq(&self) -> Result<u64, StoreError>;
}
