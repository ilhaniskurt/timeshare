use crate::ports::store::StoreError;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord};
use timeshare_domain::ids::ProjectId;

/// The records of dev runs. The starter of a run writes its record; anyone may ask for a
/// cancel. The request is kept apart from the record, so a `put` never undoes it.
///
/// The store takes no locks. A project id or run id that is not a plain file name, or a run
/// id that starts with `.`, is refused with `StoreError::Io`: a scan skips hidden files, so
/// such a record would be lost. A project id that starts with `.` is not refused.
pub trait DevRunStore: Send + Sync {
    /// Replaces the record. Like every write of the stores, it never replaces a file that a
    /// newer build wrote: that is `StoreError::Schema`.
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError>;
    /// A record that cannot be read, or whose schema is above ours, is an error.
    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError>;
    /// The readable records of `p`, oldest first (`created_at`, then id). A record that
    /// cannot be read, has a schema above ours, or does not match its path (its project or id
    /// differs from where it is stored) is skipped: one bad record never hides the others.
    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError>;
    /// Like `list`, for every project.
    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError>;
    /// Marks the run as cancelled. It does nothing when the run has no record: it checks
    /// only that the record exists, not that it parses, so a run whose record is corrupt
    /// can still be cancelled.
    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError>;
    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError>;
    /// Removes the record and the cancel mark. A missing one is fine.
    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError>;
}
