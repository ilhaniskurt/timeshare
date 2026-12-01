use super::{FakeClock, lock_of};
use crate::ports::clock::Clock;
use crate::ports::logs::{LogPart, LogSink};
use crate::ports::store::StoreError;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::time::Timestamp;

/// The most that one `read_part` returns, as in the file adapter.
const READ_MAX: usize = 1024 * 1024;

#[derive(Default)]
struct Logs {
    lines: BTreeMap<InstanceId, Vec<String>>,
    /// The start of a line whose newline is not written yet.
    partial: BTreeMap<InstanceId, String>,
    /// The rotated copy: the bytes of the log before its last rotation.
    rotated: BTreeMap<InstanceId, Vec<u8>>,
    mtimes: BTreeMap<InstanceId, Timestamp>,
    rotations: BTreeMap<InstanceId, usize>,
    fail_rotation: Option<StoreError>,
    fail_mark: Option<StoreError>,
}

/// In-memory log lines per instance, under `/fake-logs`. Each append stamps the log with
/// the clock's time, as a file system would.
pub struct FakeLogs {
    state: Mutex<Logs>,
    clock: FakeClock,
}

impl FakeLogs {
    pub(super) fn new(clock: FakeClock) -> Self {
        Self {
            state: Mutex::default(),
            clock,
        }
    }

    /// Appends a line as if the child wrote it. It completes a partial line, if any.
    pub fn append(&self, id: &InstanceId, line: &str) {
        let mut st = lock_of(&self.state);
        let start = st.partial.remove(id).unwrap_or_default();
        st.lines.entry(id.clone()).or_default().push(start + line);
        st.mtimes.insert(id.clone(), self.clock.now());
    }
    /// Writes `text` without a newline: `read_from` returns it, `tail` does not yet.
    pub fn append_partial(&self, id: &InstanceId, text: &str) {
        let mut st = lock_of(&self.state);
        st.partial.entry(id.clone()).or_default().push_str(text);
        st.mtimes.insert(id.clone(), self.clock.now());
    }
    /// Rotates the log as `rotate_if_large` does: the bytes move to the rotated copy
    /// (which replaces the older one) and the log is empty.
    pub fn rotate(&self, id: &InstanceId) {
        let old = self.bytes(id);
        let mut st = lock_of(&self.state);
        st.rotated.insert(id.clone(), old);
        st.lines.insert(id.clone(), Vec::new());
        st.partial.remove(id);
        st.mtimes.insert(id.clone(), self.clock.now());
    }
    pub fn lines(&self, id: &InstanceId) -> Vec<String> {
        lock_of(&self.state)
            .lines
            .get(id)
            .cloned()
            .unwrap_or_default()
    }
    /// Gives the log of `id` the modification time `at`, and creates it when it is missing.
    pub fn set_mtime(&self, id: &InstanceId, at: Timestamp) {
        let mut st = lock_of(&self.state);
        st.lines.entry(id.clone()).or_default();
        st.mtimes.insert(id.clone(), at);
    }
    /// The next `rotate_if_large` returns `e`.
    pub fn fail_next_rotation(&self, e: StoreError) {
        lock_of(&self.state).fail_rotation = Some(e);
    }
    /// The next `mark` returns `e` and writes nothing.
    pub fn fail_next_mark(&self, e: StoreError) {
        lock_of(&self.state).fail_mark = Some(e);
    }
    /// How many times `rotate_if_large` was called for `id`.
    pub fn rotation_checks(&self, id: &InstanceId) -> usize {
        lock_of(&self.state).rotations.get(id).copied().unwrap_or(0)
    }
    /// The whole log as written: every line with its newline, then the partial line.
    fn bytes(&self, id: &InstanceId) -> Vec<u8> {
        let st = lock_of(&self.state);
        let mut bytes: Vec<u8> = st
            .lines
            .get(id)
            .into_iter()
            .flatten()
            .flat_map(|l| l.bytes().chain(*b"\n"))
            .collect();
        if let Some(p) = st.partial.get(id) {
            bytes.extend_from_slice(p.as_bytes());
        }
        bytes
    }
    fn part_bytes(&self, id: &InstanceId, part: LogPart) -> Vec<u8> {
        match part {
            LogPart::Current => self.bytes(id),
            LogPart::Rotated => lock_of(&self.state)
                .rotated
                .get(id)
                .cloned()
                .unwrap_or_default(),
        }
    }
    /// Whether a log exists for `id`.
    pub fn exists(&self, id: &InstanceId) -> bool {
        lock_of(&self.state).mtimes.contains_key(id)
    }
}

impl LogSink for FakeLogs {
    fn path(&self, id: &InstanceId) -> PathBuf {
        PathBuf::from(format!("/fake-logs/{}.log", id.0))
    }
    fn tail(&self, id: &InstanceId, n: usize) -> Result<Vec<String>, StoreError> {
        let lines = self.lines(id);
        Ok(lines[lines.len().saturating_sub(n)..].to_vec())
    }
    fn read_from(&self, id: &InstanceId, offset: u64) -> Result<(Vec<u8>, u64), StoreError> {
        let bytes = self.bytes(id);
        // An offset past the end means the log was rotated: start again from the top.
        let start = usize::try_from(offset)
            .ok()
            .filter(|start| *start <= bytes.len())
            .unwrap_or(0);
        Ok((bytes[start..].to_vec(), bytes.len() as u64))
    }
    fn end_offset(&self, id: &InstanceId) -> Result<u64, StoreError> {
        Ok(self.bytes(id).len() as u64)
    }
    fn part_len(&self, id: &InstanceId, part: LogPart) -> Result<u64, StoreError> {
        Ok(self.part_bytes(id, part).len() as u64)
    }
    fn read_part(
        &self,
        id: &InstanceId,
        part: LogPart,
        offset: u64,
        max: usize,
    ) -> Result<Vec<u8>, StoreError> {
        let bytes = self.part_bytes(id, part);
        let start = usize::try_from(offset).map_or(bytes.len(), |o| o.min(bytes.len()));
        let end = start + max.min(READ_MAX).min(bytes.len() - start);
        Ok(bytes[start..end].to_vec())
    }
    fn rotate_if_large(&self, id: &InstanceId) -> Result<(), StoreError> {
        let mut st = lock_of(&self.state);
        *st.rotations.entry(id.clone()).or_default() += 1;
        st.fail_rotation.take().map_or(Ok(()), Err)
    }
    fn list(&self) -> Result<Vec<(InstanceId, Timestamp)>, StoreError> {
        let st = lock_of(&self.state);
        Ok(st.mtimes.iter().map(|(id, at)| (id.clone(), *at)).collect())
    }
    fn delete(&self, id: &InstanceId, listed_mtime: Timestamp) -> Result<(), StoreError> {
        let mut st = lock_of(&self.state);
        if st.mtimes.get(id) == Some(&listed_mtime) {
            st.lines.remove(id);
            st.partial.remove(id);
            st.rotated.remove(id);
            st.mtimes.remove(id);
        }
        Ok(())
    }
    fn mark(&self, id: &InstanceId, line: &str) -> Result<(), StoreError> {
        let failure = lock_of(&self.state).fail_mark.take();
        if let Some(e) = failure {
            return Err(e);
        }
        self.append(id, line);
        Ok(())
    }
}
