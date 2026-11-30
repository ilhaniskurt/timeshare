use super::lock_of;
use crate::ports::dev_runs::DevRunStore;
use crate::ports::store::StoreError;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord, oldest_first};
use timeshare_domain::ids::{ProjectId, is_file_name};

type Key = (ProjectId, DevRunId);
type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct RunState {
    records: BTreeMap<Key, DevRunRecord>,
    cancels: BTreeSet<Key>,
}

/// An in-memory dev run store. Like the real one, it takes no locks and refuses the same
/// ids.
#[derive(Default)]
pub struct MemDevRuns {
    state: Mutex<RunState>,
    fail_next: Mutex<Option<StoreError>>,
    fail_get: Mutex<BTreeMap<DevRunId, StoreError>>,
    fail_delete: Mutex<BTreeMap<DevRunId, StoreError>>,
    after_list_all: Mutex<Option<Hook>>,
    after_get: Mutex<Option<Hook>>,
}

impl MemDevRuns {
    /// The next call of any method returns `e`.
    pub fn fail_next(&self, e: StoreError) {
        *lock_of(&self.fail_next) = Some(e);
    }

    /// From now on, `get` of the run `id` returns `e`.
    pub fn fail_get_of(&self, id: &DevRunId, e: StoreError) {
        lock_of(&self.fail_get).insert(id.clone(), e);
    }

    /// From now on, `delete` of the run `id` returns `e` and deletes nothing.
    pub fn fail_delete_of(&self, id: &DevRunId, e: StoreError) {
        lock_of(&self.fail_delete).insert(id.clone(), e);
    }

    /// Runs `f` once, right after the next `list_all` has read its records, on the reading
    /// thread.
    pub fn on_next_list_all(&self, f: Box<dyn FnOnce() + Send>) {
        *lock_of(&self.after_list_all) = Some(f);
    }

    /// Runs `f` once, right after the next `get` has read its record, on the reading thread.
    /// That `get` still returns what it read.
    pub fn on_next_get(&self, f: Box<dyn FnOnce() + Send>) {
        *lock_of(&self.after_get) = Some(f);
    }

    fn check(&self) -> Result<(), StoreError> {
        lock_of(&self.fail_next).take().map_or(Ok(()), Err)
    }
}

fn key(p: &ProjectId, id: &DevRunId) -> Result<Key, StoreError> {
    if is_file_name(&p.0) && is_file_name(&id.0) && !id.0.starts_with('.') {
        Ok((p.clone(), id.clone()))
    } else {
        Err(StoreError::Io(format!("unsafe id '{}/{}'", p.0, id.0)))
    }
}

impl DevRunStore for MemDevRuns {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        self.check()?;
        let key = key(&r.project, &r.id)?;
        lock_of(&self.state).records.insert(key, r.clone());
        Ok(())
    }

    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        self.check()?;
        let key = key(p, id)?;
        if let Some(e) = lock_of(&self.fail_get).get(id) {
            return Err(e.clone());
        }
        let found = lock_of(&self.state).records.get(&key).cloned();
        let hook = lock_of(&self.after_get).take();
        if let Some(hook) = hook {
            hook();
        }
        Ok(found)
    }

    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        self.check()?;
        key(p, &DevRunId("x".into()))?;
        let runs = lock_of(&self.state)
            .records
            .values()
            .filter(|r| r.project == *p)
            .cloned()
            .collect();
        Ok(oldest_first(runs))
    }

    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        self.check()?;
        let runs = lock_of(&self.state).records.values().cloned().collect();
        let hook = lock_of(&self.after_list_all).take();
        if let Some(hook) = hook {
            hook();
        }
        Ok(oldest_first(runs))
    }

    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.check()?;
        let key = key(p, id)?;
        let mut state = lock_of(&self.state);
        if state.records.contains_key(&key) {
            state.cancels.insert(key);
        }
        Ok(())
    }

    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        self.check()?;
        let key = key(p, id)?;
        Ok(lock_of(&self.state).cancels.contains(&key))
    }

    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.check()?;
        let key = key(p, id)?;
        if let Some(e) = lock_of(&self.fail_delete).get(id) {
            return Err(e.clone());
        }
        let mut state = lock_of(&self.state);
        state.records.remove(&key);
        state.cancels.remove(&key);
        Ok(())
    }
}
