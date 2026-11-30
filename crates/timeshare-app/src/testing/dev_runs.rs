use super::lock_of;
use crate::ports::dev_runs::DevRunStore;
use crate::ports::store::StoreError;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord};
use timeshare_domain::ids::{ProjectId, is_file_name};

type Key = (ProjectId, DevRunId);

#[derive(Default)]
struct RunState {
    records: BTreeMap<Key, DevRunRecord>,
    cancels: BTreeSet<Key>,
}

/// An in-memory dev run store. Like the real one, it takes no locks.
#[derive(Default)]
pub struct MemDevRuns {
    state: Mutex<RunState>,
}

fn key(p: &ProjectId, id: &DevRunId) -> Result<Key, StoreError> {
    if is_file_name(&p.0) && is_file_name(&id.0) {
        Ok((p.clone(), id.clone()))
    } else {
        Err(StoreError::Io(format!("unsafe id '{}'", id.0)))
    }
}

fn oldest_first(mut runs: Vec<DevRunRecord>) -> Vec<DevRunRecord> {
    runs.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    runs
}

impl DevRunStore for MemDevRuns {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        let key = key(&r.project, &r.id)?;
        lock_of(&self.state).records.insert(key, r.clone());
        Ok(())
    }

    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        let key = key(p, id)?;
        Ok(lock_of(&self.state).records.get(&key).cloned())
    }

    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        let all = self.list_all()?;
        Ok(all.into_iter().filter(|r| r.project == *p).collect())
    }

    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        let runs = lock_of(&self.state).records.values().cloned().collect();
        Ok(oldest_first(runs))
    }

    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        let key = key(p, id)?;
        lock_of(&self.state).cancels.insert(key);
        Ok(())
    }

    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        let key = key(p, id)?;
        Ok(lock_of(&self.state).cancels.contains(&key))
    }

    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        let key = key(p, id)?;
        let mut state = lock_of(&self.state);
        state.records.remove(&key);
        state.cancels.remove(&key);
        Ok(())
    }
}
