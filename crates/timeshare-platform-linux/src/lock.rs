use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use timeshare_app::ports::lock::{Lock, LockError, LockGuard};
use timeshare_domain::ids::{ProjectId, is_file_name};

/// Blocking exclusive `flock` locks on files under `root`: `projects/<id>.lock`,
/// `sessions.lock` and `ports.lock`.
///
/// Every call opens its own file, so two holders in one process exclude each other like
/// two processes. In debug builds, same-thread re-entry and a wrong order (project, then
/// sessions, then ports) panic instead of deadlocking.
#[derive(Clone, Debug)]
pub struct FlockLock {
    root: PathBuf,
}

impl FlockLock {
    /// Lock files go under `root` (the state dir); directories are created on first use.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn take(&self, kind: &Kind, path: &Path) -> Result<LockGuard, LockError> {
        let held = order::enter(&self.root, kind);
        let io = |e: std::io::Error| LockError::Io(format!("lock {}: {e}", path.display()));
        let flock = open(path).and_then(exclusive).map_err(io)?;
        Ok(LockGuard(Box::new(Held {
            _flock: flock,
            _order: held,
        })))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Project(String),
    Sessions,
    Ports,
}

/// Field order matters: the flock is released before the debug order entry.
struct Held {
    _flock: Flock<File>,
    _order: order::Entry,
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

fn exclusive(mut file: File) -> std::io::Result<Flock<File>> {
    loop {
        match Flock::lock(file, FlockArg::LockExclusive) {
            Ok(f) => return Ok(f),
            Err((f, Errno::EINTR)) => file = f,
            Err((_, e)) => return Err(e.into()),
        }
    }
}

impl Lock for FlockLock {
    /// Refuses an id that would leave `projects/` or is not a file name.
    fn project(&self, p: &ProjectId) -> Result<LockGuard, LockError> {
        if !is_file_name(&p.0) {
            return Err(LockError::Io(format!(
                "project id {:?} is not a valid lock file name",
                p.0
            )));
        }
        let path = self.root.join("projects").join(format!("{}.lock", p.0));
        self.take(&Kind::Project(p.0.clone()), &path)
    }

    fn sessions(&self) -> Result<LockGuard, LockError> {
        self.take(&Kind::Sessions, &self.root.join("sessions.lock"))
    }

    fn ports(&self) -> Result<LockGuard, LockError> {
        self.take(&Kind::Ports, &self.root.join("ports.lock"))
    }
}

/// Debug-only record of which thread holds which lock, keyed by thread so a guard
/// dropped on another thread still clears its entry. A guard moved to another thread
/// keeps the record of the thread that took it: the order check still applies to
/// that original thread, and the new thread is not checked for it.
#[cfg(debug_assertions)]
mod order {
    use super::Kind;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};
    use std::thread::{self, ThreadId};

    #[derive(Clone, PartialEq, Eq)]
    struct Record {
        thread: ThreadId,
        root: PathBuf,
        kind: Kind,
    }

    static HELD: Mutex<Vec<Record>> = Mutex::new(Vec::new());

    /// Removes its record when dropped.
    pub(super) struct Entry(Record);

    #[expect(
        clippy::panic,
        reason = "debug-only lock-order check; the alternative is a deadlock"
    )]
    pub(super) fn enter(root: &Path, kind: &Kind) -> Entry {
        let me = Record {
            thread: thread::current().id(),
            root: root.to_path_buf(),
            kind: kind.clone(),
        };
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        let holds = |kind: &Kind| {
            held.iter()
                .any(|r| r.thread == me.thread && r.root == me.root && r.kind == *kind)
        };
        let name = match &me.kind {
            Kind::Project(p) => format!("project lock {p}"),
            Kind::Sessions => "sessions lock".into(),
            Kind::Ports => "ports lock".into(),
        };
        let violation = if holds(&me.kind) {
            Some("taken again while held")
        } else if me.kind != Kind::Ports && holds(&Kind::Ports) {
            Some("taken while the ports lock is held")
        } else if me.kind != Kind::Sessions && holds(&Kind::Sessions) {
            Some("taken while the sessions lock is held")
        } else {
            None
        };
        if let Some(v) = violation {
            drop(held);
            panic!("FlockLock: {name} {v}");
        }
        held.push(me.clone());
        Entry(me)
    }

    impl Drop for Entry {
        fn drop(&mut self) {
            let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(i) = held.iter().position(|r| *r == self.0) {
                held.remove(i);
            }
        }
    }
}

/// Release builds keep no record and check nothing.
#[cfg(not(debug_assertions))]
mod order {
    use super::Kind;
    use std::path::Path;

    pub(super) struct Entry;

    pub(super) const fn enter(_root: &Path, _kind: &Kind) -> Entry {
        Entry
    }
}
