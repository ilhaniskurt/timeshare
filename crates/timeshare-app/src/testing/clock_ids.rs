use super::lock_of;
use crate::ports::clock::Clock;
use crate::ports::ids::IdSource;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::Generation;
use timeshare_domain::time::Timestamp;

const HOLD_LIMIT: Duration = Duration::from_secs(10);

/// A settable clock. `sleep` advances it instead of blocking, unless sleeps are held.
///
/// Clones share the same time.
#[derive(Clone)]
pub struct FakeClock(Arc<ClockShared>);

struct ClockShared {
    state: Mutex<ClockState>,
    released: Condvar,
}

struct ClockState {
    now: Timestamp,
    holds: usize,
}

impl FakeClock {
    /// Starts at a fixed, non-zero time.
    pub fn new() -> Self {
        Self(Arc::new(ClockShared {
            state: Mutex::new(ClockState {
                now: Timestamp(1_700_000_000_000),
                holds: 0,
            }),
            released: Condvar::new(),
        }))
    }
    pub fn set(&self, ts: Timestamp) {
        lock_of(&self.0.state).now = ts;
    }
    pub fn advance(&self, d: Duration) {
        let mut st = lock_of(&self.0.state);
        st.now = st.now.plus(d);
    }
    /// Makes every `sleep` block until a matching [`FakeClock::release_sleeps`].
    /// A test thread holds sleeps while it plays a supervisor, so a polling loop
    /// cannot run past its deadline first.
    pub fn hold_sleeps(&self) {
        lock_of(&self.0.state).holds += 1;
    }
    pub fn release_sleeps(&self) {
        {
            let mut st = lock_of(&self.0.state);
            st.holds = st.holds.saturating_sub(1);
        }
        self.0.released.notify_all();
    }
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        lock_of(&self.0.state).now
    }
    /// Panics if sleeps stay held for 10 s.
    fn sleep(&self, d: Duration) {
        let deadline = Instant::now() + HOLD_LIMIT;
        let mut st = lock_of(&self.0.state);
        while st.holds > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "FakeClock: sleeps held for 10 s");
            st = self
                .0
                .released
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        st.now = st.now.plus(d);
    }
}

/// Generations `gen-1`, `gen-2`, ... and dev runs `run-1`, `run-2`, ...
#[derive(Default)]
pub struct FakeIds {
    generations: AtomicU64,
    dev_runs: AtomicU64,
}

impl IdSource for FakeIds {
    fn generation(&self) -> Generation {
        let n = self.generations.fetch_add(1, Ordering::SeqCst) + 1;
        Generation(format!("gen-{n}"))
    }

    fn dev_run(&self) -> DevRunId {
        let n = self.dev_runs.fetch_add(1, Ordering::SeqCst) + 1;
        DevRunId(format!("run-{n}"))
    }
}
