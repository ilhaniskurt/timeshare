//! `up` and `restart` store the directory they ran in as the work dir of the session; an
//! `up` that failed before it reached its services does not.

mod support;

use std::fs;
use std::path::PathBuf;
use support::{Project, Session};
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::TestResult;
use timeshare_domain::session::Session as StoredSession;
use timeshare_infra::JsonStateStore;

const SERVER: &str = r#"["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]"#;

fn config(cmd: &str) -> String {
    format!(
        "name = \"demo\"\n\n[services.api]\nruntime = \"command\"\ncmd = {cmd}\nready = {{ http = \"/\" , timeout_s = 5 }}\nlinger = \"1s\"\n"
    )
}

fn store(p: &Project) -> JsonStateStore {
    JsonStateStore::new(p.state.path().to_path_buf())
}

/// The stored session, when there is one.
#[track_caller]
fn stored(p: &Project) -> TestResult<Option<StoredSession>> {
    let mut all = store(p).sessions()?;
    assert!(all.len() <= 1, "{all:?}");
    Ok(all.pop())
}

/// Forgets the work dir, so that the next command has to store it again.
#[track_caller]
fn forget_work_dir(p: &Project) -> TestResult {
    let mut session = stored(p)?.ok_or("no stored session")?;
    session.work_dir = None;
    Ok(store(p).put_session(&session)?)
}

#[track_caller]
fn work_dir(p: &Project) -> TestResult<Option<PathBuf>> {
    Ok(stored(p)?.ok_or("no stored session")?.work_dir)
}

#[test]
fn up_stores_the_cwd_as_the_work_dir() -> TestResult {
    let p = Project::git_with(&config(SERVER))?;
    let wt = p.worktree("wt")?;
    let s = Session::new("s-1")?;

    p.ok_in(&s, &wt, &["up", "api", "--here"])?;

    assert_eq!(work_dir(&p)?.as_deref(), Some(wt.as_path()));
    Ok(())
}

#[test]
fn restart_stores_the_cwd_as_the_work_dir() -> TestResult {
    let p = Project::git_with(&config(SERVER))?;
    let wt = p.worktree("wt")?;
    let s = Session::new("s-1")?;
    p.ok_in(&s, &wt, &["up", "api", "--here"])?;
    forget_work_dir(&p)?;

    p.ok_in(&s, &wt, &["restart", "api"])?;

    assert_eq!(work_dir(&p)?.as_deref(), Some(wt.as_path()));
    Ok(())
}

#[test]
fn a_readiness_failure_still_stores_the_work_dir() -> TestResult {
    let dies = r#"["python3", "-I", "-c", "import sys; sys.exit(3)"]"#;
    let p = Project::git_with(&config(dies))?;
    let wt = p.worktree("wt")?;
    let s = Session::new("s-1")?;

    let out = p.run_in(&s, &wt, &["up", "api", "--here"])?;

    assert_eq!(out.status.code(), Some(14), "{}", support::show(&out));
    assert_eq!(work_dir(&p)?.as_deref(), Some(wt.as_path()));
    Ok(())
}

#[test]
fn a_config_error_does_not_store_the_work_dir() -> TestResult {
    let p = Project::git_with(&config(SERVER))?;
    let wt = p.worktree("wt")?;
    let s = Session::new("s-1")?;
    p.ok(&s, &["up", "api"])?;
    forget_work_dir(&p)?;
    fs::write(wt.join("timeshare.toml"), "name = [")?;

    let out = p.run_in(&s, &wt, &["up", "api", "--here"])?;

    assert_eq!(out.status.code(), Some(3), "{}", support::show(&out));
    assert_eq!(work_dir(&p)?, None);
    Ok(())
}
