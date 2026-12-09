//! Test support shared by every crate. Feature `testing`.

use crate::dev_run::{DevRunId, DevRunRecord};
use crate::fingerprint::{Fingerprint, ReloadMode};
use crate::ids::{Generation, InstanceKey, ProjectId, ServiceName, SessionId};
use crate::instance::{Instance, InstanceState, VariantOrigin, local_url};
use crate::session::{Activity, HolderKind, Session, SessionKey};
use crate::time::Timestamp;
use std::collections::BTreeMap;
use std::fmt;
use std::panic::Location;
use std::path::PathBuf;
use std::time::Duration;

/// Why a test failed, with the place of the `?` that returned it.
pub struct TestError {
    message: String,
    at: &'static Location<'static>,
}

// `TestError` has no `Display`: with one, this impl would overlap `From<T> for T`.
impl<E: fmt::Display> From<E> for TestError {
    #[track_caller]
    fn from(error: E) -> Self {
        Self {
            message: error.to_string(),
            at: Location::caller(),
        }
    }
}

impl fmt::Debug for TestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\n  at {}", self.message, self.at)
    }
}

/// What a test and a test helper return.
pub type TestResult<T = ()> = Result<T, TestError>;

/// The error of `result`; a test error when it is `Ok`.
#[track_caller]
pub fn expect_err<T: fmt::Debug, E>(result: Result<T, E>) -> TestResult<E> {
    match result {
        Ok(value) => Err(format!("expected an error, got Ok({value:?})").into()),
        Err(error) => Ok(error),
    }
}

/// A Ready, watching instance on port 20000 that started at `now`: no processes, no
/// holders, no capabilities. It is primary unless its key has a variant. A test overrides the fields it asserts with struct update
/// syntax.
pub fn instance(key: InstanceKey, now: Timestamp) -> Instance {
    let is_primary = key.variant.is_none();
    Instance {
        id: key.id(),
        key,
        generation: Generation("gen-0".into()),
        state: InstanceState::Ready,
        port: 20000,
        scheme: "http".into(),
        url: local_url("http", 20000),
        branch: None,
        worktree: false,
        is_primary,
        head_at_start: None,
        dirty_at_start: false,
        fingerprint_at_start: Fingerprint {
            full: "fp".into(),
            groups: BTreeMap::new(),
        },
        fingerprint_at_ready: None,
        reload: ReloadMode::Watch,
        last_ready_at: None,
        readiness: None,
        log_path: PathBuf::from("/fake-logs/x.log"),
        supervisor: None,
        child: None,
        child_pgid: None,
        capabilities: BTreeMap::new(),
        holders: Vec::new(),
        started_at: now,
        linger: Duration::from_secs(600),
        linger_since: None,
        exit_code: None,
        orphan_since: None,
        config_hash: None,
        starter: None,
        starter_label: None,
        cold_ms: None,
        cold_cpu_ms: None,
        env_overrides: BTreeMap::new(),
        variant_origin: VariantOrigin::Config,
        hold: None,
        no_deps: false,
        missing_deps: Vec::new(),
    }
}

/// An anchorless session that is active since `now`. Its id and label come from `key`;
/// a `Human` key gives a human, every other key an agent.
pub fn session(key: SessionKey, now: Timestamp) -> Session {
    let (id, kind) = match &key {
        SessionKey::Id(id) => (id.0.clone(), HolderKind::Agent),
        SessionKey::Anchor { pid, .. } => (format!("anchor-{pid}"), HolderKind::Agent),
        SessionKey::Human { uid } => (format!("user:{uid}"), HolderKind::Human),
    };
    Session {
        key,
        session_id: SessionId(id.clone()),
        label: id,
        kind,
        anchor: None,
        activity: Activity::Active { since: now },
        hold_until: None,
        last_command_at: now,
        cwd: None,
        work_dir: None,
        called_up: false,
    }
}

/// An unfinished dev run `id` of `project` that was created at `now`: it asks for `web`, has
/// no starter and no history. A test overrides the fields it asserts with struct update
/// syntax.
pub fn dev_run(id: &str, project: &str, now: Timestamp) -> DevRunRecord {
    DevRunRecord {
        id: DevRunId(id.into()),
        project: ProjectId(project.into()),
        checkout: PathBuf::from("/work/app"),
        cwd: PathBuf::from("/work/app"),
        profile: "default".into(),
        requested: vec![ServiceName("web".into())],
        label: "up".into(),
        created_at: now,
        starter: None,
        history: Vec::new(),
        end: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expect_err_gives_the_error() -> TestResult {
        let error = expect_err("x".parse::<u8>())?;
        assert_eq!(error.to_string(), "invalid digit found in string");
        Ok(())
    }

    #[test]
    fn an_ok_is_a_test_error_at_the_call_site() {
        let line = line!() + 1;
        let failed = expect_err(Ok::<u8, String>(7));
        assert!(failed.is_err(), "expect_err returned Ok for an Ok input");
        let Err(error) = failed else {
            return;
        };
        let text = format!("{error:?}");
        assert!(text.starts_with("expected an error, got Ok(7)\n  at "));
        assert!(text.contains(&format!("testing.rs:{line}:")), "{text}");
    }
}
