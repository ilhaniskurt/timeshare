//! The event log as JSON lines: `events.jsonl`, and `events.1.jsonl` as the one rotated copy.
//!
//! Each line is the envelope `{"schema": <SCHEMA>, "value": <event>}`. The `seq` file holds the
//! last seq, so `last_seq` normally never reads the log. Appends take the write flock on
//! `events.lock`; `after` and `last_seq` take the shared one.
//!
//! A line that is not valid UTF-8 or JSON, has the wrong shape or a schema above ours is
//! skipped: a crash can tear the last line, and one bad line must not hide the others. A line of
//! an older schema is read.

use crate::fsx::{
    ReadError, ReadFailure, envelope_bytes, io_err, lock_file, open_or_none, read_file,
    reads_schema, write_file,
};
use crate::store_json::SEQ_FILE;
use fd_lock::RwLock;
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use timeshare_app::ports::events::EventLog;
use timeshare_app::ports::store::StoreError;
use timeshare_domain::event::{Event, NewEvent};

const ROTATE_ABOVE: u64 = 5 * 1024 * 1024;
const BLOCK: usize = 64 * 1024;

#[derive(Deserialize)]
struct Line {
    schema: u32,
    value: Event,
}

fn parse_line(bytes: &[u8]) -> Option<Event> {
    let line: Line = serde_json::from_slice(bytes).ok()?;
    reads_schema(line.schema).then_some(line.value)
}

/// The event log of one root directory.
pub struct JsonlEventLog {
    root: PathBuf,
}

impl JsonlEventLog {
    /// Files are created when first written.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn current(&self) -> PathBuf {
        self.root.join("events.jsonl")
    }

    fn rotated(&self) -> PathBuf {
        self.root.join("events.1.jsonl")
    }

    fn seq_path(&self) -> PathBuf {
        self.root.join(SEQ_FILE)
    }

    fn lock_file(&self) -> Result<RwLock<File>, StoreError> {
        lock_file(&self.root, "events.lock")
    }

    /// The last seq. A missing or corrupt `seq` file is rebuilt from the tails of the log
    /// files, so that a lost counter never makes a seq repeat. A `seq` file of a schema
    /// above ours is an error; one of an older schema is read. The caller holds the lock.
    fn read_seq(&self) -> Result<u64, StoreError> {
        match read_file::<u64>(&self.seq_path()) {
            Ok(Some(seq)) => Ok(seq),
            Ok(None)
            | Err(ReadError {
                cause: ReadFailure::Io(_),
                ..
            }) => {
                let current = last_valid_seq(&self.current())?;
                let rotated = last_valid_seq(&self.rotated())?;
                Ok(current.max(rotated).unwrap_or(0))
            }
            Err(
                e @ ReadError {
                    cause: ReadFailure::Schema { .. },
                    ..
                },
            ) => Err(e.into()),
        }
    }

    /// Moves a log over the size limit to the rotated name, replacing the old copy.
    fn rotate_if_over(&self) -> Result<(), StoreError> {
        let current = self.current();
        match fs::metadata(&current) {
            Ok(m) if m.len() > ROTATE_ABOVE => {
                fs::rename(&current, self.rotated()).map_err(|e| io_err(&current, e))
            }
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_err(&current, e)),
        }
    }

    fn write_line(&self, event: &Event) -> Result<(), StoreError> {
        let path = self.current();
        let io = |e| io_err(&path, e);
        let mut file = File::options()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .map_err(io)?;
        let mut line = Vec::new();
        // A crash can leave a line without its newline: end it, so this event starts a line.
        if file.metadata().map_err(io)?.len() > 0 {
            let mut last = [0u8];
            file.seek(SeekFrom::End(-1)).map_err(io)?;
            file.read_exact(&mut last).map_err(io)?;
            if last[0] != b'\n' {
                line.push(b'\n');
            }
        }
        line.extend(envelope_bytes(event)?);
        file.write_all(&line).map_err(io)?;
        file.sync_data().map_err(io)
    }
}

/// Calls `visit` on every event of the file, in file order, and skips the bad lines.
fn scan_file(path: &Path, mut visit: impl FnMut(Event) -> bool) -> Result<(), StoreError> {
    let Some(file) = open_or_none(path)? else {
        return Ok(());
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|e| io_err(path, e))?
            == 0
        {
            return Ok(());
        }
        if let Some(event) = parse_line(&line)
            && !visit(event)
        {
            return Ok(());
        }
    }
}

fn first_seq(path: &Path) -> Result<Option<u64>, StoreError> {
    let mut first = None;
    scan_file(path, |e| {
        first = Some(e.seq);
        false
    })?;
    Ok(first)
}

/// The seq of the last valid line of the file, found by reading blocks from the end.
fn last_valid_seq(path: &Path) -> Result<Option<u64>, StoreError> {
    let Some(mut file) = open_or_none(path)? else {
        return Ok(None);
    };
    let io = |e| io_err(path, e);
    let mut pos = file.metadata().map_err(io)?.len();
    let mut buf: Vec<u8> = Vec::new();
    // Lines of `buf` from this index on were looked at already.
    let mut done_from = 0;
    while pos > 0 {
        let size = usize::try_from(pos).map_or(BLOCK, |left| left.min(BLOCK));
        pos -= size as u64;
        let mut block = vec![0; size];
        file.seek(SeekFrom::Start(pos)).map_err(io)?;
        file.read_exact(&mut block).map_err(io)?;
        done_from += block.len();
        buf.splice(0..0, block);
        // Before the first newline the line may continue in the next block.
        let start = if pos == 0 {
            0
        } else {
            match buf.iter().position(|b| *b == b'\n') {
                Some(nl) => nl + 1,
                None => continue,
            }
        };
        let found = buf[start..done_from]
            .split(|b| *b == b'\n')
            .rev()
            .find_map(parse_line);
        if let Some(event) = found {
            return Ok(Some(event.seq));
        }
        done_from = start;
    }
    Ok(None)
}

impl EventLog for JsonlEventLog {
    fn append(&self, e: NewEvent) -> Result<u64, StoreError> {
        let mut lock = self.lock_file()?;
        let _guard = lock.write().map_err(|e| io_err(&self.root, e))?;
        let seq = self.read_seq()?.saturating_add(1);
        // The counter first: a crash in between leaves a gap in the seqs, never a repeat.
        write_file(&self.seq_path(), &seq)?;
        self.rotate_if_over()?;
        self.write_line(&e.with_seq(seq))?;
        Ok(seq)
    }

    fn visit_after(&self, seq: u64, visit: &mut dyn FnMut(&Event)) -> Result<(), StoreError> {
        let lock = self.lock_file()?;
        let _guard = lock.read().map_err(|e| io_err(&self.root, e))?;
        let mut take = |e: Event| {
            if e.seq > seq {
                visit(&e);
            }
            true
        };
        // The rotated copy holds the older events: read it only when the current file starts
        // after the first event that is wanted.
        let current = self.current();
        let wanted_in_rotated =
            first_seq(&current)?.is_none_or(|first| first > seq.saturating_add(1));
        if wanted_in_rotated {
            scan_file(&self.rotated(), &mut take)?;
        }
        scan_file(&current, &mut take)?;
        Ok(())
    }

    fn last_seq(&self) -> Result<u64, StoreError> {
        let lock = self.lock_file()?;
        let _guard = lock.read().map_err(|e| io_err(&self.root, e))?;
        self.read_seq()
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use crate::fsx::SCHEMA;
    use proptest::prelude::*;
    use timeshare_domain::event::EventKind;
    use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName};
    use timeshare_domain::time::Timestamp;

    pub(super) fn event(seq: u64, kind: EventKind) -> Event {
        Event {
            seq,
            at: Timestamp(1),
            project: ProjectId("app-00000000".into()),
            instance: InstanceId("app-00000000.web.00000000.0".into()),
            service: ServiceName("web".into()),
            actor: None,
            kind,
        }
    }

    pub(super) fn fail(error: impl std::fmt::Display) -> TestCaseError {
        TestCaseError::fail(error.to_string())
    }

    /// The stored line of `event`.
    pub(super) fn line_of(event: &Event) -> Result<Vec<u8>, TestCaseError> {
        envelope_bytes(event).map_err(fail)
    }

    fn new_event() -> NewEvent {
        NewEvent {
            at: Timestamp(1),
            project: ProjectId("app-00000000".into()),
            instance: InstanceId("app-00000000.web.00000000.0".into()),
            service: ServiceName("web".into()),
            actor: None,
            kind: EventKind::Started,
        }
    }

    /// The seqs of the events after `after`.
    pub(super) fn seqs_after(log: &JsonlEventLog, after: u64) -> Result<Vec<u64>, StoreError> {
        let mut seqs = Vec::new();
        log.visit_after(after, &mut |e| seqs.push(e.seq))?;
        Ok(seqs)
    }

    fn kind() -> impl Strategy<Value = EventKind> {
        prop_oneof![
            Just(EventKind::Started),
            Just(EventKind::HolderJoined),
            Just(EventKind::HolderLeft),
            any::<Option<String>>().prop_map(|note| EventKind::Restarted { note }),
            any::<Option<String>>().prop_map(|note| EventKind::NoteChanged { note }),
            any::<Option<i32>>().prop_map(|code| EventKind::Crashed { code }),
            any::<u64>().prop_map(|t| EventKind::Lingering {
                until: Timestamp(t)
            }),
        ]
    }

    /// One line of a log file.
    #[derive(Clone, Debug)]
    enum Piece {
        Valid(u64),
        OtherSchema(u64),
        /// `len` bytes of one byte value; longer than a read block when it is large.
        Junk(usize, u8),
        /// A valid line cut short by a crash.
        Torn(u64, usize),
    }

    fn piece() -> impl Strategy<Value = Piece> {
        prop_oneof![
            4 => (1u64..10_000).prop_map(Piece::Valid),
            1 => (1u64..10_000).prop_map(Piece::OtherSchema),
            2 => (0usize..150_000, any::<u8>()).prop_map(|(n, b)| Piece::Junk(n, b)),
            1 => (1u64..10_000, 1usize..40).prop_map(|(seq, cut)| Piece::Torn(seq, cut)),
        ]
    }

    fn line_bytes(piece: &Piece) -> Result<Vec<u8>, TestCaseError> {
        Ok(match piece {
            Piece::Valid(seq) => line_of(&event(*seq, EventKind::Started))?,
            Piece::OtherSchema(seq) => {
                let valid =
                    String::from_utf8(line_of(&event(*seq, EventKind::Started))?).map_err(fail)?;
                valid
                    .replace(
                        &format!("\"schema\":{SCHEMA}"),
                        &format!("\"schema\":{}", SCHEMA + 8),
                    )
                    .into_bytes()
            }
            Piece::Junk(len, byte) => {
                let byte = if *byte == b'\n' { b'x' } else { *byte };
                let mut line = vec![byte; *len];
                line.push(b'\n');
                line
            }
            Piece::Torn(seq, cut) => {
                let full = line_of(&event(*seq, EventKind::Started))?;
                let mut line = full[..(*cut).min(full.len() - 2)].to_vec();
                line.push(b'\n');
                line
            }
        })
    }

    proptest! {
        #[test]
        fn a_line_round_trips_through_the_envelope(seq in any::<u64>(), kind in kind()) {
            let sent = event(seq, kind);
            prop_assert_eq!(parse_line(&line_of(&sent)?), Some(sent));
        }

        #[test]
        fn a_bad_line_is_skipped_without_panicking(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
            let _ = parse_line(&bytes);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(40))]

        #[test]
        fn the_last_valid_seq_matches_a_forward_scan(
            pieces in prop::collection::vec(piece(), 0..8),
            keep_final_newline in any::<bool>(),
        ) {
            let mut content: Vec<u8> = Vec::new();
            for piece in &pieces {
                content.extend(line_bytes(piece)?);
            }
            if !keep_final_newline && content.last() == Some(&b'\n') {
                content.pop();
            }
            let dir = tempfile::tempdir().map_err(fail)?;
            let path = dir.path().join("events.jsonl");
            fs::write(&path, &content).map_err(fail)?;

            let expected = content
                .split(|b| *b == b'\n')
                .filter_map(parse_line)
                .next_back()
                .map(|e| e.seq);
            prop_assert_eq!(last_valid_seq(&path).map_err(fail)?, expected);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        #[test]
        fn after_returns_the_newer_events_in_order_and_a_lost_counter_is_rebuilt(
            count in 0usize..8,
            after in 0u64..10,
        ) {
            let dir = tempfile::tempdir().map_err(fail)?;
            let log = JsonlEventLog::new(dir.path().to_path_buf());
            for _ in 0..count {
                log.append(new_event()).map_err(fail)?;
            }
            prop_assert_eq!(log.last_seq().map_err(fail)?, count as u64);

            let got = seqs_after(&log, after).map_err(fail)?;
            let expected: Vec<u64> = (after + 1..=count as u64).collect();
            prop_assert_eq!(got, expected);

            fs::remove_file(dir.path().join("seq")).unwrap_or_default();
            prop_assert_eq!(log.last_seq().map_err(fail)?, count as u64);
            prop_assert_eq!(log.append(new_event()).map_err(fail)?, count as u64 + 1);
        }
    }
}

#[cfg(test)]
mod edge_tests {
    use super::properties::{event, line_of, seqs_after};
    use super::*;
    use timeshare_app::testing::TestResult;
    use timeshare_domain::event::EventKind;

    #[track_caller]
    fn write_events(dir: &Path, seqs: &[u64]) -> TestResult {
        let mut bytes: Vec<u8> = Vec::new();
        for seq in seqs {
            bytes.extend(line_of(&event(*seq, EventKind::Started))?);
        }
        fs::write(dir.join("events.jsonl"), bytes)?;
        Ok(())
    }

    #[test]
    fn a_missing_file_is_empty_but_any_other_error_is_reported() -> TestResult {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("events.jsonl");
        assert!(scan_file(&missing, |_| true).is_ok());
        assert_eq!(last_valid_seq(&missing)?, None);
        assert!(
            JsonlEventLog::new(dir.path().to_path_buf())
                .rotate_if_over()
                .is_ok()
        );

        // A path below a regular file fails with "not a directory", not "not found".
        let plain = dir.path().join("plain-file");
        fs::write(&plain, b"x")?;
        let below = plain.join("events.jsonl");
        assert!(scan_file(&below, |_| true).is_err());
        assert!(last_valid_seq(&below).is_err());
        assert!(JsonlEventLog::new(plain).rotate_if_over().is_err());
        Ok(())
    }

    #[test]
    fn rotation_starts_above_the_limit_not_at_it() -> TestResult {
        let dir = tempfile::tempdir()?;
        let log = JsonlEventLog::new(dir.path().to_path_buf());
        let file = File::create(log.current())?;

        file.set_len(ROTATE_ABOVE)?;
        log.rotate_if_over()?;
        assert!(log.current().exists(), "a file of exactly the limit stays");

        file.set_len(ROTATE_ABOVE + 1)?;
        log.rotate_if_over()?;
        assert!(!log.current().exists());
        assert!(log.rotated().exists());
        Ok(())
    }

    #[test]
    fn after_reads_the_rotated_copy_only_when_it_can_hold_wanted_events() -> TestResult {
        let dir = tempfile::tempdir()?;
        write_events(dir.path(), &[3, 4])?;
        // Reading this "file" fails, so a read of the rotated copy shows as an error.
        fs::create_dir(dir.path().join("events.1.jsonl"))?;
        let log = JsonlEventLog::new(dir.path().to_path_buf());
        let seqs = |after: u64| seqs_after(&log, after);

        assert_eq!(seqs(2)?, vec![3, 4], "the current file starts at 3");
        assert_eq!(seqs(3)?, vec![4]);
        assert!(seqs(1).is_err(), "event 2 could be in the rotated copy");
        Ok(())
    }
}
