//! File idioms shared by the file-backed adapters: the envelope, atomic writes, the schema
//! guard, lock files, and "missing means empty" reads.
//!
//! Every JSON file is the envelope `{"schema": <SCHEMA>, "value": <domain value>}`. A write goes to
//! a temp file in the same directory and is renamed over the target, so a crash leaves no
//! partial file.

use fd_lock::RwLock;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, DirEntry, File};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use timeshare_app::ports::store::StoreError;
use timeshare_domain::ids::is_file_name;

/// 2: an instance key can have a variant (`InstanceKey.variant`). A binary of schema 1 reads a
/// variant instance as the default instance of its checkout, so it must refuse the file.
///
/// This build reads every file of schema [`OLDEST_SCHEMA`] to `SCHEMA` (the serde defaults
/// cover the older shapes) and writes `SCHEMA`. It refuses a file above `SCHEMA`, and it never
/// overwrites an instance file of an older schema (see [`guard_older_schema`]).
pub(crate) const SCHEMA: u32 = 2;

/// The first schema that was ever written; a file of schema 0 is not ours.
const OLDEST_SCHEMA: u32 = 1;

/// Whether this build reads a file of this schema.
pub(crate) fn reads_schema(schema: u32) -> bool {
    (OLDEST_SCHEMA..=SCHEMA).contains(&schema)
}

/// The directory under the state root that holds one directory per project.
pub(crate) const PROJECTS_DIR: &str = "projects";

#[derive(Serialize)]
struct Envelope<'a, T> {
    schema: u32,
    value: &'a T,
}

#[derive(Deserialize)]
struct SchemaOnly {
    schema: u32,
}

#[derive(Deserialize)]
struct Owned<T> {
    value: T,
}

/// Why one file could not be read as an envelope.
#[derive(Debug)]
pub(crate) struct ReadError {
    pub(crate) path: PathBuf,
    pub(crate) cause: ReadFailure,
}

#[derive(Debug)]
pub(crate) enum ReadFailure {
    /// The file cannot be read or parsed; the text has no path in it.
    Io(String),
    Schema {
        found: u32,
    },
}

impl ReadError {
    fn io(path: &Path, e: impl std::fmt::Display) -> Self {
        Self {
            path: path.to_owned(),
            cause: ReadFailure::Io(e.to_string()),
        }
    }

    /// The failure without the path.
    pub(crate) fn reason(&self) -> String {
        match &self.cause {
            ReadFailure::Io(reason) => reason.clone(),
            ReadFailure::Schema { found } => schema_error(*found).to_string(),
        }
    }
}

impl From<ReadError> for StoreError {
    fn from(e: ReadError) -> Self {
        match e.cause {
            ReadFailure::Io(reason) => io_err(&e.path, reason),
            ReadFailure::Schema { found } => schema_error(found),
        }
    }
}

fn schema_error(found: u32) -> StoreError {
    StoreError::Schema {
        found,
        ours: SCHEMA,
    }
}

pub(crate) fn io_err(path: &Path, e: impl std::fmt::Display) -> StoreError {
    StoreError::Io(format!("{}: {e}", path.display()))
}

/// Rejects an id that could leave its directory.
pub(crate) fn safe_id(id: &str) -> Result<&str, StoreError> {
    if is_file_name(id) {
        Ok(id)
    } else {
        Err(StoreError::Io(format!("unsafe id '{id}'")))
    }
}

/// Checks the `schema` of one JSON document: this build reads it when it is not above `SCHEMA`.
fn check_schema(path: &Path, text: &str) -> Result<(), ReadError> {
    let head: SchemaOnly = serde_json::from_str(text).map_err(|e| ReadError::io(path, e))?;
    if reads_schema(head.schema) {
        Ok(())
    } else {
        Err(ReadError {
            path: path.to_owned(),
            cause: ReadFailure::Schema { found: head.schema },
        })
    }
}

/// Checks the schema of the envelope in `text` and returns its value.
fn parse_envelope<T: DeserializeOwned>(path: &Path, text: &str) -> Result<T, ReadError> {
    check_schema(path, text)?;
    let owned: Owned<T> = serde_json::from_str(text).map_err(|e| ReadError::io(path, e))?;
    Ok(owned.value)
}

pub(crate) fn envelope_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, StoreError> {
    let mut bytes = serde_json::to_vec(&Envelope {
        schema: SCHEMA,
        value,
    })
    .map_err(|e| StoreError::Io(format!("cannot serialize: {e}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// A missing file is `Ok(None)`.
pub(crate) fn read_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, ReadError> {
    match fs::read_to_string(path) {
        Ok(text) => parse_envelope(path, &text).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ReadError::io(path, e)),
    }
}

pub(crate) fn write_file<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    write_atomic(path, &envelope_bytes(value)?, true)
}

/// Like [`write_file`], atomic but without fsync: readers never see a torn file, a power
/// loss may lose the write. For files that need no durability, such as telemetry.
pub(crate) fn write_file_volatile<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    write_atomic(path, &envelope_bytes(value)?, false)
}

/// Like [`write_file`], but never over a file that a newer build wrote. A file of an older
/// schema is replaced: it is upgraded in place.
pub(crate) fn write_guarded<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    guard_newer_schema(path)?;
    write_file(path, value)
}

/// Like [`write_guarded`], and never over a file of an older schema either: for the files that
/// a build of that schema may still read, such as the record of a running instance.
pub(crate) fn write_current_only<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    guard_newer_schema(path)?;
    guard_older_schema(path)?;
    write_file(path, value)
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Temp file in the target's directory, write, fsync, rename, fsync the directory. The
/// fsyncs are skipped unless `durable`. The temp file is removed when a step fails.
fn write_atomic(path: &Path, bytes: &[u8], durable: bool) -> Result<(), StoreError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io_err(path, "no file name"))?;
    fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let tmp = dir.join(format!(
        ".{name}.{}.{nonce:x}{:x}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> io::Result<()> {
        let mut file = File::create_new(&tmp)?;
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        if durable {
            sync_dir(dir)?;
        }
        Ok(())
    };
    write().map_err(|e| {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the write error is the one to report; a temp file that stays has a unique name and harms nothing"
        )]
        let _ = fs::remove_file(&tmp);
        io_err(path, e)
    })
}

/// Removes `path`; a missing file is fine.
pub(crate) fn remove_file(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err(path, e)),
    }
    if let Some(dir) = path.parent() {
        sync_dir(dir).map_err(|e| io_err(dir, e))?;
    }
    Ok(())
}

/// The schema of the envelope in the file; `None` when the file is missing or corrupt.
fn schema_on_disk(path: &Path) -> Option<u32> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str::<SchemaOnly>(&text)
        .ok()
        .map(|head| head.schema)
}

/// Refuses to replace a file that a newer build wrote (schema above ours). A missing or
/// corrupt file, and a file of an older schema, may be replaced.
pub(crate) fn guard_newer_schema(path: &Path) -> Result<(), StoreError> {
    match schema_on_disk(path) {
        Some(found) if found > SCHEMA => Err(schema_error(found)),
        _ => Ok(()),
    }
}

/// Refuses to replace a file of an older schema: a build of that schema may still use it
/// (a supervisor that runs the instance) and could not read a file of ours. A missing or
/// corrupt file may be replaced, and a file may always be removed.
pub(crate) fn guard_older_schema(path: &Path) -> Result<(), StoreError> {
    match schema_on_disk(path) {
        Some(found) if found < SCHEMA => Err(schema_error(found)),
        _ => Ok(()),
    }
}

/// The lock file `name` under `root`, created with `root` when missing.
pub(crate) fn lock_file(root: &Path, name: &str) -> Result<RwLock<File>, StoreError> {
    fs::create_dir_all(root).map_err(|e| io_err(root, e))?;
    let path = root.join(name);
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| io_err(&path, e))?;
    Ok(RwLock::new(file))
}

/// Creates `dir` and its missing parents with mode 0700, as the locks do.
pub(crate) fn create_private_dirs(dir: &Path) -> Result<(), StoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| io_err(dir, e))
}

/// The files of one directory that a scan read, each with its path, and the ones it
/// could not read.
pub(crate) type Scan<T> = (Vec<(PathBuf, T)>, Vec<ReadError>);

/// The envelope files `*.json` of `dir`, in path order. A hidden file (temp files too) is
/// not listed. A file that cannot be read or parsed, or whose schema is above ours, is in the
/// second list, not an error. A missing directory is empty.
pub(crate) fn scan_dir<T: DeserializeOwned>(dir: &Path) -> Result<Scan<T>, StoreError> {
    let mut paths: Vec<PathBuf> = read_dir_or_empty(dir)?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| {
            let visible = path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|n| !n.starts_with('.'));
            visible && path.extension() == Some(OsStr::new("json"))
        })
        .collect();
    paths.sort();
    let (mut values, mut skipped) = (Vec::new(), Vec::new());
    for path in paths {
        match read_file(&path) {
            Ok(value) => values.extend(value.map(|v| (path.clone(), v))),
            Err(e) => skipped.push(e),
        }
    }
    Ok((values, skipped))
}

/// The entries of `dir`; a missing directory is empty.
pub(crate) fn read_dir_or_empty(dir: &Path) -> Result<Vec<DirEntry>, StoreError> {
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| entry.map_err(|e| io_err(dir, e)))
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(io_err(dir, e)),
    }
}

/// A missing file is `Ok(None)`.
pub(crate) fn open_or_none(path: &Path) -> Result<Option<File>, StoreError> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, e)),
    }
}
