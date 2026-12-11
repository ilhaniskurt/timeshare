//! The record of one dev run: what a detached `dev up` asked for and what it did so far.

use crate::ids::{IdError, InstanceId, ProjectId, ServiceName, is_file_name};
use crate::instance::ReadinessOutcome;
use crate::process::{ProbeResult, ProcessIdentity};
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

/// How long a record may stay without a starter identity before the run counts as dead.
const IDENTITY_GRACE: Duration = Duration::from_secs(10);

/// Opaque id of one dev run; it is a file name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DevRunId(pub String);

impl DevRunId {
    /// The id in `s`, for a text that comes from the user: a file name that does not start
    /// with `.` (the store hides those).
    pub fn parse(s: &str) -> Result<Self, IdError> {
        if is_file_name(s) && !s.starts_with('.') {
            Ok(Self(s.to_owned()))
        } else {
            Err(IdError(s.to_owned()))
        }
    }
}

/// What the run did for a service, or plans to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DevRunStep {
    Planned {
        waits_for: Vec<ServiceName>,
    },
    /// Committed and held: the service waits for these services to build.
    Waiting {
        waits_for: Vec<ServiceName>,
    },
    Committed {
        instance: InstanceId,
        url: String,
        branch: Option<String>,
        verb: DevRunVerb,
        started_by: Option<String>,
    },
    Ready {
        instance: InstanceId,
        outcome: ReadinessOutcome,
        after_ms: u64,
    },
}

/// How a run got its instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DevRunVerb {
    Started,
    Joined,
    Restarted,
}

impl DevRunVerb {
    /// The word shown to users.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Joined => "joined",
            Self::Restarted => "restarted",
        }
    }
}

/// One step of one service, in the order the run took it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevRunLine {
    pub service: ServiceName,
    pub step: DevRunStep,
}

/// Why a run failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevRunFailure {
    pub code: String,
    pub exit_code: u8,
    pub message: String,
    pub text: String,
    pub hint_commands: Vec<String>,
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DevRunEnd {
    Succeeded,
    Cancelled,
    Failed(DevRunFailure),
}

/// The stored record of one dev run. The starter writes it; a cancel request is not part
/// of it, so no write of the record can undo one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevRunRecord {
    pub id: DevRunId,
    pub project: ProjectId,
    pub checkout: PathBuf,
    pub cwd: PathBuf,
    pub profile: String,
    pub requested: Vec<ServiceName>,
    pub label: String,
    pub created_at: Timestamp,
    pub starter: Option<ProcessIdentity>,
    pub history: Vec<DevRunLine>,
    pub end: Option<(Timestamp, DevRunEnd)>,
}

impl DevRunRecord {
    /// Whether the run asked for `s` or has a step for it.
    pub fn covers(&self, s: &ServiceName) -> bool {
        self.requested.contains(s) || self.history.iter().any(|line| line.service == *s)
    }

    /// The newest step of each service.
    pub fn latest(&self) -> BTreeMap<ServiceName, &DevRunStep> {
        self.history
            .iter()
            .map(|line| (line.service.clone(), &line.step))
            .collect()
    }

    /// Unfinished, and the starter is gone: `probe` says it is another process or none,
    /// or no identity was written within 10 s of `created_at`.
    ///
    /// `probe` is the result for the recorded starter, `None` when there is none. A probe
    /// that cannot tell (`Unreadable`) does not prove death.
    pub fn is_dead(&self, probe: Option<ProbeResult>, now: Timestamp) -> bool {
        if self.end.is_some() {
            return false;
        }
        match (&self.starter, probe) {
            (None, _) => now.since(self.created_at) >= IDENTITY_GRACE,
            (Some(_), Some(ProbeResult::Gone | ProbeResult::Different)) => true,
            (Some(_), _) => false,
        }
    }
}

/// `runs` oldest first: by `created_at`, then id.
pub fn oldest_first(mut runs: Vec<DevRunRecord>) -> Vec<DevRunRecord> {
    runs.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    fn service(name: &str) -> ServiceName {
        ServiceName(name.into())
    }

    fn record() -> DevRunRecord {
        crate::testing::dev_run("run-1", "app-00000000", Timestamp(1_000))
    }

    fn identity() -> ProcessIdentity {
        ProcessIdentity {
            pid: 7,
            start_ticks: 1,
            boot_id: "boot".into(),
        }
    }

    fn at(secs: u64) -> Timestamp {
        Timestamp(1_000).plus(Duration::from_secs(secs))
    }

    fn planned(name: &str) -> DevRunLine {
        DevRunLine {
            service: service(name),
            step: DevRunStep::Planned { waits_for: vec![] },
        }
    }

    #[test]
    fn dead_without_identity_only_after_ten_seconds() {
        let run = record();
        assert!(!run.is_dead(None, at(0)));
        assert!(!run.is_dead(None, at(9)));
        assert!(run.is_dead(None, at(10)));
    }

    #[test]
    fn dead_with_identity_only_when_the_probe_proves_it() {
        let run = DevRunRecord {
            starter: Some(identity()),
            ..record()
        };
        let long_after = at(3_600);
        assert!(!run.is_dead(Some(ProbeResult::Same), long_after));
        assert!(!run.is_dead(Some(ProbeResult::Unreadable), long_after));
        assert!(!run.is_dead(None, long_after));
        assert!(run.is_dead(Some(ProbeResult::Gone), at(0)));
        assert!(run.is_dead(Some(ProbeResult::Different), at(0)));
    }

    #[test]
    fn finished_run_is_never_dead() {
        let done = DevRunRecord {
            end: Some((at(1), DevRunEnd::Succeeded)),
            ..record()
        };
        assert!(!done.is_dead(None, at(3_600)));
        let with_starter = DevRunRecord {
            starter: Some(identity()),
            ..done
        };
        assert!(!with_starter.is_dead(Some(ProbeResult::Gone), at(3_600)));
    }

    #[test]
    fn covers_requested_and_planned() {
        let run = DevRunRecord {
            history: vec![planned("db")],
            ..record()
        };
        assert!(run.covers(&service("web")));
        assert!(run.covers(&service("db")));
        assert!(!run.covers(&service("other")));
    }

    #[test]
    fn latest_is_the_newest_step_of_each_service() {
        let ready = DevRunStep::Ready {
            instance: InstanceId("i".into()),
            outcome: ReadinessOutcome::Answered,
            after_ms: 5,
        };
        let run = DevRunRecord {
            history: vec![
                planned("web"),
                planned("db"),
                DevRunLine {
                    service: service("web"),
                    step: ready.clone(),
                },
            ],
            ..record()
        };
        let latest = run.latest();
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[&service("web")], &ready);
        assert_eq!(
            latest[&service("db")],
            &DevRunStep::Planned { waits_for: vec![] }
        );
    }

    #[test]
    fn oldest_first_orders_by_creation_then_id() {
        let at = |id: &str, ms: u64| crate::testing::dev_run(id, "p", Timestamp(ms));
        let sorted = oldest_first(vec![at("c", 3), at("b", 2), at("a", 2), at("z", 1)]);
        let ids: Vec<&str> = sorted.iter().map(|r| r.id.0.as_str()).collect();
        assert_eq!(ids, ["z", "a", "b", "c"]);
    }

    #[test]
    fn verbs_have_their_words() {
        assert_eq!(DevRunVerb::Started.as_str(), "started");
        assert_eq!(DevRunVerb::Joined.as_str(), "joined");
        assert_eq!(DevRunVerb::Restarted.as_str(), "restarted");
    }

    #[test]
    fn parse_accepts_only_file_names() {
        assert_eq!(DevRunId::parse("run-1"), Ok(DevRunId("run-1".into())));
        assert_eq!(DevRunId::parse("a.b"), Ok(DevRunId("a.b".into())));
        // A hidden id: the store refuses it, and a scan would skip its record.
        for bad in ["", ".", "..", "a/b", "../x", "a\0b", ".hidden", ".a.json"] {
            assert_eq!(DevRunId::parse(bad), Err(IdError(bad.into())), "{bad:?}");
        }
    }

    #[test]
    fn a_record_survives_json() -> TestResult {
        let run = DevRunRecord {
            starter: Some(identity()),
            history: vec![planned("web")],
            end: Some((
                at(2),
                DevRunEnd::Failed(DevRunFailure {
                    code: "x".into(),
                    exit_code: 4,
                    message: "m".into(),
                    text: "t".into(),
                    hint_commands: vec!["h".into()],
                }),
            )),
            ..record()
        };
        let json = serde_json::to_string(&run)?;
        assert_eq!(serde_json::from_str::<DevRunRecord>(&json)?, run);
        Ok(())
    }
}
