//! Telemetry tallies as JSON files: one per UTC day, older days folded into month files.
//!
//! Layout under the root: `days/YYYY-MM-DD.json`, `months/YYYY-MM.json`, `lock`, `folded`
//! (the day the last fold ran) and `errors.log`. Every JSON file is the store envelope.
//! `add` holds the write flock on `lock`, `load` the shared one.
//!
//! Files are replaced atomically but not fsynced: counters need no power-loss durability,
//! and an fsync per fact would slow the commands that record them.
//!
//! A day or month file that cannot be read, is torn or has a schema above ours is skipped by
//! `load`. `add` treats such a file for today as empty and overwrites it.

use crate::fsx::{
    guard_newer_schema, io_err, lock_file, read_dir_or_empty, read_file, write_file_volatile,
};
use fd_lock::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use timeshare_app::ports::store::StoreError;
use timeshare_app::ports::telemetry::{Period, PeriodKey, TelemetryStore};
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{DAY_FILE_DAYS, Day, Month, Tallies, Tally};
use timeshare_domain::time::Timestamp;

/// An error log larger than this gets no more lines.
const ERROR_LOG_CAP: u64 = 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
struct MonthFile {
    tallies: Tallies,
    /// The days already merged into `tallies`: a crash before the day files are deleted
    /// must not count them twice.
    folded_days: BTreeSet<Day>,
}

/// The telemetry store of one root directory.
pub struct JsonTelemetryStore {
    root: PathBuf,
    today: Box<dyn Fn() -> Day + Send + Sync>,
}

fn utc_today() -> Day {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Day::of(Timestamp::from_unix(since_epoch))
}

impl JsonTelemetryStore {
    /// Files are created when first written. "Today" for the fold is the real UTC day.
    pub fn new(root: PathBuf) -> Self {
        Self::with_today(root, utc_today)
    }

    /// Like [`JsonTelemetryStore::new`], with "today" for the fold taken from `today`.
    pub fn with_today(root: PathBuf, today: impl Fn() -> Day + Send + Sync + 'static) -> Self {
        Self {
            root,
            today: Box::new(today),
        }
    }

    fn days_dir(&self) -> PathBuf {
        self.root.join("days")
    }

    fn months_dir(&self) -> PathBuf {
        self.root.join("months")
    }

    fn day_path(&self, day: Day) -> PathBuf {
        self.days_dir().join(format!("{day}.json"))
    }

    fn month_path(&self, month: Month) -> PathBuf {
        self.months_dir().join(format!("{month}.json"))
    }

    fn lock_file(&self) -> Result<RwLock<File>, StoreError> {
        lock_file(&self.root, "lock")
    }

    /// The caller holds the write lock.
    fn add_locked(
        &self,
        day: Day,
        project: Option<&ProjectId>,
        delta: &Tally,
    ) -> Result<(), StoreError> {
        let path = self.day_path(day);
        // A file a newer build wrote is kept; a torn or missing one is replaced.
        guard_newer_schema(&path)?;
        let mut tallies = read_file::<Tallies>(&path)
            .ok()
            .flatten()
            .unwrap_or_default();
        tallies.add(project, delta);
        write_file_volatile(&path, &tallies)?;
        let today = (self.today)();
        let marker = self.root.join("folded");
        if read_file::<Day>(&marker).ok().flatten() != Some(today) {
            self.fold(today)?;
            write_file_volatile(&marker, &today)?;
        }
        Ok(())
    }

    /// Merges the day files older than the fold limit into their month files and deletes
    /// them. A month file or day file that cannot be read is left alone.
    fn fold(&self, today: Day) -> Result<(), StoreError> {
        let cutoff = today.minus_days(DAY_FILE_DAYS);
        let mut groups: BTreeMap<Month, Vec<Day>> = BTreeMap::new();
        for (day, _) in list_days(&self.days_dir())? {
            if day < cutoff {
                groups.entry(day.month()).or_default().push(day);
            }
        }
        for (month, days) in groups {
            self.fold_month(month, days)?;
        }
        Ok(())
    }

    /// Merges `days` into the file of `month` and deletes their day files.
    fn fold_month(&self, month: Month, days: Vec<Day>) -> Result<(), StoreError> {
        let month_path = self.month_path(month);
        let Ok(existing) = read_file::<MonthFile>(&month_path) else {
            return Ok(());
        };
        let mut file = existing.unwrap_or_default();
        let mut readable = Vec::new();
        let mut changed = false;
        for day in days {
            let path = self.day_path(day);
            let Ok(Some(tallies)) = read_file::<Tallies>(&path) else {
                continue;
            };
            if file.folded_days.insert(day) {
                file.tallies.merge(&tallies);
                changed = true;
            }
            readable.push(path);
        }
        if changed {
            write_file_volatile(&month_path, &file)?;
        }
        readable.iter().try_for_each(|path| remove_volatile(path))
    }

    /// One line per failed `add`, until the log passes [`ERROR_LOG_CAP`]. Failing to write
    /// the log is ignored.
    fn log_error(&self, day: Day, error: &StoreError) {
        let path = self.root.join("errors.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > ERROR_LOG_CAP) {
            return;
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "this log is where a failed telemetry write is reported; when it fails too, nowhere is left"
        )]
        let _ = (|| -> io::Result<()> {
            fs::create_dir_all(&self.root)?;
            let mut file = File::options().create(true).append(true).open(&path)?;
            let line = format!("{day} {error}").replace('\n', " ");
            file.write_all(format!("{line}\n").as_bytes())
        })();
    }
}

/// Removes `path` without a directory sync; a missing file is fine.
fn remove_volatile(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(path, e)),
    }
}

/// The files of `dir` whose names are `<date>.json`, sorted by date. A missing directory is
/// empty.
fn list_days(dir: &Path) -> Result<Vec<(Day, PathBuf)>, StoreError> {
    let mut found = list_dated(dir, Day::parse)?;
    found.sort();
    Ok(found)
}

fn list_months(dir: &Path) -> Result<Vec<(Month, PathBuf)>, StoreError> {
    let mut found = list_dated(dir, Month::parse)?;
    found.sort();
    Ok(found)
}

fn list_dated<K>(
    dir: &Path,
    parse: impl Fn(&str) -> Option<K>,
) -> Result<Vec<(K, PathBuf)>, StoreError> {
    let mut found = Vec::new();
    for entry in read_dir_or_empty(dir)? {
        let name = entry.file_name();
        if let Some(key) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .and_then(&parse)
        {
            found.push((key, entry.path()));
        }
    }
    Ok(found)
}

impl TelemetryStore for JsonTelemetryStore {
    fn add(&self, day: Day, project: Option<&ProjectId>, delta: &Tally) -> Result<(), StoreError> {
        let result = (|| {
            let mut lock = self.lock_file()?;
            let _guard = lock.write().map_err(|e| io_err(&self.root, e))?;
            self.add_locked(day, project, delta)
        })();
        if let Err(e) = &result {
            self.log_error(day, e);
        }
        result
    }

    fn load(&self, from: Option<Day>) -> Result<Vec<Period>, StoreError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let lock = self.lock_file()?;
        let _guard = lock.read().map_err(|e| io_err(&self.root, e))?;
        let mut periods = Vec::new();
        // Days a month file lists are counted there: a crash can leave their day files.
        let mut folded = BTreeSet::new();
        for (month, path) in list_months(&self.months_dir())? {
            if from.is_some_and(|f| month.last_day() < f) {
                continue;
            }
            if let Ok(Some(file)) = read_file::<MonthFile>(&path) {
                folded.extend(file.folded_days);
                periods.push(Period {
                    key: PeriodKey::Month(month),
                    tallies: file.tallies,
                });
            }
        }
        for (day, path) in list_days(&self.days_dir())? {
            if from.is_some_and(|f| day < f) || folded.contains(&day) {
                continue;
            }
            if let Ok(Some(tallies)) = read_file::<Tallies>(&path) {
                periods.push(Period {
                    key: PeriodKey::Day(day),
                    tallies,
                });
            }
        }
        Ok(periods)
    }

    fn root(&self) -> PathBuf {
        self.root.clone()
    }
}
