use crate::ports::store::StoreError;
use std::path::PathBuf;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::time::Timestamp;

/// One of the two files of a log: the rotated copy (older bytes) and the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogPart {
    Rotated,
    Current,
}

/// Per-instance raw log files.
pub trait LogSink: Send + Sync {
    fn path(&self, id: &InstanceId) -> PathBuf;
    /// The last `n` lines.
    fn tail(&self, id: &InstanceId, n: usize) -> Result<Vec<String>, StoreError>;
    /// At most one chunk of bytes from `offset` (the adapter can cap it), and the offset
    /// after them. Call again until the result is empty.
    fn read_from(&self, id: &InstanceId, offset: u64) -> Result<(Vec<u8>, u64), StoreError>;
    /// The current end offset (the size in bytes), without reading the log.
    fn end_offset(&self, id: &InstanceId) -> Result<u64, StoreError>;
    /// The size in bytes of one part of the log. A missing part is 0.
    fn part_len(&self, id: &InstanceId, part: LogPart) -> Result<u64, StoreError>;
    /// At most `max` bytes of one part from `offset`, and never more than 1 MiB. Past the
    /// end, or for a missing part, the result is empty.
    fn read_part(
        &self,
        id: &InstanceId,
        part: LogPart,
        offset: u64,
        max: usize,
    ) -> Result<Vec<u8>, StoreError>;
    fn rotate_if_large(&self, id: &InstanceId) -> Result<(), StoreError>;
    /// Every instance that has a log, with the modification time of its newest log file.
    fn list(&self) -> Result<Vec<(InstanceId, Timestamp)>, StoreError>;
    /// Deletes the log and its rotated copy, but only while the newest log file still has
    /// the modification time `listed_mtime` that `list` returned. A log written since then
    /// stays, and the call returns Ok. A missing log is not an error.
    fn delete(&self, id: &InstanceId, listed_mtime: Timestamp) -> Result<(), StoreError>;
    /// Appends a timeshare marker line.
    fn mark(&self, id: &InstanceId, line: &str) -> Result<(), StoreError>;
}
