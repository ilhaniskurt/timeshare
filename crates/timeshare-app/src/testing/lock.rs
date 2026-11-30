use super::lock_of;
use crate::ports::lock::{Lock, LockError, LockGuard};
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};
use timeshare_domain::ids::ProjectId;

const WAIT_LIMIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct LockState {
    project_counts: BTreeMap<ProjectId, usize>,
    ports_count: usize,
    projects: BTreeMap<ProjectId, ThreadId>,
    project_waiters: BTreeMap<ProjectId, usize>,
    hand_off: bool,
    ports: Option<ThreadId>,
    sessions: Option<ThreadId>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<LockState>,
    released: Condvar,
}

/// In-process locks that block other threads like `flock`, count acquisitions and track
/// the holder thread.
///
/// Panics on same-thread re-entry, on the wrong order (project, then sessions, then ports:
/// a project lock taken while the ports or sessions lock is held, a sessions lock taken
/// while the ports lock is held, or a ports lock taken while the sessions lock is held),
/// and when a wait lasts longer than 10 s.
#[derive(Clone, Default)]
pub struct FakeLock(Arc<Shared>);

enum Held {
    Project(ProjectId),
    Ports,
    Sessions,
}

struct Release {
    shared: Arc<Shared>,
    held: Held,
}

impl Drop for Release {
    fn drop(&mut self) {
        {
            let mut st = lock_of(&self.shared.state);
            match &self.held {
                Held::Project(p) => {
                    st.projects.remove(p);
                }
                Held::Ports => st.ports = None,
                Held::Sessions => st.sessions = None,
            }
        }
        self.shared.released.notify_all();
        if let Held::Project(p) = &self.held {
            self.hand_off(p);
        }
    }
}

impl Release {
    /// With `hand_off_to_waiters`: returns only when a waiting thread has taken the
    /// project lock, so that this thread cannot take it again first.
    fn hand_off(&self, p: &ProjectId) {
        let deadline = Instant::now() + WAIT_LIMIT;
        let mut st = lock_of(&self.shared.state);
        while st.hand_off
            && st.project_waiters.get(p).copied().unwrap_or(0) > 0
            && !st.projects.contains_key(p)
        {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            st = self
                .shared
                .released
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl FakeLock {
    /// Makes releasing a project lock wait until a thread that waits for it has taken it,
    /// as if the lock were handed over. A test uses this to make a release followed by a
    /// retake in the same thread lose to a waiting thread.
    pub fn hand_off_to_waiters(&self) {
        self.state().hand_off = true;
    }
    /// How often the project lock for `p` was taken.
    pub fn project_count(&self, p: &ProjectId) -> usize {
        self.state().project_counts.get(p).copied().unwrap_or(0)
    }
    /// How often the ports lock was taken.
    pub fn ports_count(&self) -> usize {
        self.state().ports_count
    }
    /// Whether any thread holds the project lock for `p`.
    pub fn project_held(&self, p: &ProjectId) -> bool {
        self.state().projects.contains_key(p)
    }
    /// How many threads wait for the project lock for `p`, which another thread held when
    /// they asked.
    pub fn project_waiters(&self, p: &ProjectId) -> usize {
        self.state().project_waiters.get(p).copied().unwrap_or(0)
    }
    /// Whether the current thread holds the project lock for `p`.
    pub fn project_held_by_me(&self, p: &ProjectId) -> bool {
        self.state().projects.get(p) == Some(&thread::current().id())
    }
    /// Whether any thread holds the ports lock.
    pub fn ports_held(&self) -> bool {
        self.state().ports.is_some()
    }
    /// Whether any thread holds the sessions lock.
    pub fn sessions_held(&self) -> bool {
        self.state().sessions.is_some()
    }
    /// Whether the current thread holds the sessions lock.
    pub(super) fn sessions_held_by_me(&self) -> bool {
        self.state().sessions == Some(thread::current().id())
    }
    /// Whether the current thread holds the ports lock.
    pub(super) fn ports_held_by_me(&self) -> bool {
        self.state().ports == Some(thread::current().id())
    }
    /// Whether the current thread holds a project lock.
    pub(super) fn any_project_held(&self) -> bool {
        let me = thread::current().id();
        self.state().projects.values().any(|t| *t == me)
    }

    fn state(&self) -> MutexGuard<'_, LockState> {
        lock_of(&self.0.state)
    }

    /// Waits until `busy` is false, then returns the state guard.
    fn wait_until_free(
        &self,
        what: &str,
        busy: impl Fn(&LockState) -> bool,
    ) -> MutexGuard<'_, LockState> {
        let deadline = Instant::now() + WAIT_LIMIT;
        let mut st = self.state();
        while busy(&st) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "FakeLock: {what} not released within 10 s");
            st = self
                .0
                .released
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        st
    }

    fn guard(&self, held: Held) -> LockGuard {
        LockGuard(Box::new(Release {
            shared: Arc::clone(&self.0),
            held,
        }))
    }
}

impl Lock for FakeLock {
    fn project(&self, p: &ProjectId) -> Result<LockGuard, LockError> {
        let me = thread::current().id();
        {
            let st = self.state();
            assert!(
                st.ports != Some(me),
                "FakeLock: project lock {} taken while the ports lock is held (take the project lock first)",
                p.0
            );
            assert!(
                st.sessions != Some(me),
                "FakeLock: project lock {} taken while the sessions lock is held",
                p.0
            );
            assert!(
                st.projects.get(p) != Some(&me),
                "FakeLock: project lock {} taken again while held",
                p.0
            );
        }
        let what = format!("project lock {}", p.0);
        {
            let mut st = self.state();
            if st.projects.contains_key(p) {
                *st.project_waiters.entry(p.clone()).or_default() += 1;
            }
        }
        let mut st = self.wait_until_free(&what, |st| st.projects.contains_key(p));
        if let Some(n) = st.project_waiters.get_mut(p) {
            *n = n.saturating_sub(1);
        }
        st.projects.insert(p.clone(), me);
        *st.project_counts.entry(p.clone()).or_default() += 1;
        drop(st);
        self.0.released.notify_all();
        Ok(self.guard(Held::Project(p.clone())))
    }
    fn sessions(&self) -> Result<LockGuard, LockError> {
        let me = thread::current().id();
        {
            let st = self.state();
            assert!(
                st.sessions != Some(me),
                "FakeLock: sessions lock taken again while held"
            );
            assert!(
                st.ports != Some(me),
                "FakeLock: sessions lock taken while the ports lock is held"
            );
        }
        let mut st = self.wait_until_free("sessions lock", |st| st.sessions.is_some());
        st.sessions = Some(me);
        drop(st);
        Ok(self.guard(Held::Sessions))
    }
    fn ports(&self) -> Result<LockGuard, LockError> {
        let me = thread::current().id();
        {
            let st = self.state();
            assert!(
                st.ports != Some(me),
                "FakeLock: ports lock taken again while held"
            );
            assert!(
                st.sessions != Some(me),
                "FakeLock: ports lock taken while the sessions lock is held"
            );
        }
        let mut st = self.wait_until_free("ports lock", |st| st.ports.is_some());
        st.ports = Some(me);
        st.ports_count += 1;
        drop(st);
        Ok(self.guard(Held::Ports))
    }
}
