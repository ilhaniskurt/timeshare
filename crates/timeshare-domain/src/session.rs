use crate::ids::SessionId;
use crate::process::ProcessIdentity;
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Whether a holder is an agent session or a human.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HolderKind {
    Agent,
    Human,
}

impl HolderKind {
    /// The lowercase name of the kind, as shown to users and in JSON output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }
}

/// How a session is identified.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SessionKey {
    Anchor {
        pid: u32,
        start_ticks: u64,
        boot_id: String,
    },
    Id(SessionId),
    Human {
        uid: u32,
    },
}

/// What an agent session is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activity {
    Active { since: Timestamp },
    Idle { since: Timestamp },
}

/// A holder session known to timeshare.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub key: SessionKey,
    pub session_id: SessionId,
    pub label: String,
    pub kind: HolderKind,
    pub anchor: Option<ProcessIdentity>,
    pub activity: Activity,
    pub hold_until: Option<Timestamp>,
    pub last_command_at: Timestamp,
    /// The directory of the last hook of this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// The directory given to the last `up` or `restart` of this session (for MCP only
    /// an explicit `cwd`); it wins over `cwd` until a hook reports another directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<PathBuf>,
    /// Whether this agent session has called `up` (counted once for the telemetry).
    #[serde(default)]
    pub called_up: bool,
}

/// What a probe says about a session's anchor process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorStatus {
    Alive,
    Dead,
    Unknown,
}

/// Whether a session still counts as a holder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Live,
    Parked,
    Released,
}

impl Liveness {
    /// The lowercase name of the liveness, as shown to users and in JSON output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Parked => "parked",
            Self::Released => "released",
        }
    }
}

/// Time limits that decide session liveness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivenessPolicy {
    pub idle_park: Duration,
    pub anchorless_ttl: Duration,
    pub human_idle_expiry: Duration,
    pub hold_max: Duration,
}

impl Default for LivenessPolicy {
    fn default() -> Self {
        Self {
            idle_park: Duration::from_mins(30),
            anchorless_ttl: Duration::from_mins(30),
            human_idle_expiry: Duration::from_hours(12),
            hold_max: Duration::from_hours(1),
        }
    }
}

/// Why a hold request was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldError {
    TooLong { max: Duration },
}

impl fmt::Display for HoldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong { max } => {
                write!(f, "hold is limited to {} minutes", max.as_secs() / 60)
            }
        }
    }
}

impl std::error::Error for HoldError {}

impl LivenessPolicy {
    /// Refuses a hold of `d` that is longer than `hold_max`.
    pub fn check_hold(&self, d: Duration) -> Result<(), HoldError> {
        if d > self.hold_max {
            return Err(HoldError::TooLong { max: self.hold_max });
        }
        Ok(())
    }
}

impl Session {
    /// Marks the session active and counts it as a command.
    pub fn mark_active(&mut self, now: Timestamp) {
        self.activity = Activity::Active { since: now };
        self.touch(now);
    }

    /// Marks the session idle; an existing idle start is kept.
    pub fn mark_idle(&mut self, now: Timestamp) {
        if !matches!(self.activity, Activity::Idle { .. }) {
            self.activity = Activity::Idle { since: now };
        }
    }

    /// Starts the session in `dir`: sets `cwd` and clears `work_dir`.
    pub fn start_in(&mut self, dir: &Path) {
        self.cwd = Some(dir.to_path_buf());
        self.work_dir = None;
    }

    /// Records the hook directory `dir`. A first directory keeps `work_dir`; a changed one
    /// clears it; the same one changes nothing.
    pub fn set_cwd(&mut self, dir: &Path) {
        match self.cwd.as_deref() {
            Some(known) if known == dir => {}
            Some(_) => self.start_in(dir),
            None => self.cwd = Some(dir.to_path_buf()),
        }
    }

    /// The directory the session works in: `work_dir`, else `cwd`.
    pub fn working_dir(&self) -> Option<&Path> {
        self.work_dir.as_deref().or(self.cwd.as_deref())
    }

    /// Records a command at `now`.
    pub fn touch(&mut self, now: Timestamp) {
        self.last_command_at = now;
    }

    /// Keeps the session from parking for `d`. The caller checks `d` with
    /// [`LivenessPolicy::check_hold`] first.
    pub fn hold(&mut self, d: Duration, now: Timestamp) {
        self.hold_until = Some(now.plus(d));
        self.touch(now);
    }
}

/// Decides whether `s` is live, parked or released at `now`.
pub fn liveness(s: &Session, anchor: AnchorStatus, now: Timestamp, p: &LivenessPolicy) -> Liveness {
    if s.kind == HolderKind::Human {
        return if now.since(s.last_command_at) >= p.human_idle_expiry {
            Liveness::Released
        } else {
            Liveness::Live
        };
    }
    let protected = s.hold_until.is_some_and(|t| t > now);
    if s.anchor.is_none() {
        return if protected || now.since(s.last_command_at) < p.anchorless_ttl {
            Liveness::Live
        } else {
            Liveness::Released
        };
    }
    if anchor == AnchorStatus::Dead {
        return Liveness::Released;
    }
    match s.activity {
        Activity::Idle { since } if !protected && now.since(since) >= p.idle_park => {
            Liveness::Parked
        }
        Activity::Active { .. } | Activity::Idle { .. } => Liveness::Live,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    const fn m(n: u64) -> Timestamp {
        Timestamp(n * 60_000)
    }

    const fn h(n: u64) -> Timestamp {
        Timestamp(n * 3_600_000)
    }

    fn policy() -> LivenessPolicy {
        LivenessPolicy::default()
    }

    fn anchor() -> ProcessIdentity {
        ProcessIdentity {
            pid: 42,
            start_ticks: 7,
            boot_id: "boot".into(),
        }
    }

    fn agent() -> Session {
        Session {
            key: SessionKey::Id(SessionId("s1".into())),
            session_id: SessionId("s1".into()),
            label: "agent".into(),
            kind: HolderKind::Agent,
            anchor: Some(anchor()),
            activity: Activity::Active { since: m(0) },
            hold_until: None,
            last_command_at: m(0),
            cwd: None,
            work_dir: None,
            called_up: false,
        }
    }

    fn idle_agent() -> Session {
        Session {
            activity: Activity::Idle { since: m(0) },
            ..agent()
        }
    }

    fn anchorless() -> Session {
        Session {
            anchor: None,
            ..agent()
        }
    }

    fn human() -> Session {
        Session {
            key: SessionKey::Human { uid: 1000 },
            session_id: SessionId("user:1000:pts/3".into()),
            label: "user:1000:pts/3".into(),
            kind: HolderKind::Human,
            ..agent()
        }
    }

    fn live(s: &Session, a: AnchorStatus, now: Timestamp) -> Liveness {
        liveness(s, a, now, &policy())
    }

    #[test]
    fn agent_dead_anchor_releases_at_once() {
        for s in [agent(), idle_agent()] {
            assert_eq!(live(&s, AnchorStatus::Dead, m(1)), Liveness::Released);
        }
    }

    #[test]
    fn agent_active_is_live_without_timer() {
        assert_eq!(live(&agent(), AnchorStatus::Alive, m(500)), Liveness::Live);
    }

    #[test]
    fn agent_idle_under_30m_is_live() {
        assert_eq!(
            live(&idle_agent(), AnchorStatus::Alive, m(29)),
            Liveness::Live
        );
    }

    #[test]
    fn agent_idle_30m_is_parked() {
        assert_eq!(
            live(&idle_agent(), AnchorStatus::Alive, m(30)),
            Liveness::Parked
        );
    }

    #[test]
    fn hold_prevents_parking_until_it_expires() {
        let mut s = idle_agent();
        s.hold(Duration::from_mins(45), m(0));
        assert_eq!(live(&s, AnchorStatus::Alive, m(44)), Liveness::Live);
        assert_eq!(live(&s, AnchorStatus::Alive, m(46)), Liveness::Parked);
    }

    #[test]
    fn hold_over_60m_is_rejected() {
        assert_eq!(
            policy().check_hold(Duration::from_mins(61)),
            Err(HoldError::TooLong {
                max: Duration::from_mins(60)
            })
        );
        assert_eq!(policy().check_hold(Duration::from_mins(60)), Ok(()));
    }

    #[test]
    fn hold_of_exactly_60m_is_accepted_and_touches() {
        let mut s = agent();
        s.hold(Duration::from_hours(1), m(5));
        assert_eq!(s.hold_until, Some(m(65)));
        assert_eq!(s.last_command_at, m(5));
    }

    #[test]
    fn parked_session_revives_on_activity() {
        let mut s = idle_agent();
        assert_eq!(live(&s, AnchorStatus::Alive, m(60)), Liveness::Parked);
        s.mark_active(m(60));
        assert_eq!(live(&s, AnchorStatus::Alive, m(60)), Liveness::Live);
        assert_eq!(s.activity, Activity::Active { since: m(60) });
        assert_eq!(s.last_command_at, m(60));
    }

    #[test]
    fn unknown_anchor_counts_as_alive() {
        assert_eq!(
            live(&agent(), AnchorStatus::Unknown, m(500)),
            Liveness::Live
        );
        assert_eq!(
            live(&idle_agent(), AnchorStatus::Unknown, m(30)),
            Liveness::Parked
        );
    }

    #[test]
    fn anchorless_agent_has_30m_ttl_renewed_by_touch() {
        let mut s = anchorless();
        assert_eq!(live(&s, AnchorStatus::Unknown, m(29)), Liveness::Live);
        assert_eq!(live(&s, AnchorStatus::Unknown, m(31)), Liveness::Released);
        s.touch(m(20));
        assert_eq!(live(&s, AnchorStatus::Unknown, m(49)), Liveness::Live);
    }

    #[test]
    fn anchorless_agent_survives_while_held() {
        let mut held = anchorless();
        held.hold_until = Some(m(50));
        assert_eq!(live(&held, AnchorStatus::Unknown, m(49)), Liveness::Live);
        assert_eq!(
            live(&held, AnchorStatus::Unknown, m(50)),
            Liveness::Released
        );
    }

    #[test]
    fn human_ignores_idle_timer_and_anchor() {
        let s = Session {
            activity: Activity::Idle { since: m(0) },
            last_command_at: m(0),
            ..human()
        };
        assert_eq!(live(&s, AnchorStatus::Dead, m(600)), Liveness::Live);
    }

    #[test]
    fn human_expires_after_12h_since_last_command() {
        let s = human();
        let just_before = Timestamp(h(12).0 - 1);
        assert_eq!(live(&s, AnchorStatus::Alive, just_before), Liveness::Live);
        assert_eq!(live(&s, AnchorStatus::Alive, h(12)), Liveness::Released);
    }

    fn session(key: SessionKey) -> Session {
        crate::testing::session(key, h(0))
    }

    #[test]
    fn a_new_hook_cwd_clears_the_work_dir() {
        let mut s = session(SessionKey::Human { uid: 1 });
        s.start_in(Path::new("/w/main"));
        s.work_dir = Some("/w/wt".into());
        s.set_cwd(Path::new("/w/main"));
        assert_eq!(s.working_dir(), Some(Path::new("/w/wt")));
        s.set_cwd(Path::new("/w/other"));
        assert_eq!(s.working_dir(), Some(Path::new("/w/other")));
    }

    #[test]
    fn start_in_clears_the_work_dir() {
        let mut s = session(SessionKey::Human { uid: 1 });
        s.work_dir = Some("/w/wt".into());
        s.start_in(Path::new("/w/main"));
        assert_eq!(s.work_dir, None);
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/w/main")));
        assert_eq!(s.working_dir(), Some(Path::new("/w/main")));
    }

    #[test]
    fn a_first_hook_cwd_keeps_the_work_dir() {
        let mut s = session(SessionKey::Human { uid: 1 });
        s.work_dir = Some("/w/wt".into());
        s.set_cwd(Path::new("/w/main"));
        assert_eq!(s.cwd.as_deref(), Some(Path::new("/w/main")));
        assert_eq!(s.working_dir(), Some(Path::new("/w/wt")));
        s.set_cwd(Path::new("/w/other"));
        assert_eq!(s.working_dir(), Some(Path::new("/w/other")));
    }

    /// A session as the version before `cwd` and `work_dir` wrote it.
    const OLD_SESSION: &str = r#"{
        "key": {"Human": {"uid": 1}},
        "session_id": "user:1",
        "label": "user:1",
        "kind": "Human",
        "anchor": null,
        "activity": {"Active": {"since": 1}},
        "hold_until": null,
        "last_command_at": 1
    }"#;

    #[test]
    fn session_without_dirs_still_reads_and_writes_none() -> TestResult {
        let read: Session = serde_json::from_str(OLD_SESSION)?;
        assert_eq!(read.cwd, None);
        assert_eq!(read.work_dir, None);
        assert_eq!(read.working_dir(), None);
        let json = serde_json::to_value(&read)?;
        for field in ["cwd", "work_dir"] {
            assert!(
                json.get(field).is_none(),
                "{field} is not written when None"
            );
        }
        Ok(())
    }

    #[test]
    fn session_without_called_up_reads_as_false_and_the_flag_round_trips() -> TestResult {
        let read: Session = serde_json::from_str(OLD_SESSION)?;
        assert!(!read.called_up);
        let mut set = session(SessionKey::Id(SessionId("a".into())));
        set.called_up = true;
        let back: Session = serde_json::from_value(serde_json::to_value(&set)?)?;
        assert!(back.called_up);
        Ok(())
    }

    #[test]
    fn dirs_round_trip() -> TestResult {
        let mut set = session(SessionKey::Human { uid: 1 });
        set.start_in(Path::new("/w/main"));
        set.work_dir = Some("/w/wt".into());
        let read: Session = serde_json::from_value(serde_json::to_value(&set)?)?;
        assert_eq!(read, set);
        assert_eq!(read.working_dir(), Some(Path::new("/w/wt")));
        Ok(())
    }

    #[test]
    fn mark_idle_keeps_the_earlier_idle_start() {
        let mut s = agent();
        s.mark_idle(m(3));
        s.mark_idle(m(9));
        assert_eq!(s.activity, Activity::Idle { since: m(3) });
        assert_eq!(s.last_command_at, m(0));
    }

    #[test]
    fn default_policy_matches_the_documented_limits() {
        let p = policy();
        assert_eq!(p.idle_park, Duration::from_mins(30));
        assert_eq!(p.anchorless_ttl, Duration::from_mins(30));
        assert_eq!(p.human_idle_expiry, Duration::from_hours(12));
        assert_eq!(p.hold_max, Duration::from_secs(3600));
    }

    #[test]
    fn anchorless_session_is_released_exactly_at_the_ttl() {
        let s = anchorless();
        assert_eq!(live(&s, AnchorStatus::Alive, m(29)), Liveness::Live);
        assert_eq!(live(&s, AnchorStatus::Alive, m(30)), Liveness::Released);
    }

    #[test]
    fn hold_error_names_the_maximum_in_minutes() {
        let err = HoldError::TooLong {
            max: Duration::from_secs(3600),
        };
        assert_eq!(err.to_string(), "hold is limited to 60 minutes");
    }
}
