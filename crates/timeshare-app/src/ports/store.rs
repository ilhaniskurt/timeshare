use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use timeshare_domain::ids::{CapabilityName, Generation, InstanceId, ProjectId};
use timeshare_domain::instance::{Instance, StopReason};
use timeshare_domain::session::{Session, SessionKey};
use timeshare_domain::time::Timestamp;

/// A request left for an instance's supervisor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SupervisorRequest {
    Stop {
        generation: Generation,
        reason: StopReason,
    },
    Restart {
        generation: Generation,
        caps_off: BTreeSet<CapabilityName>,
        by: Option<SessionKey>,
        note: Option<String>,
    },
}

/// Durable state: instances, sessions, supervisor requests and bad ports.
pub trait StateStore: Send + Sync {
    fn root(&self) -> &Path;
    /// The state directory of project `p`, created when missing.
    fn ensure_project_dir(&self, p: &ProjectId) -> Result<PathBuf, StoreError>;
    /// Every readable instance. A file that cannot be read or parsed is skipped (see
    /// `unreadable`). A file with a schema above ours is `StoreError::Schema` in a refusing
    /// store, and skipped in a lenient one (the hook, the supervisor, `doctor`, `update`).
    /// A failure on the store itself is an error.
    fn instances(&self) -> Result<Vec<Instance>, StoreError>;
    fn instance(&self, id: &InstanceId) -> Result<Option<Instance>, StoreError>;
    /// Never replaces a record that a newer build wrote, and never one that an older build
    /// wrote (it may still run the instance and could not read ours): both are
    /// `StoreError::Schema`. `delete_instance` removes either.
    fn put_instance(&self, i: &Instance) -> Result<(), StoreError>;
    fn delete_instance(&self, id: &InstanceId) -> Result<(), StoreError>;
    /// Every readable session; skips unreadable files like `instances`.
    fn sessions(&self) -> Result<Vec<Session>, StoreError>;
    /// The instance, session and request files that cannot be read, including those with
    /// a schema above ours, each with the reason. It never fails on a schema, so `doctor` can
    /// report them.
    fn unreadable(&self) -> Result<Vec<(PathBuf, String)>, StoreError>;
    /// The instance files that have a schema above ours, each with the schema it has. Never
    /// fails on a schema.
    fn other_schema_instances(&self) -> Result<Vec<(PathBuf, u32)>, StoreError>;
    fn session(&self, k: &SessionKey) -> Result<Option<Session>, StoreError>;
    /// Like every write of the store, it never replaces a file that a newer build wrote:
    /// that is `StoreError::Schema`. A file of an older schema is replaced (upgraded).
    fn put_session(&self, s: &Session) -> Result<(), StoreError>;
    fn delete_session(&self, k: &SessionKey) -> Result<(), StoreError>;
    /// Leaves `r` as the one pending request for `id`. A Stop replaces any pending
    /// request. A Restart never replaces a pending Stop: it is dropped, and the Stop stays.
    /// A pending request that a newer build wrote is never replaced: `StoreError::Schema`.
    /// No request is written for an instance whose record is of an older schema: its
    /// supervisor could not read it (`StoreError::Schema`).
    fn put_request(&self, id: &InstanceId, r: &SupervisorRequest) -> Result<(), StoreError>;
    /// Returns and removes the pending request.
    fn take_request(&self, id: &InstanceId) -> Result<Option<SupervisorRequest>, StoreError>;
    /// Ports marked bad whose mark lasts past `now`.
    fn bad_ports(&self, now: Timestamp) -> Result<BTreeSet<u16>, StoreError>;
    /// Forgets the bad-port marks that have expired at `now`.
    /// Callers hold the ports lock (the list is machine-global).
    fn purge_bad_ports(&self, now: Timestamp) -> Result<(), StoreError>;
    /// Callers hold the ports lock (the list is machine-global).
    fn add_bad_port(&self, port: u16, until: Timestamp) -> Result<(), StoreError>;
}

/// The state store or log could not be read or written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    Io(String),
    /// A file has a schema above `ours` (written by a newer build), or an instance record of an
    /// older schema (`found` < `ours`) could not be replaced. `ours` is the one this build uses.
    Schema {
        found: u32,
        ours: u32,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => f.write_str(m),
            Self::Schema { found, ours } if found > ours => {
                write!(f, "state file has unknown schema version {found}")
            }
            Self::Schema { found, ours } => write!(
                f,
                "an instance record has schema version {found}, older than {ours}: an older timeshare started the instance and may still run it; end it with `timeshare stop <service>`, and `timeshare sweep` removes the record once the instance has ended"
            ),
        }
    }
}

impl std::error::Error for StoreError {}
