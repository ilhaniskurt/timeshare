//! The state store as JSON files under one root directory.
//!
//! Every file is the envelope `{"schema": 1, "value": <domain value>}`. The store takes no
//! locks: callers hold the project or sessions lock. A write goes to a temp file in the same
//! directory, is synced, and is renamed over the target, so a crash leaves no partial file.

use crate::fsx::{
    ReadError, ReadFailure, io_err, read_dir_or_empty, read_file, remove_file, safe_id, write_file,
    write_guarded,
};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use timeshare_app::ports::store::{StateStore, StoreError, SupervisorRequest};
use timeshare_domain::ids::{InstanceId, ProjectId, hex};
use timeshare_domain::instance::Instance;
use timeshare_domain::session::{Session, SessionKey};
use timeshare_domain::time::Timestamp;

pub(crate) const SEQ_FILE: &str = "seq";

const INSTANCES_DIR: &str = "instances";
const SESSIONS_DIR: &str = "sessions";
const REQUESTS_DIR: &str = "requests";
const PROJECTS_DIR: &str = "projects";

type Scan<T> = (Vec<T>, Vec<ReadError>);

/// What `instances` and `sessions` do with a file that has another schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaPolicy {
    /// Fail with `StoreError::Schema`: a user command must not act on state it reads in part.
    Refuse,
    /// Skip the file, as for a corrupt one (`unreadable` reports it). For the hook, the
    /// supervisor, `doctor` and `update`.
    Skip,
}

/// The state store of one root directory.
pub struct JsonStateStore {
    root: PathBuf,
    policy: SchemaPolicy,
}

impl JsonStateStore {
    /// A store that refuses another schema. Directories are created when first written.
    pub fn new(root: PathBuf) -> Self {
        Self::with_policy(root, SchemaPolicy::Refuse)
    }

    /// A store with the given schema policy.
    pub fn with_policy(root: PathBuf, policy: SchemaPolicy) -> Self {
        Self { root, policy }
    }

    fn id_path(&self, dir: &str, id: &InstanceId) -> Result<PathBuf, StoreError> {
        Ok(self
            .root
            .join(dir)
            .join(format!("{}.json", safe_id(&id.0)?)))
    }

    fn session_path(&self, k: &SessionKey) -> Result<PathBuf, StoreError> {
        let json = serde_json::to_vec(k)
            .map_err(|e| StoreError::Io(format!("cannot serialize the session key: {e}")))?;
        let name = hex(&Sha256::digest(json));
        Ok(self.root.join(SESSIONS_DIR).join(format!("{name}.json")))
    }

    fn bad_ports_path(&self) -> PathBuf {
        self.root.join("ports.bad.json")
    }

    /// The readable files of `dir`, and the files that were skipped with their errors.
    /// Only a failure to list the directory is an error.
    fn scan<T: DeserializeOwned>(&self, dir: &str) -> Result<Scan<T>, StoreError> {
        let dir = self.root.join(dir);
        let mut paths = Vec::new();
        for entry in read_dir_or_empty(&dir)? {
            let path = entry.path();
            let hidden = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_none_or(|n| n.starts_with('.'));
            if path.extension() == Some(OsStr::new("json")) && !hidden {
                paths.push(path);
            }
        }
        paths.sort();
        let (mut values, mut skipped) = (Vec::new(), Vec::new());
        for path in paths {
            match read_file(&path) {
                Ok(value) => values.extend(value),
                Err(e) => skipped.push(e),
            }
        }
        Ok((values, skipped))
    }

    /// The readable values of `dir`. Under `SchemaPolicy::Refuse`, a file with another
    /// schema is the error.
    fn values<T: DeserializeOwned>(&self, dir: &str) -> Result<Vec<T>, StoreError> {
        let (values, skipped) = self.scan(dir)?;
        if self.policy == SchemaPolicy::Refuse
            && let Some(e) = skipped
                .into_iter()
                .find(|e| matches!(e.cause, ReadFailure::Schema { .. }))
        {
            return Err(e.into());
        }
        Ok(values)
    }

    /// The skipped files of `dir` with their reasons; never fails on a schema.
    fn reasons<T: DeserializeOwned>(
        &self,
        dir: &str,
    ) -> Result<Vec<(PathBuf, String)>, StoreError> {
        Ok(self
            .scan::<T>(dir)?
            .1
            .into_iter()
            .map(|e| {
                let why = e.reason();
                (e.path, why)
            })
            .collect())
    }

    /// An unreadable file reads as no marks; `unreadable` reports it.
    fn read_bad_ports(&self) -> BTreeMap<u16, Timestamp> {
        read_file(&self.bad_ports_path())
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// The failure of one file that `unreadable` reports, if any.
    fn file_problem<T: DeserializeOwned>(path: PathBuf) -> Option<(PathBuf, String)> {
        let e = read_file::<T>(&path).err()?;
        Some((path, e.reason()))
    }
}

impl StateStore for JsonStateStore {
    fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_project_dir(&self, p: &ProjectId) -> Result<PathBuf, StoreError> {
        let dir = self.root.join(PROJECTS_DIR).join(safe_id(&p.0)?);
        fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
        Ok(dir)
    }

    fn instances(&self) -> Result<Vec<Instance>, StoreError> {
        self.values(INSTANCES_DIR)
    }

    fn instance(&self, id: &InstanceId) -> Result<Option<Instance>, StoreError> {
        Ok(read_file(&self.id_path(INSTANCES_DIR, id)?)?)
    }

    fn put_instance(&self, i: &Instance) -> Result<(), StoreError> {
        write_guarded(&self.id_path(INSTANCES_DIR, &i.id)?, i)
    }

    fn delete_instance(&self, id: &InstanceId) -> Result<(), StoreError> {
        remove_file(&self.id_path(INSTANCES_DIR, id)?)
    }

    fn sessions(&self) -> Result<Vec<Session>, StoreError> {
        self.values(SESSIONS_DIR)
    }

    fn unreadable(&self) -> Result<Vec<(PathBuf, String)>, StoreError> {
        let mut skipped = self.reasons::<Instance>(INSTANCES_DIR)?;
        skipped.extend(self.reasons::<Session>(SESSIONS_DIR)?);
        skipped.extend(self.reasons::<SupervisorRequest>(REQUESTS_DIR)?);
        skipped.extend(Self::file_problem::<BTreeMap<u16, Timestamp>>(
            self.bad_ports_path(),
        ));
        skipped.extend(Self::file_problem::<u64>(self.root.join(SEQ_FILE)));
        Ok(skipped)
    }

    fn other_schema_instances(&self) -> Result<Vec<(PathBuf, u32)>, StoreError> {
        Ok(self
            .scan::<Instance>(INSTANCES_DIR)?
            .1
            .into_iter()
            .filter_map(|e| match e.cause {
                ReadFailure::Schema { found } => Some((e.path, found)),
                ReadFailure::Io(_) => None,
            })
            .collect())
    }

    fn session(&self, k: &SessionKey) -> Result<Option<Session>, StoreError> {
        Ok(read_file(&self.session_path(k)?)?)
    }

    fn put_session(&self, s: &Session) -> Result<(), StoreError> {
        write_guarded(&self.session_path(&s.key)?, s)
    }

    fn delete_session(&self, k: &SessionKey) -> Result<(), StoreError> {
        remove_file(&self.session_path(k)?)
    }

    fn put_request(&self, id: &InstanceId, r: &SupervisorRequest) -> Result<(), StoreError> {
        let path = self.id_path(REQUESTS_DIR, id)?;
        // A corrupt pending file holds no Stop that could be kept.
        if matches!(r, SupervisorRequest::Restart { .. })
            && matches!(read_file(&path), Ok(Some(SupervisorRequest::Stop { .. })))
        {
            return Ok(());
        }
        write_guarded(&path, r)
    }

    fn take_request(&self, id: &InstanceId) -> Result<Option<SupervisorRequest>, StoreError> {
        let path = self.id_path(REQUESTS_DIR, id)?;
        let request = read_file(&path)?;
        if request.is_some() {
            remove_file(&path)?;
        }
        Ok(request)
    }

    fn bad_ports(&self, now: Timestamp) -> Result<BTreeSet<u16>, StoreError> {
        Ok(self
            .read_bad_ports()
            .into_iter()
            .filter(|(_, until)| *until > now)
            .map(|(port, _)| port)
            .collect())
    }

    fn purge_bad_ports(&self, now: Timestamp) -> Result<(), StoreError> {
        let mut marks = self.read_bad_ports();
        let before = marks.len();
        marks.retain(|_, until| *until > now);
        if marks.len() == before {
            return Ok(());
        }
        write_file(&self.bad_ports_path(), &marks)
    }

    fn add_bad_port(&self, port: u16, until: Timestamp) -> Result<(), StoreError> {
        let mut marks = self.read_bad_ports();
        marks.insert(port, until);
        write_guarded(&self.bad_ports_path(), &marks)
    }
}
