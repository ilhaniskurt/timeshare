use crate::ids::{CapabilityName, InstanceId, ProjectId, ServiceName};
use crate::instance::{ReadinessOutcome, StopReason};
use crate::session::SessionKey;
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};

/// What happened to an instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    Started,
    Ready { outcome: ReadinessOutcome },
    Restarted { note: Option<String> },
    Crashed { code: Option<i32> },
    Stopped { reason: StopReason },
    CapabilityGranted { cap: CapabilityName },
    CapabilityTaken { cap: CapabilityName, to: InstanceId },
    CapabilitySlotFreed { cap: CapabilityName },
    HolderJoined,
    HolderLeft,
    NoteChanged { note: Option<String> },
    Lingering { until: Timestamp },
}

/// A logged event with the sequence number the event log gave it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub at: Timestamp,
    pub project: ProjectId,
    pub instance: InstanceId,
    pub service: ServiceName,
    pub actor: Option<(SessionKey, String)>,
    pub kind: EventKind,
}

/// An event before the log assigns its `seq`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewEvent {
    pub at: Timestamp,
    pub project: ProjectId,
    pub instance: InstanceId,
    pub service: ServiceName,
    pub actor: Option<(SessionKey, String)>,
    pub kind: EventKind,
}

impl NewEvent {
    /// The logged event with the sequence number `seq`.
    pub fn with_seq(self, seq: u64) -> Event {
        Event {
            seq,
            at: self.at,
            project: self.project,
            instance: self.instance,
            service: self.service,
            actor: self.actor,
            kind: self.kind,
        }
    }
}
