use std::fmt;
use timeshare_domain::ids::ProjectId;

/// Holds a lock until dropped.
pub struct LockGuard(pub Box<dyn Send>);

/// Cross-process locks. The order is project, then sessions, then ports. Never take the
/// project or ports lock while holding the sessions lock.
pub trait Lock: Send + Sync {
    fn project(&self, p: &ProjectId) -> Result<LockGuard, LockError>;
    /// Covers the read-modify-write of one session file. Hold it only for that sequence.
    fn sessions(&self) -> Result<LockGuard, LockError>;
    fn ports(&self) -> Result<LockGuard, LockError>;
}

/// A lock could not be taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockError {
    Io(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for LockError {}
