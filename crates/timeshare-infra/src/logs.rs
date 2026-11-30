//! Per-instance raw log files: `logs/<id>.log` and one rotated copy `logs/<id>.log.1`.
//! Rotation copies and truncates, so a child that holds the log open keeps writing to it.
//!
//! Copy-truncate has two known gaps, accepted for a dev log:
//! - Lines the child writes between the copy and the truncate are in neither file: they
//!   are lost.
//! - A reader whose offset is below the new length after a rotation (the child already
//!   wrote that much again) is not seen as rotated: `read_from` goes on from that offset
//!   and skips the new bytes before it. Only an offset past the end restarts at 0.

use crate::fsx::{io_err, open_or_none, read_dir_or_empty, remove_file, safe_id};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use timeshare_app::ports::logs::{LogPart, LogSink};
use timeshare_app::ports::store::StoreError;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::time::Timestamp;

const ROTATE_ABOVE: u64 = 20 * 1024 * 1024;
const READ_MAX: u64 = 1024 * 1024;
const TAIL_BLOCK: usize = 8 * 1024;
/// `tail` reads at most this much, so a log without newlines stays cheap.
const TAIL_MAX: usize = 4 * 1024 * 1024;

/// The log files of one root directory.
pub struct FileLogSink {
    root: PathBuf,
}

impl FileLogSink {
    /// The `logs` directory is created when first written.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    fn log_path(&self, id: &InstanceId) -> Result<PathBuf, StoreError> {
        Ok(self.dir().join(format!("{}.log", safe_id(&id.0)?)))
    }

    fn rotated_path(&self, id: &InstanceId) -> Result<PathBuf, StoreError> {
        Ok(self.dir().join(format!("{}.log.1", safe_id(&id.0)?)))
    }

    fn part_path(&self, id: &InstanceId, part: LogPart) -> Result<PathBuf, StoreError> {
        match part {
            LogPart::Rotated => self.rotated_path(id),
            LogPart::Current => self.log_path(id),
        }
    }

    /// The newest modification time of the log and its rotated copy.
    fn newest_mtime(&self, id: &InstanceId) -> Result<Option<Timestamp>, StoreError> {
        let mut newest = None;
        for path in [self.log_path(id)?, self.rotated_path(id)?] {
            newest = newest.max(mtime_of(&path)?);
        }
        Ok(newest)
    }
}

fn mtime_of(path: &Path) -> Result<Option<Timestamp>, StoreError> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(timestamp(&meta, path)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, e)),
    }
}

fn timestamp(meta: &fs::Metadata, path: &Path) -> Result<Timestamp, StoreError> {
    let since_epoch = meta
        .modified()
        .map_err(|e| io_err(path, e))?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(Timestamp::from_unix(since_epoch))
}

impl LogSink for FileLogSink {
    /// Where the log is. The other methods reject an id that could leave the directory.
    fn path(&self, id: &InstanceId) -> PathBuf {
        self.dir().join(format!("{}.log", id.0))
    }

    fn tail(&self, id: &InstanceId, n: usize) -> Result<Vec<String>, StoreError> {
        let path = self.log_path(id)?;
        let Some(mut file) = open_or_none(&path)? else {
            return Ok(Vec::new());
        };
        let io = |e| io_err(&path, e);
        let mut pos = file.metadata().map_err(io)?.len();
        let mut chunks = Vec::new();
        let mut newlines = 0;
        let mut read = 0;
        // n lines end in n newlines, and one more marks where the first of them starts.
        while pos > 0 && newlines <= n && read < TAIL_MAX {
            let size = usize::try_from(pos).map_or(TAIL_BLOCK, |left| left.min(TAIL_BLOCK));
            pos -= size as u64;
            read += size;
            let mut block = vec![0; size];
            file.seek(SeekFrom::Start(pos)).map_err(io)?;
            file.read_exact(&mut block).map_err(io)?;
            #[expect(
                clippy::naive_bytecount,
                reason = "a block is 8 KiB at most, and the faster count needs a new dependency (`bytecount`)"
            )]
            let found = block.iter().filter(|b| **b == b'\n').count();
            newlines += found;
            chunks.push(block);
        }
        chunks.reverse();
        let text = String::from_utf8_lossy(&chunks.concat()).into_owned();
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let first = lines.len().saturating_sub(n);
        Ok(lines[first..].iter().map(|l| (*l).to_owned()).collect())
    }

    fn read_from(&self, id: &InstanceId, offset: u64) -> Result<(Vec<u8>, u64), StoreError> {
        let path = self.log_path(id)?;
        let Some(mut file) = open_or_none(&path)? else {
            return Ok((Vec::new(), 0));
        };
        let io = |e| io_err(&path, e);
        // An offset past the end means the log was rotated: start again from the top.
        let start = if offset > file.metadata().map_err(io)?.len() {
            0
        } else {
            offset
        };
        file.seek(SeekFrom::Start(start)).map_err(io)?;
        let mut bytes = Vec::new();
        file.take(READ_MAX).read_to_end(&mut bytes).map_err(io)?;
        let end = start + bytes.len() as u64;
        Ok((bytes, end))
    }

    fn end_offset(&self, id: &InstanceId) -> Result<u64, StoreError> {
        let path = self.log_path(id)?;
        match fs::metadata(&path) {
            Ok(meta) => Ok(meta.len()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(io_err(&path, e)),
        }
    }

    fn part_len(&self, id: &InstanceId, part: LogPart) -> Result<u64, StoreError> {
        let path = self.part_path(id, part)?;
        match fs::metadata(&path) {
            Ok(meta) => Ok(meta.len()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(io_err(&path, e)),
        }
    }

    fn read_part(
        &self,
        id: &InstanceId,
        part: LogPart,
        offset: u64,
        max: usize,
    ) -> Result<Vec<u8>, StoreError> {
        let path = self.part_path(id, part)?;
        let Some(mut file) = open_or_none(&path)? else {
            return Ok(Vec::new());
        };
        let io = |e| io_err(&path, e);
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        let mut bytes = Vec::new();
        let cap = (max as u64).min(READ_MAX);
        file.take(cap).read_to_end(&mut bytes).map_err(io)?;
        Ok(bytes)
    }

    fn rotate_if_large(&self, id: &InstanceId) -> Result<(), StoreError> {
        let path = self.log_path(id)?;
        if self.end_offset(id)? <= ROTATE_ABOVE {
            return Ok(());
        }
        // Copy and truncate, never rename: the child keeps its O_APPEND descriptor on this
        // inode, and its next write must land in `<id>.log`.
        let rotated = self.rotated_path(id)?;
        fs::copy(&path, &rotated).map_err(|e| io_err(&rotated, e))?;
        let log = File::options()
            .write(true)
            .open(&path)
            .map_err(|e| io_err(&path, e))?;
        log.set_len(0).map_err(|e| io_err(&path, e))
    }

    fn list(&self) -> Result<Vec<(InstanceId, Timestamp)>, StoreError> {
        let mut newest: BTreeMap<String, Timestamp> = BTreeMap::new();
        for entry in read_dir_or_empty(&self.dir())? {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let id = name
                .strip_suffix(".log.1")
                .or_else(|| name.strip_suffix(".log"));
            let Some(id) = id.filter(|id| !id.starts_with('.') && safe_id(id).is_ok()) else {
                continue;
            };
            // None: removed since the listing.
            if let Some(mtime) = mtime_of(&entry.path())? {
                let slot = newest.entry(id.to_owned()).or_insert(mtime);
                *slot = (*slot).max(mtime);
            }
        }
        Ok(newest
            .into_iter()
            .map(|(id, at)| (InstanceId(id), at))
            .collect())
    }

    fn delete(&self, id: &InstanceId, listed_mtime: Timestamp) -> Result<(), StoreError> {
        if self.newest_mtime(id)? != Some(listed_mtime) {
            return Ok(());
        }
        remove_file(&self.log_path(id)?)?;
        remove_file(&self.rotated_path(id)?)
    }

    fn mark(&self, id: &InstanceId, line: &str) -> Result<(), StoreError> {
        let path = self.log_path(id)?;
        let io = |e| io_err(&path, e);
        fs::create_dir_all(self.dir()).map_err(io)?;
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(io)?;
        file.write_all(format!("{line}\n").as_bytes()).map_err(io)
    }
}
