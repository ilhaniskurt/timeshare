use crate::ports::store::StoreError;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord};
use timeshare_domain::ids::ProjectId;

/// The records of dev runs. The starter of a run writes its record; anyone may ask for a
/// cancel. The request is kept apart from the record, so a `put` never undoes it.
///
/// The store takes no locks.
pub trait DevRunStore: Send + Sync {
    /// Replaces the record. Like every write of the stores, it never replaces a file that a
    /// newer build wrote: that is `StoreError::Schema`.
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError>;
    /// A record that cannot be read is an error.
    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError>;
    /// The readable records of `p`, oldest first (`created_at`, then id). A record that
    /// cannot be parsed is skipped. A record with another schema is `StoreError::Schema` in
    /// a refusing store, and skipped in a lenient one.
    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError>;
    /// Like `list`, for every project.
    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError>;
    /// Marks the run as cancelled. It is kept even if no record exists yet.
    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError>;
    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError>;
    /// Removes the record and the cancel mark. A missing one is fine.
    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError>;
}
