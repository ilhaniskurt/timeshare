//! End to end: simulated Claude Code sessions share real `command` services.
//!
//! Gated: run with `TIMESHARE_E2E=1 cargo nextest run -p timeshare-cli -E 'binary(e2e_sessions)'`.

mod support;

use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;
use support::{Project, Session, WAIT, alive, enabled, show, try_wait_for, wait_for};
use timeshare_app::testing::TestResult;
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::session::Activity;

/// A python HTTP server on `{port}`.
const SERVER: &str = r#"["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]"#;

fn config(extra: &str) -> String {
    format!(
        "name = \"demo\"\n\n[services.api]\nruntime = \"command\"\ncmd = {SERVER}\nready = {{ http = \"/\" }}\nlinger = \"2s\"\n{extra}"
    )
}

/// `api` holders in `ls --json`, as session ids.
#[track_caller]
fn holders(line: &Value) -> TestResult<Vec<String>> {
    let mut ids = Vec::new();
    for h in line["holders"]
        .as_array()
        .ok_or("holders is not an array")?
    {
        let id = h["session_id"]
            .as_str()
            .ok_or("session_id is not a string")?;
        ids.push(id.to_owned());
    }
    Ok(ids)
}

#[track_caller]
fn child_pid(p: &Project) -> TestResult<u32> {
    Ok(p.only()?.child.ok_or("a child is recorded")?.pid)
}

/// `{state_dir}` of the project of `inst`.
fn state_dir(p: &Project, inst: &Instance) -> PathBuf {
    p.state.path().join("projects").join(&inst.key.project.0)
}

#[track_caller]
fn up_action(data: &Value) -> TestResult<String> {
    let action = data["services"][0]["action"].as_str();
    Ok(action.ok_or("action is not a string")?.to_owned())
}

#[test]
fn two_sessions_share_one_instance() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    let pid = child_pid(&p)?;
    let joined = p.json_in(&b, &p.root(), &["up", "api"])?;
    assert_eq!(up_action(&joined)?, "joined");

    let api = p.only()?;
    assert_eq!(
        api.child.ok_or("no child is recorded")?.pid,
        pid,
        "one process serves both"
    );
    assert_eq!(api.holders.len(), 2);
    let ls = p.ls(&a)?;
    assert_eq!(ls.len(), 1);
    assert_eq!(holders(&ls[0])?, ["sess-a1", "sess-b2"]);
    Ok(())
}

#[test]
fn holder_crash_releases_claim() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let (a, mut b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    p.ok(&b, &["up", "api"])?;
    assert_eq!(p.only()?.holders.len(), 2);

    b.crash();
    assert!(
        try_wait_for(WAIT, || Ok(p.only()?.holders.len() == 1))?,
        "the supervisor's holder check drops the dead claim: {:?}",
        p.only()?.holders
    );
    let ls = p.ls(&a)?;
    assert_eq!(holders(&ls[0])?, ["sess-a1"]);
    assert_eq!(ls[0]["state"], "ready");
    Ok(())
}

#[test]
fn last_leave_stops_after_linger() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let a = Session::new("sess-a1")?;
    p.ok(&a, &["up", "api"])?;
    let pid = child_pid(&p)?;

    p.ok(&a, &["leave", "api"])?;
    assert!(
        try_wait_for(WAIT, || Ok(p.ls(&a)?[0]["lingering_left_ms"].is_u64()))?,
        "ls shows the linger"
    );
    assert!(alive(pid), "the instance lingers before it stops");
    assert!(
        try_wait_for(WAIT, || Ok(p.instances()?.is_empty()))?,
        "stopped"
    );
    assert!(wait_for(WAIT, || !alive(pid)));
    Ok(())
}

#[test]
fn join_during_linger_cancels_it() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    let pid = child_pid(&p)?;
    p.ok(&a, &["leave", "api"])?;
    assert!(try_wait_for(WAIT, || Ok(p.only()?.linger_since.is_some()))?);

    let joined = p.json_in(&b, &p.root(), &["up", "api"])?;
    assert_eq!(up_action(&joined)?, "joined");
    assert!(
        try_wait_for(WAIT, || Ok(p.only()?.linger_since.is_none()))?,
        "the join cancels the linger"
    );
    // Longer than the linger.
    std::thread::sleep(Duration::from_millis(3000));
    assert_eq!(child_pid(&p)?, pid);
    assert!(alive(pid));
    assert_eq!(p.ls(&b)?[0]["lingering_left_ms"], Value::Null);
    Ok(())
}

#[test]
fn concurrent_up_starts_one_instance() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let sessions = (0..8)
        .map(|n| Session::new(&format!("sess-c{n}")))
        .collect::<TestResult<Vec<Session>>>()?;
    let outs = std::thread::scope(|s| {
        let handles: Vec<_> = sessions
            .iter()
            .map(|sess| s.spawn(|| p.run(sess, &["up", "api"])))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "worker thread panicked")?)
            .collect::<TestResult<Vec<Output>>>()
    })?;
    for out in &outs {
        assert_eq!(out.status.code(), Some(0), "{}", show(out));
    }
    let api = p.only()?;
    assert_eq!(api.holders.len(), 8);
    let started = outs
        .iter()
        .filter(|o| String::from_utf8_lossy(&o.stdout).contains("started"))
        .count();
    assert_eq!(started, 1, "one up starts, the others join");
    Ok(())
}

#[test]
fn idle_session_parks_and_hook_revives() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let mut p = Project::git_with(&config(""))?;
    p.env.push(("TIMESHARE_IDLE_PARK_MS".into(), "500".into()));
    let a = Session::new("sess-a1")?;
    let root = p.root();
    p.hook(&a, "SessionStart", &root, &json!({"source": "startup"}))?;
    p.ok(&a, &["up", "api"])?;
    let pid = child_pid(&p)?;

    assert_eq!(p.hook(&a, "Stop", &root, &json!({}))?, "");
    assert!(
        try_wait_for(WAIT, || Ok(p.only()?.linger_since.is_some()))?,
        "a parked holder is not live, so the linger starts"
    );
    let out = p.hook(&a, "UserPromptSubmit", &root, &json!({"prompt": "go on"}))?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("{e}: {out}"))?;
    let context = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .ok_or("additionalContext is not a string")?;
    assert_eq!(
        context.lines().next(),
        Some("[timeshare] instance api revived")
    );
    assert!(
        try_wait_for(WAIT, || Ok(p.only()?.linger_since.is_none()))?,
        "the live holder cancels the linger"
    );
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(child_pid(&p)?, pid);
    assert!(alive(pid));
    Ok(())
}

#[test]
fn hook_session_start_then_up_then_session_end() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let a = Session::new("sess-a1")?;
    let root = p.root();
    let start = p.hook(&a, "SessionStart", &root, &json!({"source": "startup"}))?;
    assert!(
        start.contains("Services: api") && !start.contains("Shared dev servers"),
        "the intro and no instance line, as nothing runs yet: {start}"
    );
    let registered = p.sessions()?;
    assert_eq!(registered.len(), 1);
    assert_eq!(registered[0].session_id.0, "sess-a1");
    p.ok(&a, &["up", "api"])?;
    assert_eq!(
        p.sessions()?.len(),
        1,
        "the CLI uses the session the hook registered"
    );
    let ls = p.ls(&a)?;
    assert_eq!(holders(&ls[0])?, ["sess-a1"]);
    assert_eq!(
        ls[0]["holders"][0]["you"], true,
        "the hook and the CLI are one session"
    );

    // Activity through the hook keeps the same session.
    assert_eq!(p.hook(&a, "Stop", &root, &json!({}))?, "");
    assert!(matches!(p.sessions()?[0].activity, Activity::Idle { .. }));
    let out = p.hook(
        &a,
        "PostToolUse",
        &root,
        &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    )?;
    assert!(out.is_empty() || out.contains("ready"), "{out}");
    let again = p.hook(
        &a,
        "PostToolUse",
        &root,
        &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    )?;
    assert_eq!(again, "", "events are shown once");
    assert!(matches!(p.sessions()?[0].activity, Activity::Active { .. }));
    assert_eq!(p.only()?.holders.len(), 1);

    let pid = child_pid(&p)?;
    assert_eq!(
        p.hook(&a, "SessionEnd", &root, &json!({"reason": "logout"}))?,
        ""
    );
    assert!(p.only()?.holders.is_empty(), "SessionEnd drops the claim");
    assert!(
        try_wait_for(WAIT, || Ok(p.instances()?.is_empty()))?,
        "linger, then stop"
    );
    assert!(wait_for(WAIT, || !alive(pid)));
    Ok(())
}

#[test]
fn worktree_mismatch_exit_10_then_here_starts_second() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    let wt = p.worktree("feature")?;
    fs::write(wt.join("src.txt"), "two\n")?;

    let out = p.run_in(&b, &wt, &["up", "api"])?;
    assert_eq!(out.status.code(), Some(10), "{}", show(&out));
    assert_eq!(p.instances()?.len(), 1, "nothing started");

    let here = p.json_in(&b, &wt, &["up", "api", "--here"])?;
    assert_eq!(up_action(&here)?, "started");
    let all = p.instances()?;
    assert_eq!(all.len(), 2);
    assert_ne!(all[0].port, all[1].port);
    let wt_inst = all
        .iter()
        .find(|i| i.key.checkout == wt)
        .ok_or("no instance in the worktree")?;
    assert!(wt_inst.worktree && !wt_inst.is_primary);
    Ok(())
}

#[test]
fn worktree_with_other_launch_config_is_a_mismatch() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    // `timeshare.toml` is not an input, so only the launch hash can see the difference.
    let inputs = "inputs = [\"src.txt\"]\n";
    let p = Project::git_with(&config(inputs))?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    let wt = p.worktree("feature")?;
    let edited = config(&format!("{inputs}env = {{ MODE = \"feature\" }}\n"));
    fs::write(wt.join("timeshare.toml"), edited)?;

    let out = p.run_in(&b, &wt, &["up", "api"])?;
    assert_eq!(out.status.code(), Some(10), "{}", show(&out));
    assert!(show(&out).contains("config"), "{}", show(&out));
    assert_eq!(p.instances()?.len(), 1, "nothing started");

    let here = p.json_in(&b, &wt, &["up", "api", "--here"])?;
    assert_eq!(up_action(&here)?, "started");
    assert_eq!(p.instances()?.len(), 2);
    Ok(())
}

#[test]
fn shared_records_mismatch() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    let wt = p.worktree("feature")?;
    fs::write(wt.join("src.txt"), "two\n")?;

    let shared = p.json_in(&b, &wt, &["up", "api", "--shared"])?;
    let svc = &shared["services"][0];
    assert_eq!(svc["action"], "joined_despite_mismatch");
    let groups = svc["mismatch"]
        .as_array()
        .ok_or("mismatch is not an array")?
        .clone();
    assert_ne!(groups, Vec::<Value>::new());

    let api = p.only()?;
    let claim = api
        .holders
        .iter()
        .find(|c| c.mismatch.is_some())
        .ok_or("no claim records a mismatch")?;
    assert_eq!(api.holders.len(), 2);
    assert_eq!(
        json!(claim.mismatch.clone().ok_or("the claim has no mismatch")?),
        Value::Array(groups),
        "the claim records the groups"
    );
    Ok(())
}

#[test]
fn capability_primary_on_worktree_off_take_relaunches() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    // The child writes its env to {state_dir}/env-<port> before it serves.
    let cmd = r#"["sh", "-c", "env > \"$0/env-$1\" && exec python3 -I -m http.server \"$1\" --bind 127.0.0.1", "{state_dir}", "{port}"]"#;
    let toml = format!(
        "name = \"demo\"\n\n[capabilities.pay]\n\n[services.api]\nruntime = \"command\"\ncmd = {cmd}\nready = {{ http = \"/\" }}\nlinger = \"2s\"\ncapabilities = [\"pay\"]\nenv = {{ PAY = \"on\" }}\nwithout.pay = {{ env = {{ PAY = \"off\" }} }}\n"
    );
    let p = Project::git_with(&toml)?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    let wt = p.worktree("feature")?;
    // `PAY` in the env file of the child that serves `inst`.
    let pay = |inst: &Instance| -> Option<String> {
        let file = state_dir(&p, inst).join(format!("env-{}", inst.port));
        let env = fs::read_to_string(file).ok()?;
        env.lines()
            .find_map(|l| l.strip_prefix("PAY=").map(str::to_owned))
    };

    let primary = p.json_in(&a, &p.root(), &["up", "api"])?;
    assert_eq!(primary["services"][0]["capabilities"]["pay"], true);
    let here = p.json_in(&b, &wt, &["up", "api", "--here"])?;
    assert_eq!(here["services"][0]["capabilities"]["pay"], false);
    let find = |checkout: &Path| -> TestResult<Instance> {
        Ok(p.instances()?
            .into_iter()
            .find(|i| i.key.checkout == checkout)
            .ok_or("no instance in the checkout")?)
    };
    let (main_before, wt_before) = (find(&p.root())?, find(&wt)?);
    assert_eq!(pay(&main_before).as_deref(), Some("on"));
    assert_eq!(pay(&wt_before).as_deref(), Some("off"));

    let take = p.run_in(&b, &wt, &["up", "api", "--here", "--take", "pay"])?;
    assert_eq!(take.status.code(), Some(12), "{}", show(&take));
    let from = [
        "up",
        "api",
        "--here",
        "--take",
        "pay",
        "--from",
        &main_before.id.0,
    ];
    let take = p.run_in(&b, &wt, &from)?;
    assert_eq!(
        take.status.code(),
        Some(12),
        "a live other session holds it: {}",
        show(&take)
    );
    let forced = p.json_in(&b, &wt, &[&from[..], &["--force"]].concat())?;
    assert_eq!(
        forced["services"][0]["capabilities"]["pay"], true,
        "{forced}"
    );

    let (main_after, wt_after) = (find(&p.root())?, find(&wt)?);
    assert_ne!(wt_after.child, wt_before.child, "the taker is relaunched");
    assert!(
        try_wait_for(WAIT, || Ok(find(&p.root())?.child != main_before.child
            && find(&p.root())?.state == InstanceState::Ready))?,
        "the primary is relaunched without the capability: {main_after:?}"
    );
    let main_after = find(&p.root())?;
    assert!(wait_for(WAIT, || pay(&main_after).as_deref() == Some("off")));
    assert_eq!(pay(&wt_after).as_deref(), Some("on"));
    assert_eq!(main_after.port, main_before.port);
    assert_eq!(wt_after.port, wt_before.port);
    Ok(())
}

#[test]
fn max_instances_refuses_when_all_held() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config("max_instances = 1\n"))?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    p.ok(&a, &["up", "api"])?;
    let wt = p.worktree("feature")?;

    let out = p.run_in(&b, &wt, &["up", "api", "--here"])?;
    assert_eq!(out.status.code(), Some(11), "{}", show(&out));
    assert_eq!(p.instances()?.len(), 1);
    assert_eq!(p.only()?.key.checkout, p.root());
    Ok(())
}

#[test]
fn guard_hook_denies_cmd_launch() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(""))?;
    let a = Session::new("sess-a1")?;
    let root = p.root();
    let deny = |command: &str| -> TestResult<String> {
        p.hook(
            &a,
            "PreToolUse",
            &root,
            &json!({"tool_name": "Bash", "tool_input": {"command": command}}),
        )
    };
    let answer: Value =
        serde_json::from_str(&deny("python3 -I -m http.server 8000 --bind 127.0.0.1")?)?;
    let hook = &answer["hookSpecificOutput"];
    assert_eq!(hook["permissionDecision"], "deny");
    let reason = hook["permissionDecisionReason"]
        .as_str()
        .ok_or("the reason is not a string")?;
    assert!(reason.starts_with("api is a dev service"), "{reason}");
    assert!(reason.contains("`timeshare up api`"), "{reason}");
    assert_eq!(deny("python3 -I -m pytest")?, "");
    assert_eq!(p.instances()?, Vec::<Instance>::new());
    Ok(())
}

#[test]
fn config_service_removed_while_running_still_listed_and_stoppable() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = Project::git_with(&config(
        "\n[services.web]\nruntime = \"command\"\ncmd = [\"sleep\", \"300\"]\nenabled = false\n",
    ))?;
    let a = Session::new("sess-a1")?;
    p.ok(&a, &["up", "api"])?;
    let api = p.only()?;
    let pid = api.child.as_ref().ok_or("no child is recorded")?.pid;
    p.write_config(
        "name = \"demo\"\n\n[services.web]\nruntime = \"command\"\ncmd = [\"sleep\", \"300\"]\nenabled = false\n",
    )?;

    let ls = p.ls(&a)?;
    assert_eq!(ls.len(), 1, "{ls:?}");
    assert_eq!(ls[0]["service"], "api");
    assert_eq!(ls[0]["state"], "ready");

    let out = p.ok(&a, &["stop", "api"])?;
    assert_eq!(out, format!("stopping {}\n", api.id.0));
    assert!(try_wait_for(WAIT, || Ok(p.instances()?.is_empty()))?);
    assert!(wait_for(WAIT, || !alive(pid)));
    Ok(())
}

#[test]
fn stubborn_child_group_is_fully_stopped() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    // Every process ignores TERM; one escapes the group with setsid. The server makes
    // the instance ready.
    let cmd = r#"["sh", "-c", "trap '' TERM; setsid sleep 300 & sleep 300 & python3 -I -m http.server \"$0\" --bind 127.0.0.1 & wait", "{port}"]"#;
    let p = Project::git_with(&format!(
        "name = \"demo\"\n\n[services.api]\nruntime = \"command\"\ncmd = {cmd}\nready = {{ http = \"/\" }}\nlinger = \"2s\"\n"
    ))?;
    let a = Session::new("sess-a1")?;
    p.ok(&a, &["up", "api"])?;
    let api = p.only()?;
    let supervisor = api
        .supervisor
        .as_ref()
        .ok_or("no supervisor is recorded")?
        .pid;
    let descendants = p.processes();
    assert!(
        descendants.len() >= 5,
        "supervisor, sh, two sleeps and the server: {descendants:?}"
    );

    p.ok(&a, &["stop", "api"])?;
    assert!(
        wait_for(WAIT, || p.processes().is_empty()),
        "no descendant is left: {:?}",
        p.processes()
    );
    // An exiting process has no environ before it is a zombie, so `processes` can be
    // empty a moment before the supervisor has ended.
    assert!(wait_for(WAIT, || !alive(supervisor)));
    let all = p.instances()?;
    assert!(
        all.is_empty(),
        "the supervisor deletes the instance when the group is gone: {all:?}"
    );
    Ok(())
}
