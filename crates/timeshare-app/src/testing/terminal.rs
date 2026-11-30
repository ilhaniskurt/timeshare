use super::lock_of;
use crate::ports::terminal::{Key, Terminal};
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long the fake pager stays open by default, so a concurrent key read would be seen.
const PAGER_OPEN: Duration = Duration::from_millis(150);

#[derive(Default)]
struct State {
    /// How long the pager stays open; `PAGER_OPEN` when unset.
    pager_time: Option<Duration>,
    /// `None` is the end of the input (`read_key` then fails with `UnexpectedEof`).
    keys: VecDeque<Option<Key>>,
    output: Vec<u8>,
    cbreak: bool,
    in_pager: bool,
    pager_paths: Vec<PathBuf>,
    pager_typeahead: Vec<Key>,
    reads_during_pager: usize,
    /// Reads with a timeout above zero after the last pager returned.
    reads_after_pager: usize,
    writes_during_pager: usize,
    /// The output length when the last pager closed.
    pager_closed_at: Option<usize>,
    panic_on_write: Option<String>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    changed: Condvar,
}

/// A scripted terminal: the test pushes keys and reads back everything written.
/// Clones share one terminal, so a test keeps a clone as its handle.
#[derive(Clone, Default)]
pub struct FakeTerminal {
    inner: Arc<Inner>,
}

impl FakeTerminal {
    pub fn new() -> Self {
        Self::default()
    }
    /// Queues a key press.
    pub fn push_key(&self, key: Key) {
        lock_of(&self.inner.state).keys.push_back(Some(key));
        self.inner.changed.notify_all();
    }
    /// Queues the end of the input.
    pub fn push_eof(&self) {
        lock_of(&self.inner.state).keys.push_back(None);
        self.inner.changed.notify_all();
    }
    /// Keys the pager queues as if they were typed while it ran.
    pub fn type_during_pager(&self, keys: &[Key]) {
        lock_of(&self.inner.state).pager_typeahead = keys.to_vec();
    }
    /// Keeps the pager open for `time`.
    pub fn set_pager_time(&self, time: Duration) {
        lock_of(&self.inner.state).pager_time = Some(time);
    }
    /// Makes the first write that contains `text` panic.
    pub fn panic_on_write(&self, text: &str) {
        lock_of(&self.inner.state).panic_on_write = Some(text.into());
    }
    /// Everything written so far, lossily decoded.
    pub fn output(&self) -> String {
        String::from_utf8_lossy(&lock_of(&self.inner.state).output).into_owned()
    }
    /// Waits up to `timeout` until the output contains `text`.
    pub fn wait_for(&self, text: &str, timeout: Duration) -> bool {
        self.wait_until(timeout, |s| {
            String::from_utf8_lossy(&s.output).contains(text)
        })
    }
    /// Waits up to `timeout` until a key read with a timeout runs after the last pager.
    pub fn wait_for_read_after_pager(&self, timeout: Duration) -> bool {
        self.wait_until(timeout, |s| {
            !s.pager_paths.is_empty() && !s.in_pager && s.reads_after_pager > 0
        })
    }
    /// Waits up to `timeout` until the pager runs.
    pub fn wait_for_pager_open(&self, timeout: Duration) -> bool {
        self.wait_until(timeout, |s| s.in_pager)
    }
    /// Writes that came while the pager ran.
    pub fn writes_during_pager(&self) -> usize {
        lock_of(&self.inner.state).writes_during_pager
    }
    /// The output length when the last pager closed: what was written before it.
    pub fn pager_closed_at(&self) -> Option<usize> {
        lock_of(&self.inner.state).pager_closed_at
    }
    pub fn in_cbreak(&self) -> bool {
        lock_of(&self.inner.state).cbreak
    }
    pub fn pager_paths(&self) -> Vec<PathBuf> {
        lock_of(&self.inner.state).pager_paths.clone()
    }
    /// Key reads that started while the pager ran.
    pub fn reads_during_pager(&self) -> usize {
        lock_of(&self.inner.state).reads_during_pager
    }

    fn wait_until(&self, timeout: Duration, done: impl Fn(&State) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = lock_of(&self.inner.state);
        loop {
            if done(&st) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            st = self
                .inner
                .changed
                .wait_timeout(st, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

impl Terminal for FakeTerminal {
    fn enter_cbreak(&self) -> io::Result<()> {
        lock_of(&self.inner.state).cbreak = true;
        self.inner.changed.notify_all();
        Ok(())
    }
    fn leave_cbreak(&self) -> io::Result<()> {
        lock_of(&self.inner.state).cbreak = false;
        self.inner.changed.notify_all();
        Ok(())
    }
    fn read_key(&self, timeout: Duration) -> io::Result<Option<Key>> {
        let deadline = Instant::now() + timeout;
        let mut st = lock_of(&self.inner.state);
        if st.in_pager {
            st.reads_during_pager += 1;
        }
        if !timeout.is_zero() && !st.pager_paths.is_empty() {
            st.reads_after_pager += 1;
            self.inner.changed.notify_all();
        }
        loop {
            if let Some(next) = st.keys.pop_front() {
                return next
                    .map(Some)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "end of input"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            st = self
                .inner
                .changed
                .wait_timeout(st, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut st = lock_of(&self.inner.state);
        #[expect(
            clippy::panic,
            reason = "a test scripts this panic to see that the caller restores the terminal"
        )]
        if let Some(text) = &st.panic_on_write
            && String::from_utf8_lossy(bytes).contains(text.as_str())
        {
            st.panic_on_write = None;
            drop(st);
            panic!("FakeTerminal: scripted panic on write");
        }
        if st.in_pager {
            st.writes_during_pager += 1;
        }
        st.output.extend_from_slice(bytes);
        self.inner.changed.notify_all();
        Ok(())
    }
    /// Like the Linux adapter: the terminal is cooked while the pager runs, and cbreak
    /// comes back afterwards when it was on before.
    fn run_pager(&self, path: &Path) -> io::Result<()> {
        let (was_cbreak, time) = {
            let mut st = lock_of(&self.inner.state);
            let was = st.cbreak;
            st.cbreak = false;
            st.in_pager = true;
            st.reads_after_pager = 0;
            st.pager_paths.push(path.to_path_buf());
            let typed: Vec<Option<Key>> = st.pager_typeahead.drain(..).map(Some).collect();
            st.keys.extend(typed);
            (was, st.pager_time.unwrap_or(PAGER_OPEN))
        };
        self.inner.changed.notify_all();
        std::thread::sleep(time);
        {
            let mut st = lock_of(&self.inner.state);
            st.in_pager = false;
            st.pager_closed_at = Some(st.output.len());
            if was_cbreak {
                st.cbreak = true;
            }
        }
        self.inner.changed.notify_all();
        Ok(())
    }
}
