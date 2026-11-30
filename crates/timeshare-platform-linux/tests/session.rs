//! The session resolver against the real process chain and an in-memory store.
//!
//! Each test passes its own `EnvSnapshot`, so the environment of the test run (which may
//! itself be inside a Claude Code session) never leaks in.

mod common;

use common::KillOnDrop;
use std::process::Command;
use std::sync::Arc;
use timeshare_app::ports::process::ProcessIdentityProbe;
use timeshare_app::ports::session::{
    CallerHint, CallerMode, EnvSnapshot, IdSourceKind, SessionResolver,
};
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, MemStore, TestResult};
use timeshare_app::usecases::claims_view::anchor_status;
use timeshare_domain::ids::SessionId;
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{AnchorStatus, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;
use timeshare_platform_linux::identity::LinuxIdentityProbe;
use timeshare_platform_linux::session::LinuxSessionResolver;

#[cfg_attr(
    not(debug_assertions),
    allow(
        dead_code,
        reason = "only the `cfg(debug_assertions)` tests use it; a release build compiles them out"
    )
)]
const TEST_ACCEPT: (&str, &str) = ("TIMESHARE_TEST_ACCEPT_CLAUDE_PID", "1");

#[track_caller]
fn sleep() -> TestResult<KillOnDrop> {
    Ok(KillOnDrop(Command::new("sleep").arg("30").spawn()?))
}

#[track_caller]
fn dead_pid() -> TestResult<u32> {
    let mut c = Command::new("true").spawn()?;
    let pid = c.id();
    c.wait()?;
    Ok(pid)
}

#[track_caller]
fn identity_of(child: &KillOnDrop) -> TestResult<ProcessIdentity> {
    Ok(LinuxIdentityProbe::new()
        .current(child.0.id())
        .ok_or("identity of the live sleep")?)
}

fn env(pairs: &[(&str, &str)]) -> EnvSnapshot {
    pairs.iter().copied().collect()
}

fn resolver(env: EnvSnapshot, store: Arc<MemStore>, mode: CallerMode) -> LinuxSessionResolver {
    LinuxSessionResolver::new(env, store, Arc::new(LinuxIdentityProbe::new()), mode)
}

fn no_hint() -> CallerHint {
    CallerHint::default()
}

/// The pids above this test process, nearest first.
#[track_caller]
fn ancestors() -> TestResult<Vec<u32>> {
    let mut out = Vec::new();
    let mut pid = std::process::id();
    while pid > 1 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
        let close = stat.rfind(')').ok_or("the stat line has a comm")?;
        let after = stat.get(close + 1..).ok_or("fields after the comm")?;
        pid = after
            .split_whitespace()
            .nth(1)
            .ok_or("the ppid field")?
            .parse()?;
        out.push(pid);
    }
    Ok(out)
}

/// A walk result: no anchor (no `claude` above the test run), or an ancestor that is not
/// `rejected`.
#[track_caller]
fn assert_walk_anchor(anchor: Option<&ProcessIdentity>, rejected: u32) -> TestResult {
    if let Some(a) = anchor {
        assert_ne!(a.pid, rejected);
        assert!(ancestors()?.contains(&a.pid), "{} is an ancestor", a.pid);
    }
    Ok(())
}

fn session_at(anchor: &ProcessIdentity, id: &str) -> Session {
    let key = SessionKey::Anchor {
        pid: anchor.pid,
        start_ticks: anchor.start_ticks,
        boot_id: anchor.boot_id.clone(),
    };
    Session {
        session_id: SessionId(id.into()),
        label: "reg".into(),
        anchor: Some(anchor.clone()),
        ..testing::session(key, Timestamp(0))
    }
}

#[test]
fn flag_beats_hook_beats_env() -> TestResult {
    let store = Arc::new(MemStore::default());
    let full = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "env-claude"),
        ("TIMESHARE_SESSION", "env-timeshare"),
    ]);
    let r = resolver(full, Arc::clone(&store), CallerMode::Hook);
    let both = CallerHint {
        explicit_session: Some("flag".into()),
        hook_session: Some("hook".into()),
        label: None,
    };
    let c = r.resolve(&both)?;
    assert_eq!(
        (c.session_id.0.as_str(), c.source),
        ("flag", IdSourceKind::Flag)
    );
    assert_eq!(c.kind, HolderKind::Agent);

    let hook = CallerHint {
        hook_session: Some("hook".into()),
        ..no_hint()
    };
    let c = r.resolve(&hook)?;
    assert_eq!(
        (c.session_id.0.as_str(), c.source),
        ("hook", IdSourceKind::HookStdin)
    );

    let c = r.resolve(&no_hint())?;
    assert_eq!(
        (c.session_id.0.as_str(), c.source),
        ("env-claude", IdSourceKind::EnvClaudeSessionId)
    );

    let only_ts = env(&[("CLAUDECODE", "1"), ("TIMESHARE_SESSION", "env-timeshare")]);
    let c = resolver(only_ts, store, CallerMode::Cli).resolve(&no_hint())?;
    assert_eq!(
        (c.session_id.0.as_str(), c.source),
        ("env-timeshare", IdSourceKind::EnvTimeshareSession)
    );
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn claude_pid_anchor_used_when_alive() -> TestResult {
    let s = sleep()?;
    let pid = s.0.id().to_string();
    let e = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "abcd1234"),
        ("CLAUDE_PID", &pid),
        TEST_ACCEPT,
    ]);
    let c = resolver(e, Arc::new(MemStore::default()), CallerMode::Hook).resolve(&no_hint())?;
    let anchor = c.anchor.ok_or("anchor")?;
    assert_eq!(anchor, identity_of(&s)?);
    assert_eq!(c.label, "s-abcd");
    Ok(())
}

#[test]
fn dead_claude_pid_falls_back_to_walk() -> TestResult {
    let dead = dead_pid()?;
    let e = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "x"),
        ("CLAUDE_PID", &dead.to_string()),
        TEST_ACCEPT,
    ]);
    let c = resolver(e, Arc::new(MemStore::default()), CallerMode::Hook).resolve(&no_hint())?;
    assert_walk_anchor(c.anchor.as_ref(), dead)?;
    Ok(())
}

#[test]
fn non_ancestor_claude_pid_rejected_in_production_mode() -> TestResult {
    let s = sleep()?;
    let e = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "x"),
        ("CLAUDE_PID", &s.0.id().to_string()),
    ]);
    for mode in [CallerMode::Cli, CallerMode::Hook] {
        let c = resolver(e.clone(), Arc::new(MemStore::default()), mode).resolve(&no_hint())?;
        assert_walk_anchor(c.anchor.as_ref(), s.0.id())?;
    }
    Ok(())
}

#[test]
fn mcp_ignores_claude_pid() -> TestResult {
    let s = sleep()?;
    let e = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "x"),
        ("CLAUDE_PID", &s.0.id().to_string()),
        TEST_ACCEPT,
    ]);
    let c = resolver(e, Arc::new(MemStore::default()), CallerMode::Mcp).resolve(&no_hint())?;
    assert_walk_anchor(c.anchor.as_ref(), s.0.id())?;
    Ok(())
}

#[cfg(not(debug_assertions))]
#[test]
fn release_build_ignores_the_test_opt_in() -> TestResult {
    let s = sleep()?;
    let e = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "x"),
        ("CLAUDE_PID", &s.0.id().to_string()),
        TEST_ACCEPT,
    ]);
    let c = resolver(e, Arc::new(MemStore::default()), CallerMode::Hook).resolve(&no_hint())?;
    assert_walk_anchor(c.anchor.as_ref(), s.0.id())?;
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn anchor_registry_supplies_session_id() -> TestResult {
    let s = sleep()?;
    let anchor = identity_of(&s)?;
    let store = Arc::new(MemStore::default());
    store.put_session(&session_at(&anchor, "from-registry"))?;
    let e = env(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_PID", &s.0.id().to_string()),
        TEST_ACCEPT,
    ]);
    let c = resolver(e, store, CallerMode::Hook).resolve(&no_hint())?;
    assert_eq!(c.session_id.0, "from-registry");
    assert_eq!(c.source, IdSourceKind::AnchorRegistry);
    assert_eq!(c.anchor, Some(anchor));
    assert_eq!(c.kind, HolderKind::Agent);
    Ok(())
}

#[test]
fn mcp_prefers_anchor_registry_session_id() -> TestResult {
    let store = Arc::new(MemStore::default());
    let e = env(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "stale-env")]);
    let r = resolver(e, Arc::clone(&store), CallerMode::Mcp);
    let first = r.resolve(&no_hint())?;
    assert_eq!(first.source, IdSourceKind::EnvClaudeSessionId);
    let Some(anchor) = first.anchor else {
        // No claude above this test run: the order is covered by the unit tests.
        return Ok(());
    };

    store.put_session(&session_at(&anchor, "after-clear"))?;
    let c = r.resolve(&no_hint())?;
    assert_eq!(c.session_id.0, "after-clear");
    assert_eq!(c.source, IdSourceKind::AnchorRegistry);

    // Hook and Bash callers keep this order: the env id comes first.
    let e = env(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "stale-env")]);
    let hook = resolver(e, store, CallerMode::Hook).resolve(&no_hint())?;
    assert_eq!(hook.source, IdSourceKind::EnvClaudeSessionId);
    Ok(())
}

#[test]
fn human_when_no_agent_markers() -> TestResult {
    let c =
        resolver(env(&[]), Arc::new(MemStore::default()), CallerMode::Cli).resolve(&no_hint())?;
    assert_eq!(c.kind, HolderKind::Human);
    assert_eq!(c.source, IdSourceKind::Human);
    let uid = nix::unistd::getuid().as_raw();
    let rest = c
        .session_id
        .0
        .strip_prefix(&format!("user:{uid}:"))
        .ok_or_else(|| format!("{:?}", c.session_id))?;
    assert!(
        !rest.is_empty() && !rest.starts_with("/dev/") && !rest.contains(':'),
        "{rest:?}"
    );
    assert_eq!(c.label, format!("you@{rest}"));
    assert_eq!(c.key(), SessionKey::Human { uid });

    let labelled = CallerHint {
        label: Some("ilhan".into()),
        ..no_hint()
    };
    let c =
        resolver(env(&[]), Arc::new(MemStore::default()), CallerMode::Cli).resolve(&labelled)?;
    assert_eq!(c.label, "ilhan");
    Ok(())
}

#[test]
fn anchor_status_follows_the_probe() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = sleep()?;
    let live = identity_of(&s)?;
    let mut session = session_at(&live, "x");
    assert_eq!(anchor_status(&probe, &session), AnchorStatus::Alive);

    session.anchor = Some(ProcessIdentity {
        start_ticks: live.start_ticks + 1,
        ..live.clone()
    });
    assert_eq!(anchor_status(&probe, &session), AnchorStatus::Dead);

    session.anchor = Some(ProcessIdentity {
        pid: dead_pid()?,
        ..live
    });
    assert_eq!(anchor_status(&probe, &session), AnchorStatus::Dead);

    session.anchor = None;
    assert_eq!(anchor_status(&probe, &session), AnchorStatus::Unknown);
    Ok(())
}

#[test]
fn agent_session_detected_from_either_claude_variable() {
    let detected = |pairs: &[(&str, &str)]| {
        resolver(env(pairs), Arc::new(MemStore::default()), CallerMode::Cli)
            .agent_session_detected()
    };
    assert!(!detected(&[]));
    assert!(!detected(&[("CLAUDECODE", ""), ("TIMESHARE_SESSION", "x")]));
    assert!(detected(&[("CLAUDECODE", "1")]));
    assert!(detected(&[("CLAUDE_CODE_SESSION_ID", "abc")]));
}
