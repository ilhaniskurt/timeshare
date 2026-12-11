//! `up`, `restart` and the supervisor, against real `python3 -m http.server` processes.

mod support;

use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;
use support::detached::{Detached, Mode, Seen};
use support::{alive, try_wait_for, wait_for};
use tempfile::TempDir;
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::telemetry::TelemetryStore;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::dev_run::{DevRunEnd, DevRunRecord, DevRunStep};
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::instance::Instance;
use timeshare_domain::session::SessionKey;
use timeshare_domain::telemetry::Tally;
use timeshare_domain::time::Timestamp;
use timeshare_infra::{JsonDevRunStore, JsonTelemetryStore};

const CONFIG: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

const WAIT: Duration = Duration::from_secs(20);
/// Longer than a readiness timeout (30 s) plus the wait of `up` (5 s).
const RUN_WAIT: Duration = Duration::from_secs(60);

/// A state dir, a git repo with the config, and a port range of its own (see
/// [`Detached`]; dropping it force-stops every service with an instance and checks that no server is left).
struct World {
    inner: Detached,
}

impl std::ops::Deref for World {
    type Target = Detached;

    fn deref(&self) -> &Detached {
        &self.inner
    }
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        Self::with_config(CONFIG)
    }

    #[track_caller]
    fn with_config(config: &str) -> TestResult<Self> {
        Ok(Self {
            inner: Detached::new(config, &["http.server"])?,
        })
    }

    /// The binary as agent `session`, with a clean environment. It runs detached (see
    /// `support::detached`), so that a `claude` process above the test run is not its
    /// anchor.
    fn cmd(&self, session: &str, args: &[&str], out: &Path) -> Command {
        let mut cmd = self.inner.command(Mode::Plain, args, out);
        cmd.env("TIMESHARE_SESSION", session);
        cmd
    }

    /// Runs the command as a human and waits for it.
    #[track_caller]
    fn run_human(&self, args: &[&str]) -> TestResult<Output> {
        Ok(self
            .try_run_human(args)
            .ok_or_else(|| format!("{args:?} did not finish"))?)
    }

    /// `None` when the launcher failed or the command did not finish in time.
    fn try_run_human(&self, args: &[&str]) -> Option<Output> {
        self.inner.try_run(None, args)
    }

    /// Writes the record of an unstarted dev run of the default profile in `cwd`.
    #[track_caller]
    fn put_dev_run(&self, id: &str, cwd: &Path) -> TestResult<DevRunRecord> {
        let root = fs::canonicalize(cwd)?;
        let project = ProjectId::derive("demo", &fs::canonicalize(root.join(".git"))?);
        let record = DevRunRecord {
            checkout: root.clone(),
            cwd: root,
            requested: vec![ServiceName("api".into())],
            ..testing::dev_run(id, &project.0, Timestamp(1))
        };
        JsonDevRunStore::new(self.state.path().to_path_buf()).put(&record)?;
        Ok(record)
    }

    #[track_caller]
    fn dev_run(&self, run: &DevRunRecord) -> TestResult<DevRunRecord> {
        Ok(JsonDevRunStore::new(self.state.path().to_path_buf())
            .get(&run.project, &run.id)?
            .ok_or("the dev run has no record")?)
    }

    #[track_caller]
    fn run(&self, session: &str, args: &[&str]) -> TestResult<Output> {
        Ok(self
            .try_run(session, args)
            .ok_or_else(|| format!("{args:?} did not finish"))?)
    }

    /// `None` when the launcher failed or the command did not finish in time. It does
    /// not panic, so that `Drop` can use it.
    fn try_run(&self, session: &str, args: &[&str]) -> Option<Output> {
        let dir = self.start(session, args)?;
        finish(&dir)
    }

    /// Starts the command and returns at once; [`finish`] waits for it.
    fn start(&self, session: &str, args: &[&str]) -> Option<TempDir> {
        let dir = TempDir::new_in(self.home.path()).ok()?;
        let launched = self.cmd(session, args, dir.path()).status().ok()?;
        launched.success().then_some(dir)
    }

    /// Runs and expects exit 0; returns stdout.
    #[track_caller]
    fn ok(&self, session: &str, args: &[&str]) -> TestResult<String> {
        let out = self.run(session, args)?;
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    #[track_caller]
    fn api(&self) -> TestResult<Instance> {
        let mut all = self.instances()?;
        assert_eq!(all.len(), 1, "{all:?}");
        Ok(all.remove(0))
    }

    #[track_caller]
    fn ls_state(&self) -> TestResult<String> {
        let out = self.ok("sess-ab12", &["--json", "ls"])?;
        let v: Value = serde_json::from_str(&out)?;
        Ok(v["data"]["instances"][0]["state"]
            .as_str()
            .unwrap_or("none")
            .to_owned())
    }

    /// Pids of the python servers of this test.
    fn servers(&self) -> Vec<u32> {
        self.inner.servers().iter().map(Seen::pid).collect()
    }
}

/// The output of a command that [`World::start`] started. `None` when it does not finish
/// in time.
fn finish(dir: &TempDir) -> Option<Output> {
    support::detached::finish(dir.path(), RUN_WAIT)
}

fn wait_until(f: impl FnMut() -> bool) -> bool {
    wait_for(WAIT, f)
}

#[track_caller]
fn try_wait_until(f: impl FnMut() -> TestResult<bool>) -> TestResult<bool> {
    try_wait_for(WAIT, f)
}

/// Whether a GET / on the port gets an HTTP answer.
fn answers(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    if s.set_read_timeout(Some(Duration::from_secs(2))).is_err()
        || s.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 12];
    s.read_exact(&mut buf).is_ok() && buf.starts_with(b"HTTP/1.")
}

/// The child of `inst` as the store recorded it.
#[track_caller]
fn recorded_child(inst: &Instance) -> TestResult<Seen> {
    Ok(Seen::from_identity(
        inst.child.clone().ok_or("a child is recorded")?,
    ))
}

#[track_caller]
fn child_pid(inst: &Instance) -> TestResult<u32> {
    Ok(inst.child.as_ref().ok_or("a child is recorded")?.pid)
}

#[track_caller]
fn repo_path(world: &World) -> TestResult<PathBuf> {
    Ok(fs::canonicalize(world.repo.path())?)
}

/// Rewrites every envelope of `files` as a timeshare of state schema 1 wrote it.
#[track_caller]
fn make_schema_1(files: &[PathBuf]) -> TestResult {
    for file in files {
        let text = fs::read_to_string(file)?;
        assert!(
            text.contains("{\"schema\":2,"),
            "{}: {text}",
            file.display()
        );
        fs::write(file, text.replace("{\"schema\":2,", "{\"schema\":1,"))?;
    }
    Ok(())
}

#[test]
fn up_works_on_a_state_dir_that_timeshare_of_schema_1_left_without_instances() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    world.ok("sess-ab12", &["stop", "api"])?;
    assert!(
        try_wait_until(|| Ok(world.instances()?.is_empty()))?,
        "the instance file is deleted"
    );
    // What is left: `seq`, `sessions/` and `events.jsonl`.
    let root = world.state.path();
    let mut files = vec![root.join("seq"), root.join("events.jsonl")];
    for entry in fs::read_dir(root.join("sessions"))? {
        files.push(entry?.path());
    }
    make_schema_1(&files)?;

    world.ok("sess-ab12", &["up", "api"])?;

    assert!(!world.api()?.state.is_stopped());
    let seq: Value = serde_json::from_slice(&fs::read(root.join("seq"))?)?;
    assert_eq!(seq["schema"], timeshare_infra::STATE_SCHEMA);
    Ok(())
}

#[test]
fn stop_of_a_running_instance_of_schema_1_writes_nothing_and_signals_its_supervisor() -> TestResult
{
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    let path = world
        .state
        .path()
        .join(format!("instances/{}.json", api.id.0));
    let current = fs::read_to_string(&path)?;
    make_schema_1(std::slice::from_ref(&path))?;
    let older = fs::read_to_string(&path)?;

    // Its supervisor may be of schema 1 and could not read a request or a record of ours, so
    // `stop` writes none and sends SIGTERM to the proven supervisor. A supervisor of schema 1
    // then stops and deletes its record; this test has no such binary, and the supervisor of
    // this binary cannot rewrite the record, so the instance runs on.
    let out = world.run("sess-ab12", &["stop", "api"])?;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        fs::read_to_string(&path)?,
        older,
        "the record stays as it was"
    );
    assert!(!world.state.path().join("requests").exists());
    // The cleanup of `World` stops the instance with this binary.
    fs::write(&path, current)?;
    Ok(())
}

#[test]
fn up_starts_ready_and_ls_shows_it() -> TestResult {
    let world = World::new()?;
    let out = world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    assert_eq!(
        out,
        format!(
            "api  http://localhost:{}  ready  started · holders: you\n",
            api.port
        )
    );
    assert!((world.ports.first..=world.ports.last).contains(&api.port));
    assert!(answers(api.port));
    assert_eq!(api.key.checkout, repo_path(&world)?);

    let ls: Value = serde_json::from_str(&world.ok("sess-ab12", &["--json", "ls"])?)?;
    let line = &ls["data"]["instances"][0];
    assert_eq!(line["state"], "ready");
    assert_eq!(line["port"], api.port);
    assert_eq!(line["holders"][0]["you"], true);
    Ok(())
}

#[test]
fn second_session_joins_same_port() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api", "--note", "editing map SSE"])?;
    let port = world.api()?.port;
    let pid = child_pid(&world.api()?)?;

    let out = world.ok("sess-cd34", &["up", "api"])?;
    assert_eq!(
        out,
        format!(
            "api  http://localhost:{port}  ready  joined · holders: you, s-ab12 \"editing map SSE\"\n"
        )
    );
    let api = world.api()?;
    assert_eq!(api.port, port);
    assert_eq!(child_pid(&api)?, pid, "the same process serves both");
    assert_eq!(api.holders.len(), 2);
    Ok(())
}

#[test]
fn leave_releases_one_holder_and_keeps_the_instance() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    world.ok("sess-cd34", &["up", "api"])?;
    let api = world.api()?;
    let pid = child_pid(&api)?;

    let out = world.ok("sess-cd34", &["leave", "api"])?;
    assert_eq!(out, format!("left {}\n", api.id.0));
    let api = world.api()?;
    assert_eq!(api.holders.len(), 1);
    assert!(alive(pid), "the other holder keeps the process");

    let out = world.ok("sess-cd34", &["leave", "--all"])?;
    assert_eq!(out, "nothing to leave\n");
    Ok(())
}

#[test]
fn restart_keeps_port() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let before = world.api()?;

    let out = world.ok("sess-ab12", &["restart", "api"])?;
    let after = world.api()?;
    assert_eq!(
        out,
        format!(
            "api  http://localhost:{}  ready  restarted · holders: you\n",
            before.port
        )
    );
    assert_eq!(after.port, before.port);
    assert_ne!(child_pid(&after)?, child_pid(&before)?);
    assert!(!alive(child_pid(&before)?), "the old child is gone");
    assert!(answers(after.port));
    Ok(())
}

#[test]
fn stop_last_holder_stops_process_group() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    let pid = child_pid(&api)?;
    let supervisor = api
        .supervisor
        .as_ref()
        .ok_or("no supervisor is recorded")?
        .pid;

    let out = world.ok("sess-ab12", &["stop", "api"])?;
    assert_eq!(out, format!("stopping {}\n", api.id.0));
    assert!(
        try_wait_until(|| Ok(world.instances()?.is_empty()))?,
        "the instance file is deleted"
    );
    assert!(wait_until(|| !alive(pid)), "the child is gone");
    assert!(wait_until(|| !alive(supervisor)), "the supervisor exits");
    assert_eq!(world.servers(), Vec::<u32>::new());
    Ok(())
}

#[test]
fn stop_records_the_child_usage() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let supervisor = world
        .api()?
        .supervisor
        .as_ref()
        .ok_or("no supervisor is recorded")?
        .pid;

    world.ok("sess-ab12", &["stop", "api"])?;
    assert!(wait_until(|| !alive(supervisor)), "the supervisor exits");

    let store = JsonTelemetryStore::new(world.state.path().join("telemetry"));
    let mut all = Tally::default();
    for period in store.load(None)? {
        all.merge(&period.tallies.global);
    }
    assert_eq!(all.get("stop.requested"), 1, "{all:?}");
    assert!(all.counters.contains_key("cpu.total_ms"), "{all:?}");
    let peak = all.histograms.get("stop.peak_rss_mb").map(|h| h.count);
    assert_eq!(peak, Some(1), "{all:?}");
    Ok(())
}

#[test]
fn crash_is_reported_and_next_up_restarts_in_place() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let before = world.api()?;
    assert!(recorded_child(&before)?.signal("KILL", false)?);
    assert!(
        try_wait_until(|| Ok(world.ls_state()? == "crashed"))?,
        "ls shows crashed"
    );

    let out = world.ok("sess-ab12", &["up", "api"])?;
    assert_eq!(
        out,
        format!(
            "api  http://localhost:{}  ready  restarted · holders: you\n",
            before.port
        )
    );
    let after = world.api()?;
    assert_eq!(after.port, before.port);
    assert_eq!(after.id, before.id);
    assert!(answers(after.port));
    Ok(())
}

#[test]
fn supervisor_survives_cli_exit() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    let supervisor = api
        .supervisor
        .as_ref()
        .ok_or("no supervisor is recorded")?
        .pid;

    // Several holder checks and a whole linger time pass after `up` exited.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(alive(supervisor));
    assert!(alive(child_pid(&api)?));
    // What `Drop` relies on to find a server that is left.
    assert_eq!(world.servers(), vec![child_pid(&api)?]);
    assert!(answers(api.port));
    assert_eq!(world.ls_state()?, "ready");
    Ok(())
}

#[test]
fn early_sigusr1_does_not_kill_the_supervisor() -> TestResult {
    let world = World::new()?;
    let up = world
        .start("sess-ab12", &["up", "api"])
        .ok_or("up starts")?;
    // Signal the supervisor as soon as `up` records it, before it can be ready.
    let mut supervisor = None;
    assert!(try_wait_for(RUN_WAIT, || {
        supervisor = world.instances()?.iter().find_map(|i| i.supervisor.clone());
        Ok(supervisor.is_some())
    })?);
    let seen = Seen::from_identity(supervisor.ok_or("no supervisor is recorded")?);
    assert!(seen.signal("USR1", false)?);
    let supervisor = seen.pid();

    let out = finish(&up).ok_or("up finishes")?;
    assert_eq!(
        out.status.code(),
        Some(0),
        "supervisor alive: {}\n{}",
        alive(supervisor),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(alive(supervisor));
    assert_eq!(world.ls_state()?, "ready");
    // The spawner blocks SIGUSR1 for the first moments of the supervisor. The block must
    // end, and the service must not inherit it.
    for pid in [supervisor, child_pid(&world.api()?)?] {
        assert_eq!(blocked_signals(pid)? & SIGUSR1_BIT, 0, "pid {pid}");
    }
    Ok(())
}

/// SIGUSR1 (signal 10) in a `/proc/<pid>/status` signal mask.
const SIGUSR1_BIT: u64 = 1 << 9;

/// The blocked signals (`SigBlk`) of the main thread of `pid`.
#[track_caller]
fn blocked_signals(pid: u32) -> TestResult<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let mask = status
        .lines()
        .find_map(|l| l.strip_prefix("SigBlk:"))
        .ok_or_else(|| format!("no SigBlk in {status}"))?;
    Ok(u64::from_str_radix(mask.trim(), 16)?)
}

#[test]
fn sigterm_to_supervisor_stops_the_instance() -> TestResult {
    let world = World::new()?;
    world.ok("sess-ab12", &["up", "api"])?;
    let api = world.api()?;
    let seen = Seen::from_identity(api.supervisor.clone().ok_or("no supervisor is recorded")?);
    let supervisor = seen.pid();

    assert!(seen.signal("TERM", false)?);
    assert!(try_wait_until(|| Ok(world.instances()?.is_empty()))?);
    assert!(try_wait_until(|| Ok(!alive(child_pid(&api)?)))?);
    assert!(wait_until(|| !alive(supervisor)));
    Ok(())
}

#[test]
fn shim_guard_variable_does_not_reach_the_supervisor_or_service() -> TestResult {
    let world = World::new()?;
    let dir = TempDir::new_in(world.home.path())?;
    let launched = world
        .cmd("sess-ab12", &["up", "api"], dir.path())
        .env("TIMESHARE_SHIM_ACTIVE", "1")
        .status()?;
    assert!(launched.success());
    assert_eq!(
        finish(&dir).ok_or("up did not finish")?.status.code(),
        Some(0)
    );

    let api = world.api()?;
    for pid in [
        api.supervisor
            .as_ref()
            .ok_or("no supervisor is recorded")?
            .pid,
        child_pid(&api)?,
    ] {
        let environ = fs::read(format!("/proc/{pid}/environ"))?;
        let has = environ
            .split(|b| *b == 0)
            .any(|var| var.starts_with(b"TIMESHARE_SHIM_ACTIVE="));
        assert!(!has, "pid {pid} inherited TIMESHARE_SHIM_ACTIVE");
    }
    Ok(())
}

/// The starter on its own: the test writes the record that `dev up` writes.
#[test]
fn dev_run_starter_runs_the_profile_and_the_human_holds_the_claim() -> TestResult {
    let world = World::new()?;
    let run = world.put_dev_run("run-1", world.repo.path())?;

    let out = world.run_human(&["__dev-up", &run.project.0, &run.id.0])?;

    assert_eq!(out.status.code(), Some(0), "{}", support::show(&out));
    let record = world.dev_run(&run)?;
    assert!(record.starter.is_some(), "{record:?}");
    assert!(
        matches!(record.end, Some((_, DevRunEnd::Succeeded))),
        "{record:?}"
    );
    assert!(
        record
            .history
            .iter()
            .any(|line| matches!(line.step, DevRunStep::Ready { .. })),
        "{record:?}"
    );
    let api = world.api()?;
    assert!(
        api.holders
            .iter()
            .any(|claim| matches!(claim.session, SessionKey::Human { .. })),
        "{:?}",
        api.holders
    );
    assert_eq!(world.ls_state()?, "ready");
    Ok(())
}

#[test]
fn dev_run_starter_in_an_agent_session_is_refused_and_leaves_the_record_alone() -> TestResult {
    let world = World::new()?;
    let run = world.put_dev_run("run-1", world.repo.path())?;
    let before = world.dev_run(&run)?;
    let dir = TempDir::new_in(world.home.path())?;
    let launched = world
        .cmd(
            "sess-ab12",
            &["__dev-up", &run.project.0, &run.id.0],
            dir.path(),
        )
        .status()?;
    assert!(launched.success());

    let out = finish(&dir).ok_or("__dev-up did not finish")?;

    assert_eq!(out.status.code(), Some(16), "{}", support::show(&out));
    assert_eq!(world.dev_run(&run)?, before);
    assert_eq!(world.instances()?.len(), 0, "no instance was started");
    Ok(())
}

#[test]
fn dev_run_starter_refuses_a_run_that_has_ended_and_leaves_the_record_alone() -> TestResult {
    let world = World::new()?;
    let mut run = world.put_dev_run("run-1", world.repo.path())?;
    run.end = Some((Timestamp(2), DevRunEnd::Cancelled));
    JsonDevRunStore::new(world.state.path().to_path_buf()).put(&run)?;

    let out = world.run_human(&["__dev-up", &run.project.0, &run.id.0])?;

    assert_eq!(out.status.code(), Some(2), "{}", support::show(&out));
    assert_eq!(world.dev_run(&run)?, run);
    assert_eq!(world.instances()?.len(), 0, "no instance was started");
    Ok(())
}

#[test]
fn dev_run_starter_without_a_config_fails_the_run_with_exit_3() -> TestResult {
    let world = World::new()?;
    let run = world.put_dev_run("run-1", world.repo.path())?;
    fs::remove_file(world.repo.path().join("timeshare.toml"))?;

    let out = world.run_human(&["__dev-up", &run.project.0, &run.id.0])?;

    assert_eq!(out.status.code(), Some(3), "{}", support::show(&out));
    let Some((_, DevRunEnd::Failed(failure))) = world.dev_run(&run)?.end else {
        return Err("the run did not fail".into());
    };
    assert_eq!(
        (failure.code.as_str(), failure.exit_code),
        ("config_error", 3)
    );
    assert!(failure.message.contains("timeshare.toml"), "{failure:?}");
    Ok(())
}

const VARIANT_CONFIG: &str = r#"
[variants.testdb]
linger = "1s"

[variants.testdb.services.api.env]
DB_NAME = "testdb"
"#;

/// The environment of process `pid`, as `KEY=value` entries.
#[track_caller]
fn environment(pid: u32) -> TestResult<Vec<String>> {
    let raw = fs::read(format!("/proc/{pid}/environ"))?;
    Ok(raw
        .split(|b| *b == 0)
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect())
}

#[test]
fn up_with_a_variant_runs_beside_the_default_instance_and_ls_shows_it() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;
    let json = |args: &[&str]| -> TestResult<Value> {
        Ok(serde_json::from_str(&world.ok("sess-ab12", args)?)?)
    };

    let default = json(&["--json", "up", "api"])?;
    let variant = json(&["--json", "up", "api", "--variant", "testdb"])?;

    let (default, variant) = (
        &default["data"]["services"][0],
        &variant["data"]["services"][0],
    );
    assert_eq!(default["action"], "started");
    assert_eq!(
        variant["action"], "started",
        "it never joins the default one"
    );
    assert!(default["variant"].is_null(), "{default}");
    assert_eq!(variant["variant"], "testdb");
    assert_ne!(default["instance"], variant["instance"]);
    assert_ne!(default["port"], variant["port"]);
    assert!(
        variant["instance"]
            .as_str()
            .is_some_and(|id| id.ends_with(".0.testdb")),
        "{variant}"
    );

    let mut all = world.instances()?;
    all.sort_by_key(|i| i.key.variant.clone());
    let [plain, in_testdb] = all.as_slice() else {
        return Err(format!("two instances expected: {all:?}").into());
    };
    assert!(!environment(child_pid(plain)?)?.contains(&"DB_NAME=testdb".to_owned()));
    assert!(environment(child_pid(in_testdb)?)?.contains(&"DB_NAME=testdb".to_owned()));

    let listed = json(&["--json", "ls"])?;
    let rows = listed["data"]["instances"].as_array().ok_or("no rows")?;
    assert_eq!(rows.len(), 2, "{listed}");
    assert!(rows.iter().any(|r| r["variant"].is_null()), "{listed}");
    assert!(rows.iter().any(|r| r["variant"] == "testdb"), "{listed}");
    let text = world.ok("sess-ab12", &["ls"])?;
    assert_eq!(text.matches("variant testdb").count(), 1, "{text}");

    let again = json(&["--json", "up", "api", "--variant", "testdb"])?;
    assert_eq!(again["data"]["services"][0]["action"], "joined");
    assert_eq!(
        again["data"]["services"][0]["instance"],
        variant["instance"]
    );

    world.ok("sess-ab12", &["leave", "--all"])?;
    assert!(
        try_wait_until(|| Ok(world.instances()?.is_empty()))?,
        "both instances linger out"
    );
    Ok(())
}

#[test]
fn a_bad_or_unknown_variant_is_a_usage_error_and_starts_nothing() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;

    let bad = world.run("sess-ab12", &["up", "api", "--variant", "a/b"])?;
    assert_eq!(bad.status.code(), Some(2), "{bad:?}");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("variant name"));

    let unknown = world.run("sess-ab12", &["up", "api", "--variant", "nope"])?;
    assert_eq!(unknown.status.code(), Some(2), "{unknown:?}");
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("testdb"));

    assert_eq!(world.instances()?, Vec::new());
    Ok(())
}

#[test]
fn up_no_deps_without_a_name_is_a_usage_error() -> TestResult {
    let world = World::new()?;

    let out = world.run("sess-ab12", &["up", "--no-deps"])?;

    assert_eq!(out.status.code(), Some(2), "{}", support::show(&out));
    let shown = support::show(&out);
    assert!(
        shown.contains("--no-deps needs the name of a service"),
        "{shown}"
    );
    assert!(!shown.contains("unexpected argument"), "{shown}");
    assert_eq!(world.instances()?, Vec::new());
    Ok(())
}

#[test]
fn up_start_order_for_an_unknown_service_is_a_usage_error() -> TestResult {
    let world = World::new()?;

    for (value, message) in [
        ("nope=1", "which is not a service of this run"),
        ("api", "a --start-order value is SERVICE=N"),
    ] {
        let out = world.run("sess-ab12", &["up", "api", "--start-order", value])?;
        let shown = support::show(&out);
        assert_eq!(out.status.code(), Some(2), "{shown}");
        assert!(shown.contains("--start-order"), "{shown}");
        assert!(shown.contains(message), "{shown}");
        assert!(!shown.contains("unexpected argument"), "{shown}");
    }
    assert_eq!(world.instances()?, Vec::new());
    Ok(())
}

const SECRET: &str = "s3cret-value";

/// A world whose instances started by an agent linger for one second, so that `leave --all`
/// ends them.
#[track_caller]
fn world_with_short_linger() -> TestResult<World> {
    let world = World::new()?;
    let dir = world.home.path().join(".config/timeshare");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("config.toml"),
        "[defaults]\nagent_linger = \"1s\"\n",
    )?;
    Ok(world)
}

/// Leaves every claim of `sess-ab12` and waits until the instances linger out.
#[track_caller]
fn leave_and_wait(world: &World) -> TestResult {
    world.ok("sess-ab12", &["leave", "--all"])?;
    assert!(
        try_wait_until(|| Ok(world.instances()?.is_empty()))?,
        "the instances linger out"
    );
    Ok(())
}

#[test]
fn an_adhoc_variant_runs_with_the_env_and_no_text_shows_its_value() -> TestResult {
    let world = world_with_short_linger()?;
    let env = format!("LoadTest__Enabled={SECRET}");
    let json = |args: &[&str]| -> TestResult<Value> {
        Ok(serde_json::from_str(&world.ok("sess-ab12", args)?)?)
    };

    let started = json(&["--json", "up", "api", "--variant", "load", "--env", &env])?;

    let api = &started["data"]["services"][0];
    assert_eq!(api["action"], "started");
    assert_eq!(api["variant"], "load");
    let [inst] = world
        .instances()?
        .try_into()
        .map_err(|_| "one instance expected")?;
    assert!(environment(child_pid(&inst)?)?.contains(&env));
    assert_eq!(
        inst.env_overrides
            .get("LoadTest__Enabled")
            .map(String::as_str),
        Some(SECRET)
    );

    let same = json(&["--json", "up", "api", "--variant", "load", "--env", &env])?;
    assert_eq!(same["data"]["services"][0]["action"], "joined");
    let none = json(&["--json", "up", "api", "--variant", "load"])?;
    assert_eq!(none["data"]["services"][0]["action"], "joined");

    for args in [
        &["--json", "ls"][..],
        &["ls"],
        &["ls", "--context"],
        &["--json", "ls", "--all-projects"],
    ] {
        let out = world.ok("sess-ab12", args)?;
        assert!(out.contains("load"), "{args:?}: {out}");
        assert!(!out.contains(SECRET), "{args:?}: {out}");
    }
    let listed = json(&["--json", "ls"])?;
    assert!(
        listed["data"]["instances"][0]
            .get("env_overrides")
            .is_none(),
        "{listed}"
    );
    leave_and_wait(&world)
}

#[test]
fn other_env_values_for_a_running_variant_are_a_mismatch_that_starts_nothing() -> TestResult {
    let world = world_with_short_linger()?;
    world.ok(
        "sess-ab12",
        &["up", "api", "--variant", "load", "--env", "A=1"],
    )?;
    let before = world.instances()?;

    let other = format!("A={SECRET}");
    let out = world.run(
        "sess-cd34",
        &["--json", "up", "api", "--variant", "load", "--env", &other],
    )?;

    assert_eq!(out.status.code(), Some(10), "{}", support::show(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let env: Value = serde_json::from_str(&text)?;
    assert_eq!(env["code"], "mismatch");
    assert_eq!(
        env["error"]["message"],
        "variant load of api runs with other --env values"
    );
    assert_eq!(
        env["error"]["hint_commands"],
        serde_json::json!([
            "timeshare stop api --variant load",
            "timeshare up api --variant <other-name> --env …"
        ])
    );
    assert!(!text.contains(SECRET), "{text}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains(SECRET));
    assert_eq!(world.instances()?, before);
    leave_and_wait(&world)
}

/// The stored instance of `api` in `variant` (`None` is the default instance).
#[track_caller]
fn api_in(world: &World, variant: Option<&str>) -> TestResult<Instance> {
    world
        .instances()?
        .into_iter()
        .find(|i| i.key.variant.as_ref().map(|v| v.0.as_str()) == variant)
        .ok_or_else(|| format!("no instance in variant {variant:?}").into())
}

fn note_of(inst: &Instance) -> Option<&str> {
    inst.holders
        .first()
        .and_then(|c| c.note.as_ref())
        .map(timeshare_domain::claim::Note::as_str)
}

#[test]
fn restart_logs_note_and_leave_take_a_variant_and_stop_takes_it_too() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;
    let json = |args: &[&str]| -> TestResult<Value> {
        Ok(serde_json::from_str(&world.ok("sess-ab12", args)?)?)
    };
    world.ok("sess-ab12", &["up", "api"])?;
    world.ok("sess-ab12", &["up", "api", "--variant", "testdb"])?;
    let default_before = api_in(&world, None)?;
    let variant_before = api_in(&world, Some("testdb"))?;

    let restarted = json(&["--json", "restart", "api", "--variant", "testdb"])?;

    let service = &restarted["data"];
    assert_eq!(service["action"], "restarted", "{restarted}");
    assert_eq!(service["variant"], "testdb", "{restarted}");
    assert!(
        service["instance"]
            .as_str()
            .is_some_and(|id| id.ends_with(".0.testdb")),
        "{restarted}"
    );
    assert_ne!(
        api_in(&world, Some("testdb"))?.child,
        variant_before.child,
        "the variant instance got a new child"
    );
    assert_eq!(
        api_in(&world, None)?.child,
        default_before.child,
        "the default instance was not restarted"
    );

    let log = json(&["--json", "logs", "api", "--variant", "testdb"])?;
    assert!(log["data"]["lines"].is_array(), "{log}");

    world.ok(
        "sess-ab12",
        &["note", "api", "--variant", "testdb", "on testdb"],
    )?;
    assert_eq!(note_of(&api_in(&world, Some("testdb"))?), Some("on testdb"));
    assert_eq!(note_of(&api_in(&world, None)?), None);

    let left = json(&["--json", "leave", "api", "--variant", "testdb"])?;
    let left = left["data"]["left"].as_array().ok_or("no left list")?;
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(
        left[0].as_str().is_some_and(|id| id.ends_with(".0.testdb")),
        "{left:?}"
    );
    assert_eq!(api_in(&world, Some("testdb"))?.holders, []);
    assert_eq!(api_in(&world, None)?.holders.len(), 1);

    // The variant instance has no holder left: the stop asks its supervisor to stop it.
    let stopped = json(&["--json", "stop", "api", "--variant", "testdb"])?;
    assert!(
        stopped["data"]["stopped"][0]
            .as_str()
            .is_some_and(|id| id.ends_with(".0.testdb")),
        "{stopped}"
    );
    assert!(
        try_wait_until(|| Ok(api_in(&world, Some("testdb")).is_err()))?,
        "the variant instance is gone"
    );
    assert_eq!(api_in(&world, None)?.holders.len(), 1);
    leave_and_wait(&world)
}

#[test]
fn a_variant_that_no_instance_has_is_not_found_and_a_bad_one_is_a_usage_error() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;
    world.ok("sess-ab12", &["up", "api"])?;
    let before = world.instances()?;

    for args in [
        &["restart", "api", "--variant", "testdb"][..],
        &["logs", "api", "--variant", "testdb"],
        &["stop", "api", "--variant", "testdb"],
    ] {
        let out = world.run("sess-ab12", args)?;
        assert_eq!(
            out.status.code(),
            Some(17),
            "{args:?}: {}",
            support::show(&out)
        );
    }
    // Nothing of the service is held in that variant: leave has nothing to do.
    let left = world.ok(
        "sess-ab12",
        &["--json", "leave", "api", "--variant", "testdb"],
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&left)?["data"]["left"],
        serde_json::json!([])
    );

    for args in [
        &["stop", "api", "--variant", "a/b"][..],
        &["restart", "api", "--variant", "a/b"],
        &["logs", "api", "--variant", "a/b"],
        &["leave", "api", "--variant", "a/b"],
        &["note", "api", "--variant", "a/b", "text"],
        &["stop", "--linger", "--variant", "testdb"],
        &["stop", "--every", "--variant", "testdb"],
        &["leave", "--all", "--variant", "testdb"],
    ] {
        let out = world.run("sess-ab12", args)?;
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            support::show(&out)
        );
    }
    assert_eq!(
        world.instances()?,
        before,
        "no command touched the instance"
    );
    leave_and_wait(&world)
}

#[test]
fn the_stop_command_of_the_env_mismatch_hint_stops_the_variant_instance() -> TestResult {
    let world = world_with_short_linger()?;
    world.ok(
        "sess-ab12",
        &["up", "api", "--variant", "load", "--env", "A=1"],
    )?;
    let default = world.ok("sess-ab12", &["up", "api"])?;
    drop(default);
    let out = world.run(
        "sess-cd34",
        &["--json", "up", "api", "--variant", "load", "--env", "A=2"],
    )?;
    assert_eq!(out.status.code(), Some(10), "{}", support::show(&out));
    let env: Value = serde_json::from_slice(&out.stdout)?;
    let hint = env["error"]["hint_commands"][0]
        .as_str()
        .ok_or("no hint command")?;
    let words: Vec<&str> = hint.split_whitespace().collect();
    assert_eq!(&words[..1], ["timeshare"], "{hint}");

    let stopped = world.run("sess-ab12", &words[1..])?;

    assert_eq!(
        stopped.status.code(),
        Some(0),
        "{}",
        support::show(&stopped)
    );
    assert!(
        try_wait_until(|| Ok(api_in(&world, Some("load")).is_err()))?,
        "the hint command stopped the variant instance"
    );
    assert_eq!(world.instances()?.len(), 1, "the default instance runs on");
    leave_and_wait(&world)
}

#[test]
fn a_bad_env_is_a_usage_error_that_does_not_repeat_the_value() -> TestResult {
    let world = World::new()?;
    let cases: [(&[&str], &str); 3] = [
        (&["up", "api", "--env", "A=s3cret-value"], "--variant"),
        (
            &[
                "up",
                "api",
                "--variant",
                "v",
                "--env",
                "NOEQUALS-s3cret-value",
            ],
            "KEY=VALUE",
        ),
        (
            &["up", "api", "--variant", "v", "--env", "1A=s3cret-value"],
            "KEY=VALUE",
        ),
    ];
    for (args, wants) in cases {
        let out = world.run("sess-ab12", args)?;
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            support::show(&out)
        );
        let shown = support::show(&out);
        assert!(shown.contains(wants), "{shown}");
        assert!(!shown.contains("s3cret"), "{shown}");
    }
    assert_eq!(world.instances()?, Vec::new());
    Ok(())
}

#[test]
fn up_help_says_env_is_stored_in_the_state_directory_and_not_for_secrets() -> TestResult {
    let world = World::new()?;

    let out = world.run("sess-ab12", &["up", "--help"])?;

    let help = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(help.contains("--env <KEY=VALUE>"), "{help}");
    assert!(help.contains("state directory"), "{help}");
    assert!(help.contains("not for secrets"), "{help}");
    Ok(())
}

/// The `[services.NAME]` table of a service whose `cmd` appends `start NAME <unix-ms>` to
/// `file`, waits (`pause` is a shell command), then either becomes ready (appends `ready NAME <unix-ms>`
/// and serves HTTP) or, when `fails`, exits 1.
fn ordered_service(name: &str, file: &Path, order: u16, pause: &str, fails: bool) -> String {
    let stamp = |word: &str| {
        format!(
            r#"echo "{word} {name} $(date +%s%3N)" >> {}"#,
            file.display()
        )
    };
    let end = if fails {
        "exit 1".to_owned()
    } else {
        format!(
            r#"{}; exec python3 -I -m http.server "$1" --bind 127.0.0.1"#,
            stamp("ready")
        )
    };
    let script = format!("{}; {pause}; {end}", stamp("start"));
    format!(
        "\n[services.{name}]\nruntime = \"command\"\ncmd = [\"sh\", \"-c\", '{script}', \"http.server\", \"{{port}}\"]\nready = {{ http = \"/\" }}\nstart_order = {order}\nlinger = \"1s\"\n"
    )
}

/// The words of the lines of `file`: `(start | ready, service)`, in file order.
#[track_caller]
fn order_lines(file: &Path) -> TestResult<Vec<(String, String)>> {
    let mut lines = Vec::new();
    for line in fs::read_to_string(file)?.lines() {
        let mut words = line.split(' ');
        let (Some(kind), Some(service), Some(at)) = (words.next(), words.next(), words.next())
        else {
            return Err(format!("a bad line: {line}").into());
        };
        at.parse::<u64>()?;
        lines.push((kind.to_owned(), service.to_owned()));
    }
    Ok(lines)
}

#[track_caller]
fn position(lines: &[(String, String)], kind: &str, service: &str) -> TestResult<usize> {
    Ok(lines
        .iter()
        .position(|(k, s)| k == kind && s == service)
        .ok_or_else(|| format!("no `{kind} {service}` line in {lines:?}"))?)
}

/// The pause of a service: `sleep` for `Some(seconds)`, else wait until the file `go` of
/// `dir` exists.
fn pause_of(delay: Option<u32>, dir: &Path) -> String {
    match delay {
        Some(seconds) => format!("sleep {seconds}"),
        None => format!(
            "until [ -e {} ]; do sleep 0.1; done",
            dir.join("go").display()
        ),
    }
}

/// A world with `api` (order 1) and `worker` (order 2) that write their lines to the file
/// that is returned next to the dir that holds it (and holds the `go` file).
#[track_caller]
fn ordered_world(delay: Option<u32>, api_fails: bool) -> TestResult<(TempDir, PathBuf, World)> {
    let dir = TempDir::new()?;
    let file = dir.path().join("order");
    let pause = pause_of(delay, dir.path());
    let config = format!(
        "name = \"demo\"\n{}{}",
        ordered_service("api", &file, 1, &pause, api_fails),
        ordered_service("worker", &file, 2, &pause, false)
    );
    let world = World::with_config(&config)?;
    Ok((dir, file, world))
}

#[track_caller]
fn json_ls(world: &World) -> TestResult<Value> {
    Ok(serde_json::from_str(
        &world.ok("sess-ab12", &["--json", "ls"])?,
    )?)
}

/// The `ls --json` line of `service`, when it has an instance.
fn line_of(ls: &Value, service: &str) -> Option<Value> {
    ls["data"]["instances"]
        .as_array()?
        .iter()
        .find(|i| i["service"] == service)
        .cloned()
}

#[test]
fn the_second_service_starts_after_the_first_is_ready() -> TestResult {
    let (_dir, file, world) = ordered_world(Some(2), false)?;

    world.ok("sess-ab12", &["up", "api", "worker"])?;

    let lines = order_lines(&file)?;
    assert!(
        position(&lines, "ready", "api")? < position(&lines, "start", "worker")?,
        "{lines:?}"
    );
    let ls = json_ls(&world)?;
    for service in ["api", "worker"] {
        let line = line_of(&ls, service).ok_or("an instance")?;
        assert_eq!(line["state"], "ready", "{ls}");
        assert!(line.get("waiting_for").is_none(), "{ls}");
    }
    Ok(())
}

#[test]
fn a_second_up_waits_for_the_first() -> TestResult {
    let (dir, file, world) = ordered_world(None, false)?;
    let first = world
        .start("sess-ab12", &["up", "api"])
        .ok_or("the first up did not start")?;
    assert!(
        wait_until(|| !world.stored().is_empty()),
        "the api instance is committed"
    );

    let second = world
        .start("sess-cd34", &["up", "worker"])
        .ok_or("the second up did not start")?;

    let mut waiting = None;
    assert!(
        try_wait_until(|| {
            let ls = json_ls(&world)?;
            waiting = line_of(&ls, "worker");
            Ok(waiting.is_some())
        })?,
        "worker has an instance"
    );
    let waiting = waiting.ok_or("a worker line")?;
    assert_eq!(waiting["waiting_for"], serde_json::json!(["api"]));
    assert_eq!(waiting["state"], "starting");
    // The api waits for this file, so worker was held for as long as the test wished.
    fs::write(dir.path().join("go"), "")?;
    for started in [&first, &second] {
        let out = finish(started).ok_or("an up did not finish")?;
        assert_eq!(out.status.code(), Some(0), "{}", support::show(&out));
    }

    let lines = order_lines(&file)?;
    assert!(
        position(&lines, "ready", "api")? < position(&lines, "start", "worker")?,
        "{lines:?}"
    );
    assert_eq!(
        line_of(&json_ls(&world)?, "worker").ok_or("a worker line")?["state"],
        "ready"
    );
    Ok(())
}

#[test]
fn a_failed_first_service_does_not_block_the_second() -> TestResult {
    let (_dir, file, world) = ordered_world(Some(1), true)?;

    let out = world.run("sess-ab12", &["up", "api", "worker"])?;

    assert_eq!(out.status.code(), Some(14), "{}", support::show(&out));
    let lines = order_lines(&file)?;
    position(&lines, "start", "worker")?;
    position(&lines, "ready", "worker")?;
    assert!(
        !lines.iter().any(|(k, s)| k == "ready" && s == "api"),
        "{lines:?}"
    );
    let log = world.ok("sess-ab12", &["logs", "worker"])?;
    assert!(
        log.contains("started after api failed to become ready"),
        "{log}"
    );
    Ok(())
}

#[test]
fn no_deps_starts_alone_with_the_null_address() -> TestResult {
    let config = format!(
        "{CONFIG}\n[services.web]\nruntime = \"command\"\ncmd = [\"sh\", \"-c\", 'echo \"api=$2\"; exec python3 -I -m http.server \"$1\" --bind 127.0.0.1', \"http.server\", \"{{port}}\", \"{{services.api.url}}\"]\ndepends_on = [\"api\"]\nready = {{ http = \"/\" }}\nlinger = \"1s\"\n"
    );
    let world = World::with_config(&config)?;

    world.ok("sess-ab12", &["up", "web", "--no-deps"])?;

    let log = world.ok("sess-ab12", &["logs", "web"])?;
    assert!(log.contains("api=http://localhost:1"), "{log}");
    let ls = json_ls(&world)?;
    assert!(line_of(&ls, "api").is_none(), "{ls}");
    let web = line_of(&ls, "web").ok_or("a web line")?;
    assert_eq!(web["without"], serde_json::json!(["api"]));
    Ok(())
}
