use crate::capability::Grant;
use crate::claim::Claim;
use crate::fingerprint::{Fingerprint, ReloadMode};
use crate::ids::{CapabilityName, Generation, InstanceId, InstanceKey, ServiceName};
use crate::process::ProcessIdentity;
use crate::session::SessionKey;
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// Why an instance is stopping or stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StopReason {
    LingerEnded,
    Requested,
    Evicted,
    CapabilityEvicted,
    Forced,
    Swept,
}

/// How a readiness probe ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadinessOutcome {
    Answered,
    Listening,
    TimedOut,
    Exited { code: Option<i32> },
}

impl ReadinessOutcome {
    /// The word shown to users for this outcome.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Answered => "ready",
            Self::Listening => "listening",
            Self::TimedOut => "timed out",
            Self::Exited { .. } => "exited",
        }
    }
}

/// Where an instance is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstanceState {
    Starting,
    Ready,
    Restarting,
    Stopping { reason: StopReason },
    Stopped { reason: StopReason },
    Crashed,
}

impl InstanceState {
    /// The lowercase name of the state, as shown to users and in JSON output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Restarting => "restarting",
            Self::Stopping { .. } => "stopping",
            Self::Stopped { .. } => "stopped",
            Self::Crashed => "crashed",
        }
    }

    /// True once the process group is gone after a stop.
    pub const fn is_stopped(self) -> bool {
        matches!(self, Self::Stopped { .. })
    }

    /// True while the instance stops and after it stopped.
    pub const fn is_leaving(self) -> bool {
        matches!(self, Self::Stopping { .. } | Self::Stopped { .. })
    }
}

/// The URL of a service that listens on `port` of this machine.
pub fn local_url(scheme: &str, port: u16) -> String {
    format!("{scheme}://localhost:{port}")
}

/// Something that happened to an instance's child process or a request made of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstanceEvent {
    ChildSpawned {
        child: ProcessIdentity,
        pgid: u32,
    },
    Readiness(ReadinessOutcome),
    ChildExited {
        code: Option<i32>,
    },
    /// The new child of a start or relaunch exited, or could not be launched.
    LaunchFailed {
        code: Option<i32>,
    },
    RestartRequested,
    StopRequested(StopReason),
    GroupEmpty,
}

/// An event that is not allowed in the instance's current state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionError {
    pub from: InstanceState,
    pub event: InstanceEvent,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "event {:?} is not allowed in state {:?}",
            self.event, self.from
        )
    }
}

impl std::error::Error for TransitionError {}

/// One running (or recently run) service process group and its bookkeeping.
#[expect(
    clippy::struct_excessive_bools,
    reason = "a stored record: each flag is one separate fact that the state file keeps as a field of its own"
)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub key: InstanceKey,
    pub id: InstanceId,
    pub generation: Generation,
    pub state: InstanceState,
    pub port: u16,
    pub scheme: String,
    pub url: String,
    pub branch: Option<String>,
    pub worktree: bool,
    pub is_primary: bool,
    pub head_at_start: Option<String>,
    pub dirty_at_start: bool,
    pub fingerprint_at_start: Fingerprint,
    pub fingerprint_at_ready: Option<Fingerprint>,
    pub reload: ReloadMode,
    pub last_ready_at: Option<Timestamp>,
    pub readiness: Option<ReadinessOutcome>,
    pub log_path: PathBuf,
    pub supervisor: Option<ProcessIdentity>,
    pub child: Option<ProcessIdentity>,
    pub child_pgid: Option<u32>,
    pub capabilities: BTreeMap<CapabilityName, Grant>,
    pub holders: Vec<Claim>,
    pub started_at: Timestamp,
    pub linger: Duration,
    pub linger_since: Option<Timestamp>,
    pub exit_code: Option<i32>,
    /// When a reap first found the supervisor dead and the child's group not empty.
    #[serde(default)]
    pub orphan_since: Option<Timestamp>,
    /// Launch hash of the service config the current child runs with. `None` in state
    /// written before the hash existed; it then never counts as a mismatch.
    #[serde(default)]
    pub config_hash: Option<String>,
    /// The session that started this instance. `None` in state written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<SessionKey>,
    /// The label of the starter at the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_label: Option<String>,
    /// Milliseconds from start to the first Ready. Set only when telemetry is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_ms: Option<u64>,
    /// CPU milliseconds the service used until the first Ready. Set only when telemetry is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_cpu_ms: Option<u64>,
    /// The `--env` pairs of the `up` that started this instance, applied at every launch.
    /// Kept on purpose in the state directory, so a value is not for secrets; shown nowhere.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env_overrides: BTreeMap<String, String>,
    /// Where the variant of the key came from. An ad hoc variant takes no settings from the
    /// config, also when the config gets a variant of that name later.
    #[serde(default, skip_serializing_if = "VariantOrigin::is_config")]
    pub variant_origin: VariantOrigin,
    /// Set while the instance waits for other builds before its first launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    /// The `up` that started this instance had `--no-deps`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_deps: bool,
    /// Dependencies that `--no-deps` left out and that were not running.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_deps: Vec<ServiceName>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_false(flag: &bool) -> bool {
    !*flag
}

/// An instance that another one waits for, as it was at the commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub instance: InstanceId,
    pub generation: Generation,
    /// For display only.
    pub service: ServiceName,
}

/// The wait of an instance that has not launched yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub waits_for: Vec<Blocker>,
    /// The supervisor launches at this time at the latest.
    pub until: Timestamp,
}

impl Hold {
    /// The services of the blockers, deduplicated and in name order.
    pub fn services(&self) -> Vec<ServiceName> {
        let services: std::collections::BTreeSet<&ServiceName> =
            self.waits_for.iter().map(|b| &b.service).collect();
        services.into_iter().cloned().collect()
    }
}

/// Whether the variant of an instance is in the config.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VariantOrigin {
    /// `[variants.<name>]` of `timeshare.toml` (and every instance with no variant).
    #[default]
    Config,
    /// Not in the config when the instance started: made by `up --variant NAME --env ...`.
    AdHoc,
}

impl VariantOrigin {
    pub const fn of(adhoc: bool) -> Self {
        if adhoc { Self::AdHoc } else { Self::Config }
    }

    pub const fn is_adhoc(self) -> bool {
        matches!(self, Self::AdHoc)
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    const fn is_config(&self) -> bool {
        !self.is_adhoc()
    }
}

impl Instance {
    /// Applies `ev` as the transition table allows; on error the instance is unchanged.
    pub fn apply(&mut self, ev: InstanceEvent, now: Timestamp) -> Result<(), TransitionError> {
        use InstanceEvent as E;
        use InstanceState as S;
        use ReadinessOutcome as R;
        match (self.state, &ev) {
            (S::Starting | S::Restarting, E::Readiness(outcome @ (R::Answered | R::Listening))) => {
                self.readiness = Some(*outcome);
                self.last_ready_at = Some(now);
                self.state = S::Ready;
            }
            (S::Starting | S::Restarting, E::Readiness(R::TimedOut)) => {
                self.readiness = Some(R::TimedOut);
            }
            (S::Starting | S::Ready, E::ChildExited { code }) => {
                self.exit_code = *code;
                if self.state == S::Starting {
                    self.readiness = Some(R::Exited { code: *code });
                }
                self.state = S::Crashed;
            }
            (S::Starting | S::Restarting, E::LaunchFailed { code }) => {
                self.exit_code = *code;
                self.readiness = Some(R::Exited { code: *code });
                self.state = S::Crashed;
            }
            (S::Ready | S::Crashed | S::Starting, E::RestartRequested) => {
                self.exit_code = None;
                self.readiness = None;
                self.state = S::Restarting;
            }
            (S::Starting | S::Restarting, E::ChildSpawned { child, pgid }) => {
                self.child = Some(child.clone());
                self.child_pgid = Some(*pgid);
            }
            // The exit of the child being replaced is expected.
            (S::Restarting | S::Stopping { .. }, E::ChildExited { .. }) => {}
            (S::Starting | S::Ready | S::Restarting | S::Crashed, E::StopRequested(reason)) => {
                self.state = S::Stopping { reason: *reason };
            }
            #[expect(
                clippy::match_same_arms,
                reason = "one arm for each row of the transition table; a merge with the `ChildExited` row hides the table"
            )]
            (S::Stopping { .. }, E::StopRequested(_)) => {}
            (S::Stopping { reason }, E::GroupEmpty) => {
                self.state = S::Stopped { reason };
            }
            (from, _) => return Err(TransitionError { from, event: ev }),
        }
        Ok(())
    }

    /// Whether `apply(ev)` would succeed in the current state.
    pub fn accepts(&self, ev: &InstanceEvent) -> bool {
        self.clone().apply(ev.clone(), self.started_at).is_ok()
    }

    /// Whether `session` holds this instance.
    pub fn held_by(&self, session: &SessionKey) -> bool {
        self.holders.iter().any(|c| &c.session == session)
    }

    /// The hold of an instance that waits for its first launch: only while it is Starting or
    /// Restarting. In any other state a stored hold is stale and nothing shows it.
    pub fn active_hold(&self) -> Option<&Hold> {
        self.hold.as_ref().filter(|_| {
            matches!(
                self.state,
                InstanceState::Starting | InstanceState::Restarting
            )
        })
    }

    /// Starting or Restarting with no readiness outcome.
    pub const fn is_building(&self) -> bool {
        matches!(
            self.state,
            InstanceState::Starting | InstanceState::Restarting
        ) && self.readiness.is_none()
    }

    /// How long the instance has run: from `started_at`, the commit time (a stored child
    /// carries no launch time, only a start time in ticks since boot); zero while a hold
    /// keeps the child back. After the hold ends it includes the time held. The stop fact
    /// of the supervisor counts from the launch instead.
    pub fn uptime(&self, now: Timestamp) -> Duration {
        if self.hold.is_some() {
            return Duration::ZERO;
        }
        now.since(self.started_at)
    }

    /// Drops the readiness of the previous child, before a new child starts.
    pub fn forget_readiness(&mut self) {
        self.readiness = None;
    }

    /// Moves the instance to `port` and keeps `url` in step with it.
    pub fn move_to_port(&mut self, port: u16) {
        self.port = port;
        self.url = local_url(&self.scheme, port);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ProjectId;
    use crate::session::SessionKey;
    use crate::testing::{TestResult, expect_err};

    impl Instance {
        fn sample() -> Self {
            let key = InstanceKey {
                project: ProjectId("app-00000000".into()),
                service: ServiceName("web".into()),
                checkout: PathBuf::from("/work/app"),
                ordinal: 0,
                variant: None,
            };
            Self {
                state: InstanceState::Starting,
                ..crate::testing::instance(key, Timestamp(1))
            }
        }
    }

    const NOW: Timestamp = Timestamp(5_000);

    fn in_state(state: InstanceState) -> Instance {
        Instance {
            state,
            ..Instance::sample()
        }
    }

    fn child(pid: u32) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            start_ticks: 7,
            boot_id: "boot".into(),
        }
    }

    fn all_events() -> Vec<InstanceEvent> {
        vec![
            InstanceEvent::ChildSpawned {
                child: child(9),
                pgid: 9,
            },
            InstanceEvent::Readiness(ReadinessOutcome::Answered),
            InstanceEvent::Readiness(ReadinessOutcome::Listening),
            InstanceEvent::Readiness(ReadinessOutcome::TimedOut),
            InstanceEvent::Readiness(ReadinessOutcome::Exited { code: Some(1) }),
            InstanceEvent::ChildExited { code: Some(1) },
            InstanceEvent::LaunchFailed { code: Some(1) },
            InstanceEvent::RestartRequested,
            InstanceEvent::StopRequested(StopReason::Requested),
            InstanceEvent::GroupEmpty,
        ]
    }

    #[test]
    fn starting_becomes_ready_when_answered_or_listening() -> TestResult {
        for outcome in [ReadinessOutcome::Answered, ReadinessOutcome::Listening] {
            let mut i = in_state(InstanceState::Starting);
            i.apply(InstanceEvent::Readiness(outcome), NOW)?;
            assert_eq!(i.state, InstanceState::Ready);
            assert_eq!(i.last_ready_at, Some(NOW));
            assert_eq!(i.readiness, Some(outcome));
        }
        Ok(())
    }

    #[test]
    fn starting_stays_starting_on_timed_out_and_records_it() -> TestResult {
        let mut i = in_state(InstanceState::Starting);
        i.apply(InstanceEvent::Readiness(ReadinessOutcome::TimedOut), NOW)?;
        assert_eq!(i.state, InstanceState::Starting);
        assert_eq!(i.readiness, Some(ReadinessOutcome::TimedOut));
        assert_eq!(i.last_ready_at, None);
        Ok(())
    }

    #[test]
    fn child_exit_while_starting_or_ready_is_a_crash_with_exit_code() -> TestResult {
        for from in [InstanceState::Starting, InstanceState::Ready] {
            let mut i = in_state(from);
            i.apply(InstanceEvent::ChildExited { code: Some(3) }, NOW)?;
            assert_eq!(i.state, InstanceState::Crashed);
            assert_eq!(i.exit_code, Some(3));
        }
        Ok(())
    }

    #[test]
    fn child_exit_while_starting_records_exited_readiness() -> TestResult {
        let mut i = in_state(InstanceState::Starting);
        i.apply(InstanceEvent::ChildExited { code: Some(3) }, NOW)?;
        assert_eq!(
            i.readiness,
            Some(ReadinessOutcome::Exited { code: Some(3) })
        );
        Ok(())
    }

    #[test]
    fn child_exit_while_ready_keeps_readiness() -> TestResult {
        let mut i = Instance {
            readiness: Some(ReadinessOutcome::Listening),
            ..in_state(InstanceState::Ready)
        };
        i.apply(InstanceEvent::ChildExited { code: Some(3) }, NOW)?;
        assert_eq!(i.readiness, Some(ReadinessOutcome::Listening));
        Ok(())
    }

    #[test]
    fn restart_clears_exit_code_and_readiness() -> TestResult {
        let mut i = Instance {
            exit_code: Some(3),
            readiness: Some(ReadinessOutcome::Exited { code: Some(3) }),
            ..in_state(InstanceState::Crashed)
        };
        i.apply(InstanceEvent::RestartRequested, NOW)?;
        assert_eq!(i.state, InstanceState::Restarting);
        assert_eq!(i.exit_code, None);
        assert_eq!(i.readiness, None);
        Ok(())
    }

    #[test]
    fn crash_without_exit_code_leaves_exit_code_none() -> TestResult {
        let mut i = in_state(InstanceState::Ready);
        i.apply(InstanceEvent::ChildExited { code: None }, NOW)?;
        assert_eq!(i.state, InstanceState::Crashed);
        assert_eq!(i.exit_code, None);
        Ok(())
    }

    #[test]
    fn restart_requested_from_ready_crashed_or_starting_is_restarting() -> TestResult {
        for from in [
            InstanceState::Ready,
            InstanceState::Crashed,
            InstanceState::Starting,
        ] {
            let mut i = in_state(from);
            i.apply(InstanceEvent::RestartRequested, NOW)?;
            assert_eq!(i.state, InstanceState::Restarting);
        }
        Ok(())
    }

    #[test]
    fn starting_child_spawned_records_child() -> TestResult {
        let mut i = in_state(InstanceState::Starting);
        i.apply(
            InstanceEvent::ChildSpawned {
                child: child(9),
                pgid: 9,
            },
            NOW,
        )?;
        assert_eq!(i.state, InstanceState::Starting);
        assert_eq!(i.child, Some(child(9)));
        assert_eq!(i.child_pgid, Some(9));
        Ok(())
    }

    #[test]
    fn restarting_child_spawned_replaces_child_and_pgid() -> TestResult {
        let mut i = in_state(InstanceState::Restarting);
        i.child = Some(child(1));
        i.child_pgid = Some(1);
        i.apply(
            InstanceEvent::ChildSpawned {
                child: child(9),
                pgid: 9,
            },
            NOW,
        )?;
        assert_eq!(i.state, InstanceState::Restarting);
        assert_eq!(i.child, Some(child(9)));
        assert_eq!(i.child_pgid, Some(9));
        Ok(())
    }

    #[test]
    fn restarting_becomes_ready_when_answered_or_listening() -> TestResult {
        for outcome in [ReadinessOutcome::Answered, ReadinessOutcome::Listening] {
            let mut i = in_state(InstanceState::Restarting);
            i.apply(InstanceEvent::Readiness(outcome), NOW)?;
            assert_eq!(i.state, InstanceState::Ready);
            assert_eq!(i.last_ready_at, Some(NOW));
        }
        Ok(())
    }

    #[test]
    fn restarting_ignores_the_exit_of_the_old_child() -> TestResult {
        let mut i = in_state(InstanceState::Restarting);
        i.apply(InstanceEvent::ChildExited { code: Some(143) }, NOW)?;
        assert_eq!(i.state, InstanceState::Restarting);
        assert_eq!(i.exit_code, None);
        Ok(())
    }

    #[test]
    fn stop_requested_from_any_non_terminal_state_is_stopping() -> TestResult {
        for from in [
            InstanceState::Starting,
            InstanceState::Ready,
            InstanceState::Restarting,
            InstanceState::Crashed,
        ] {
            let mut i = in_state(from);
            i.apply(InstanceEvent::StopRequested(StopReason::Evicted), NOW)?;
            assert_eq!(
                i.state,
                InstanceState::Stopping {
                    reason: StopReason::Evicted
                }
            );
        }
        Ok(())
    }

    #[test]
    fn stop_requested_while_stopping_keeps_the_first_reason() -> TestResult {
        let mut i = in_state(InstanceState::Stopping {
            reason: StopReason::LingerEnded,
        });
        i.apply(InstanceEvent::StopRequested(StopReason::Forced), NOW)?;
        assert_eq!(
            i.state,
            InstanceState::Stopping {
                reason: StopReason::LingerEnded
            }
        );
        Ok(())
    }

    #[test]
    fn stopping_child_exit_stays_stopping() -> TestResult {
        let stopping = InstanceState::Stopping {
            reason: StopReason::Requested,
        };
        let mut i = in_state(stopping);
        i.apply(InstanceEvent::ChildExited { code: Some(0) }, NOW)?;
        assert_eq!(i.state, stopping);
        assert_eq!(i.exit_code, None);
        Ok(())
    }

    #[test]
    fn stopping_group_empty_is_stopped_with_the_same_reason() -> TestResult {
        let mut i = in_state(InstanceState::Stopping {
            reason: StopReason::Swept,
        });
        i.apply(InstanceEvent::GroupEmpty, NOW)?;
        assert_eq!(
            i.state,
            InstanceState::Stopped {
                reason: StopReason::Swept
            }
        );
        Ok(())
    }

    #[test]
    fn stopped_rejects_every_event() -> TestResult {
        let stopped = InstanceState::Stopped {
            reason: StopReason::Requested,
        };
        for ev in all_events() {
            let mut i = in_state(stopped);
            let err = expect_err(i.apply(ev.clone(), NOW))?;
            assert_eq!(err.from, stopped);
            assert_eq!(err.event, ev);
            assert_eq!(i, in_state(stopped));
        }
        Ok(())
    }

    #[test]
    fn invalid_transitions_are_errors() -> TestResult {
        let stopping = InstanceState::Stopping {
            reason: StopReason::Requested,
        };
        let invalid = [
            (
                InstanceState::Ready,
                InstanceEvent::Readiness(ReadinessOutcome::Answered),
            ),
            (
                InstanceState::Crashed,
                InstanceEvent::ChildExited { code: Some(1) },
            ),
            (InstanceState::Ready, InstanceEvent::GroupEmpty),
            (InstanceState::Starting, InstanceEvent::GroupEmpty),
            (InstanceState::Restarting, InstanceEvent::RestartRequested),
            (stopping, InstanceEvent::RestartRequested),
            (
                stopping,
                InstanceEvent::Readiness(ReadinessOutcome::Answered),
            ),
            (
                InstanceState::Starting,
                InstanceEvent::Readiness(ReadinessOutcome::Exited { code: None }),
            ),
            (
                InstanceState::Ready,
                InstanceEvent::LaunchFailed { code: Some(1) },
            ),
        ];
        for (from, ev) in invalid {
            let mut i = in_state(from);
            let err = expect_err(i.apply(ev.clone(), NOW))?;
            assert_eq!(err, TransitionError { from, event: ev });
            assert_eq!(i, in_state(from), "state changed on error");
        }
        Ok(())
    }

    #[test]
    fn launch_failed_while_starting_is_crashed() -> TestResult {
        let mut i = in_state(InstanceState::Starting);
        i.apply(InstanceEvent::LaunchFailed { code: Some(2) }, NOW)?;
        assert_eq!(i.state, InstanceState::Crashed);
        assert_eq!(i.exit_code, Some(2));
        assert_eq!(
            i.readiness,
            Some(ReadinessOutcome::Exited { code: Some(2) })
        );
        Ok(())
    }

    #[test]
    fn launch_failed_while_restarting_is_crashed() -> TestResult {
        let mut i = in_state(InstanceState::Restarting);
        i.apply(InstanceEvent::LaunchFailed { code: None }, NOW)?;
        assert_eq!(i.state, InstanceState::Crashed);
        assert_eq!(i.exit_code, None);
        assert_eq!(i.readiness, Some(ReadinessOutcome::Exited { code: None }));
        Ok(())
    }

    #[test]
    fn launch_failed_elsewhere_is_error() -> TestResult {
        let stopping = InstanceState::Stopping {
            reason: StopReason::Requested,
        };
        let stopped = InstanceState::Stopped {
            reason: StopReason::Requested,
        };
        for from in [
            InstanceState::Ready,
            InstanceState::Crashed,
            stopping,
            stopped,
        ] {
            let ev = InstanceEvent::LaunchFailed { code: Some(1) };
            let mut i = in_state(from);
            let err = expect_err(i.apply(ev.clone(), NOW))?;
            assert_eq!(err, TransitionError { from, event: ev });
            assert_eq!(i, in_state(from), "state changed on error");
        }
        Ok(())
    }

    #[test]
    fn restarting_timed_out_records_readiness() -> TestResult {
        let mut i = in_state(InstanceState::Restarting);
        i.apply(InstanceEvent::Readiness(ReadinessOutcome::TimedOut), NOW)?;
        assert_eq!(i.state, InstanceState::Restarting);
        assert_eq!(i.readiness, Some(ReadinessOutcome::TimedOut));
        assert_eq!(i.last_ready_at, None);
        Ok(())
    }

    #[test]
    fn instance_without_orphan_since_still_reads() -> TestResult {
        let mut json = serde_json::to_value(Instance::sample())?;
        json.as_object_mut()
            .ok_or("the instance is not a JSON object")?
            .remove("orphan_since");
        let read: Instance = serde_json::from_value(json)?;
        assert_eq!(read.orphan_since, None);
        Ok(())
    }

    #[test]
    fn instance_without_telemetry_fields_still_reads_and_writes_none() -> TestResult {
        let json = serde_json::to_value(Instance::sample())?;
        for field in ["starter", "cold_ms", "cold_cpu_ms"] {
            assert!(
                json.get(field).is_none(),
                "{field} is not written when None"
            );
        }
        let read: Instance = serde_json::from_value(json)?;
        assert_eq!(read.starter, None);
        assert_eq!(read.cold_ms, None);
        assert_eq!(read.cold_cpu_ms, None);
        Ok(())
    }

    /// An instance as the version before `starter_label` wrote it.
    const OLD_INSTANCE: &str = r#"{
        "key": {"project": "app-00000000", "service": "web", "checkout": "/work/app", "ordinal": 0},
        "id": "app-00000000.web.70467eff.0",
        "generation": "gen-0",
        "state": "Ready",
        "port": 20000,
        "scheme": "http",
        "url": "http://localhost:20000",
        "branch": null,
        "worktree": false,
        "is_primary": true,
        "head_at_start": null,
        "dirty_at_start": false,
        "fingerprint_at_start": {"full": "fp", "groups": {}},
        "fingerprint_at_ready": null,
        "reload": "Watch",
        "last_ready_at": null,
        "readiness": null,
        "log_path": "/fake-logs/x.log",
        "supervisor": null,
        "child": null,
        "child_pgid": null,
        "capabilities": {},
        "holders": [],
        "started_at": 1,
        "linger": {"secs": 600, "nanos": 0},
        "linger_since": null,
        "exit_code": null,
        "orphan_since": null,
        "config_hash": null
    }"#;

    #[test]
    fn stored_instance_without_env_overrides_loads() -> TestResult {
        let read: Instance = serde_json::from_str(OLD_INSTANCE)?;
        assert!(read.env_overrides.is_empty());
        assert_eq!(read.variant_origin, VariantOrigin::Config);
        let json = serde_json::to_value(&read)?;
        for field in ["env_overrides", "variant_origin"] {
            assert!(
                json.get(field).is_none(),
                "{field} is not written when empty"
            );
        }
        Ok(())
    }

    #[test]
    fn env_overrides_and_the_adhoc_flag_are_stored() -> TestResult {
        let mut inst = Instance::sample();
        inst.env_overrides.insert("A".into(), "1".into());
        inst.variant_origin = VariantOrigin::AdHoc;
        let read: Instance = serde_json::from_value(serde_json::to_value(&inst)?)?;
        assert_eq!(read, inst);
        Ok(())
    }

    #[test]
    fn instance_without_starter_label_still_reads() -> TestResult {
        let read: Instance = serde_json::from_str(OLD_INSTANCE)?;
        assert_eq!(read.starter, None);
        assert_eq!(read.starter_label, None);
        let json = serde_json::to_value(&read)?;
        for field in ["starter", "starter_label"] {
            assert!(
                json.get(field).is_none(),
                "{field} is not written when None"
            );
        }
        Ok(())
    }

    #[test]
    fn stored_instance_without_variant_loads() -> TestResult {
        let read: Instance = serde_json::from_str(OLD_INSTANCE)?;
        assert_eq!(read.key.variant, None);
        assert_eq!(read.key.id(), read.id);
        Ok(())
    }

    #[test]
    fn the_instance_builder_gives_a_variant_instance_no_primary_flag() {
        let plain = crate::testing::instance(Instance::sample().key, Timestamp(1));
        assert!(plain.is_primary);
        let key = plain
            .key
            .in_variant(Some(crate::ids::VariantName("testdb".into())));
        let variant = crate::testing::instance(key.clone(), Timestamp(1));
        assert!(!variant.is_primary);
        assert_eq!(variant.id, key.id());
    }

    #[test]
    fn starter_and_label_round_trip() -> TestResult {
        let starter = SessionKey::Human { uid: 1 };
        let set = Instance {
            starter: Some(starter.clone()),
            starter_label: Some("a".into()),
            ..Instance::sample()
        };
        let read: Instance = serde_json::from_value(serde_json::to_value(&set)?)?;
        assert_eq!(read.starter, Some(starter));
        assert_eq!(read.starter_label.as_deref(), Some("a"));
        assert_eq!(read, set);
        Ok(())
    }

    #[test]
    fn old_instance_json_loads_without_the_new_fields() -> TestResult {
        let read: Instance = serde_json::from_str(OLD_INSTANCE)?;
        assert_eq!(read.hold, None);
        assert!(!read.no_deps);
        assert_eq!(read.missing_deps, Vec::<ServiceName>::new());
        Ok(())
    }

    #[test]
    fn new_fields_are_left_out_when_empty() -> TestResult {
        let json = serde_json::to_value(Instance::sample())?;
        for key in ["hold", "no_deps", "missing_deps"] {
            assert!(json.get(key).is_none(), "{key} is written: {json}");
        }
        Ok(())
    }

    #[test]
    fn new_fields_round_trip_when_set() -> TestResult {
        let set = Instance {
            hold: Some(Hold {
                waits_for: vec![Blocker {
                    instance: InstanceId("app.api.0.0".into()),
                    generation: Generation("g1".into()),
                    service: ServiceName("api".into()),
                }],
                until: Timestamp(9),
            }),
            no_deps: true,
            missing_deps: vec![ServiceName("db".into())],
            ..Instance::sample()
        };
        let read: Instance = serde_json::from_value(serde_json::to_value(&set)?)?;
        assert_eq!(read, set);
        Ok(())
    }

    #[test]
    fn only_a_starting_or_restarting_instance_without_readiness_is_building() {
        let settled = Some(ReadinessOutcome::TimedOut);
        for (state, readiness, building) in [
            (InstanceState::Starting, None, true),
            (InstanceState::Restarting, None, true),
            (InstanceState::Starting, settled, false),
            (InstanceState::Restarting, settled, false),
            (InstanceState::Ready, None, false),
            (InstanceState::Crashed, None, false),
            (
                InstanceState::Stopping {
                    reason: StopReason::Requested,
                },
                None,
                false,
            ),
        ] {
            let inst = Instance {
                readiness,
                ..in_state(state)
            };
            assert_eq!(inst.is_building(), building, "{state:?} {readiness:?}");
        }
    }

    #[test]
    fn transition_error_names_state_and_event() {
        let err = TransitionError {
            from: InstanceState::Crashed,
            event: InstanceEvent::GroupEmpty,
        };
        assert_eq!(
            err.to_string(),
            "event GroupEmpty is not allowed in state Crashed"
        );
    }
}
