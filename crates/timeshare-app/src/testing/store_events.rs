use super::{FakeLock, lock_of};
use crate::ports::events::EventLog;
use crate::ports::store::{StateStore, StoreError, SupervisorRequest};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use timeshare_domain::event::{Event, NewEvent};
use timeshare_domain::ids::{InstanceId, ProjectId, is_file_name};
use timeshare_domain::instance::Instance;
use timeshare_domain::session::{Session, SessionKey};
use timeshare_domain::time::Timestamp;

#[derive(Default)]
struct StoreState {
    instances: BTreeMap<InstanceId, Instance>,
    sessions: BTreeMap<SessionKey, Session>,
    requests: BTreeMap<InstanceId, SupervisorRequest>,
    bad_ports: BTreeMap<u16, Timestamp>,
    session_puts: usize,
}

/// An in-memory state store rooted at `/fake-state`.
pub struct MemStore {
    root: PathBuf,
    state: Mutex<StoreState>,
    fail_next: Mutex<Option<StoreError>>,
    fail_put: Mutex<Option<StoreError>>,
    unreadable_sessions: Mutex<BTreeSet<SessionKey>>,
    unreadable_files: Mutex<Vec<(PathBuf, String)>>,
    other_schema: Mutex<Vec<(PathBuf, u32)>>,
    older_records: Mutex<BTreeSet<InstanceId>>,
    required_lock: Mutex<Option<FakeLock>>,
    on_put: Mutex<Option<PutHook>>,
    on_session_read: Mutex<Option<(SessionKey, SessionHook)>>,
}

type PutHook = Arc<dyn Fn(&Instance) + Send + Sync>;
type SessionHook = Box<dyn FnOnce() + Send>;

impl Default for MemStore {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/fake-state"),
            state: Mutex::default(),
            fail_next: Mutex::default(),
            fail_put: Mutex::default(),
            unreadable_sessions: Mutex::default(),
            unreadable_files: Mutex::default(),
            other_schema: Mutex::default(),
            older_records: Mutex::default(),
            required_lock: Mutex::default(),
            on_put: Mutex::default(),
            on_session_read: Mutex::default(),
        }
    }
}

impl MemStore {
    /// Runs `f` after each `put_instance`, on the writing thread.
    pub fn on_put_instance(&self, f: Box<dyn Fn(&Instance) + Send + Sync>) {
        *lock_of(&self.on_put) = Some(Arc::from(f));
    }

    /// Runs `f` once, right after the next read of the session `k`, on the reading thread.
    pub fn on_next_session_read(&self, k: SessionKey, f: Box<dyn FnOnce() + Send>) {
        *lock_of(&self.on_session_read) = Some((k, f));
    }

    /// The pending request of `id`, left in place. Unlike `take_request`, it needs no lock.
    pub fn pending_request(&self, id: &InstanceId) -> Option<SupervisorRequest> {
        lock_of(&self.state).requests.get(id).cloned()
    }

    /// How many times `put_session` succeeded.
    pub fn session_puts(&self) -> usize {
        lock_of(&self.state).session_puts
    }

    /// How many bad-port marks are stored, expired ones included.
    pub fn bad_port_marks(&self) -> usize {
        lock_of(&self.state).bad_ports.len()
    }

    /// The next store call returns `e`.
    pub fn fail_next(&self, e: StoreError) {
        *lock_of(&self.fail_next) = Some(e);
    }

    /// The next `put_instance` returns `e` and writes nothing.
    pub fn fail_next_put_instance(&self, e: StoreError) {
        *lock_of(&self.fail_put) = Some(e);
    }

    /// From now on, reading the session `k` fails with `StoreError::Io`.
    pub fn make_session_unreadable(&self, k: SessionKey) {
        lock_of(&self.unreadable_sessions).insert(k);
    }

    /// From now on, `unreadable` lists `path` with `reason`.
    pub fn mark_unreadable(&self, path: impl Into<PathBuf>, reason: &str) {
        lock_of(&self.unreadable_files).push((path.into(), reason.to_owned()));
    }

    /// From now on, `other_schema_instances` lists `path` with `schema`.
    pub fn mark_other_schema_instance(&self, path: impl Into<PathBuf>, schema: u32) {
        lock_of(&self.other_schema).push((path.into(), schema));
    }

    /// From now on the record of `id` is of an older schema, as the real store sees one: a
    /// `put_instance` or a `put_request` for it writes nothing and returns `Schema`. A delete
    /// still works.
    pub fn mark_older_schema_record(&self, id: &InstanceId) {
        lock_of(&self.older_records).insert(id.clone());
    }

    fn refuse_older(&self, id: &InstanceId) -> Result<(), StoreError> {
        if lock_of(&self.older_records).contains(id) {
            return Err(StoreError::Schema { found: 1, ours: 2 });
        }
        Ok(())
    }

    /// From now on, instance and request writes panic unless the thread holds a project lock
    /// in `lock`, session writes panic unless it holds the sessions lock, and bad-port
    /// writes panic unless it holds the ports lock.
    pub fn require_project_lock(&self, lock: &FakeLock) {
        *lock_of(&self.required_lock) = Some(lock.clone());
    }

    fn check(&self) -> Result<(), StoreError> {
        lock_of(&self.fail_next).take().map_or(Ok(()), Err)
    }

    fn check_session_write(&self, what: &str) -> Result<(), StoreError> {
        if let Some(lock) = lock_of(&self.required_lock).as_ref() {
            assert!(
                lock.sessions_held_by_me(),
                "MemStore: {what} without the sessions lock"
            );
        }
        self.check()
    }

    fn check_ports_write(&self, what: &str) -> Result<(), StoreError> {
        if let Some(lock) = lock_of(&self.required_lock).as_ref() {
            assert!(
                lock.ports_held_by_me(),
                "MemStore: {what} without the ports lock"
            );
        }
        self.check()
    }

    fn check_write(&self, what: &str) -> Result<(), StoreError> {
        if let Some(lock) = lock_of(&self.required_lock).as_ref() {
            assert!(
                lock.any_project_held(),
                "MemStore: {what} without a project lock"
            );
        }
        self.check()
    }
}

impl StateStore for MemStore {
    fn root(&self) -> &Path {
        &self.root
    }
    fn ensure_project_dir(&self, p: &ProjectId) -> Result<PathBuf, StoreError> {
        if !is_file_name(&p.0) {
            return Err(StoreError::Io(format!("unsafe id '{}'", p.0)));
        }
        Ok(self.root.join("projects").join(&p.0))
    }
    fn instances(&self) -> Result<Vec<Instance>, StoreError> {
        self.check()?;
        Ok(lock_of(&self.state).instances.values().cloned().collect())
    }
    fn instance(&self, id: &InstanceId) -> Result<Option<Instance>, StoreError> {
        self.check()?;
        Ok(lock_of(&self.state).instances.get(id).cloned())
    }
    fn put_instance(&self, i: &Instance) -> Result<(), StoreError> {
        self.check_write("put_instance")?;
        self.refuse_older(&i.id)?;
        let failure = lock_of(&self.fail_put).take();
        if let Some(e) = failure {
            return Err(e);
        }
        lock_of(&self.state)
            .instances
            .insert(i.id.clone(), i.clone());
        let hook = lock_of(&self.on_put).clone();
        if let Some(hook) = hook {
            hook(i);
        }
        Ok(())
    }
    fn delete_instance(&self, id: &InstanceId) -> Result<(), StoreError> {
        self.check_write("delete_instance")?;
        lock_of(&self.older_records).remove(id);
        lock_of(&self.state).instances.remove(id);
        Ok(())
    }
    fn sessions(&self) -> Result<Vec<Session>, StoreError> {
        self.check()?;
        Ok(lock_of(&self.state).sessions.values().cloned().collect())
    }
    fn unreadable(&self) -> Result<Vec<(PathBuf, String)>, StoreError> {
        Ok(lock_of(&self.unreadable_files).clone())
    }
    fn other_schema_instances(&self) -> Result<Vec<(PathBuf, u32)>, StoreError> {
        Ok(lock_of(&self.other_schema).clone())
    }
    fn session(&self, k: &SessionKey) -> Result<Option<Session>, StoreError> {
        self.check()?;
        if lock_of(&self.unreadable_sessions).contains(k) {
            return Err(StoreError::Io("session file unreadable".into()));
        }
        let session = lock_of(&self.state).sessions.get(k).cloned();
        let hook = {
            let mut slot = lock_of(&self.on_session_read);
            match slot.take() {
                Some((key, f)) if key == *k => Some(f),
                other => {
                    *slot = other;
                    None
                }
            }
        };
        if let Some(f) = hook {
            f();
        }
        Ok(session)
    }
    fn put_session(&self, s: &Session) -> Result<(), StoreError> {
        self.check_session_write("put_session")?;
        let mut st = lock_of(&self.state);
        st.session_puts += 1;
        st.sessions.insert(s.key.clone(), s.clone());
        Ok(())
    }
    fn delete_session(&self, k: &SessionKey) -> Result<(), StoreError> {
        self.check_session_write("delete_session")?;
        lock_of(&self.state).sessions.remove(k);
        Ok(())
    }
    fn put_request(&self, id: &InstanceId, r: &SupervisorRequest) -> Result<(), StoreError> {
        self.check_write("put_request")?;
        self.refuse_older(id)?;
        let mut st = lock_of(&self.state);
        let stop_pending = matches!(st.requests.get(id), Some(SupervisorRequest::Stop { .. }));
        if !stop_pending || matches!(r, SupervisorRequest::Stop { .. }) {
            st.requests.insert(id.clone(), r.clone());
        }
        Ok(())
    }
    fn take_request(&self, id: &InstanceId) -> Result<Option<SupervisorRequest>, StoreError> {
        self.check_write("take_request")?;
        Ok(lock_of(&self.state).requests.remove(id))
    }
    fn bad_ports(&self, now: Timestamp) -> Result<BTreeSet<u16>, StoreError> {
        self.check()?;
        Ok(lock_of(&self.state)
            .bad_ports
            .iter()
            .filter(|(_, until)| **until > now)
            .map(|(port, _)| *port)
            .collect())
    }
    fn purge_bad_ports(&self, now: Timestamp) -> Result<(), StoreError> {
        self.check_ports_write("purge_bad_ports")?;
        lock_of(&self.state)
            .bad_ports
            .retain(|_, until| *until > now);
        Ok(())
    }
    fn add_bad_port(&self, port: u16, until: Timestamp) -> Result<(), StoreError> {
        self.check_ports_write("add_bad_port")?;
        lock_of(&self.state).bad_ports.insert(port, until);
        Ok(())
    }
}

/// An in-memory event log. Seqs start at 1.
#[derive(Default)]
pub struct MemEvents {
    events: Mutex<Vec<Event>>,
    fail_next: Mutex<Option<StoreError>>,
}

impl MemEvents {
    /// Every event so far.
    pub fn all(&self) -> Vec<Event> {
        lock_of(&self.events).clone()
    }

    /// The next event-log call returns `e`.
    pub fn fail_next(&self, e: StoreError) {
        *lock_of(&self.fail_next) = Some(e);
    }

    fn check(&self) -> Result<(), StoreError> {
        lock_of(&self.fail_next).take().map_or(Ok(()), Err)
    }
}

impl EventLog for MemEvents {
    fn append(&self, e: NewEvent) -> Result<u64, StoreError> {
        self.check()?;
        let mut events = lock_of(&self.events);
        let seq = events.len() as u64 + 1;
        events.push(e.with_seq(seq));
        Ok(seq)
    }
    fn visit_after(&self, seq: u64, visit: &mut dyn FnMut(&Event)) -> Result<(), StoreError> {
        self.check()?;
        lock_of(&self.events)
            .iter()
            .filter(|e| e.seq > seq)
            .for_each(visit);
        Ok(())
    }
    fn last_seq(&self) -> Result<u64, StoreError> {
        self.check()?;
        Ok(lock_of(&self.events).len() as u64)
    }
}
