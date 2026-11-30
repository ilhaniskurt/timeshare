//! `up`, `restart` and the supervisor, against real `python3 -m http.server` processes.

mod support;

use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::time::Duration;
use support::{alive, try_wait_for, wait_for};
use tempfile::TempDir;
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::store::StateStore;
use timeshare_app::ports::telemetry::TelemetryStore;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::dev_run::{DevRunEnd, DevRunRecord, DevRunStep};
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::instance::Instance;
use timeshare_domain::session::SessionKey;
use timeshare_domain::telemetry::Tally;
use timeshare_domain::time::Timestamp;
use timeshare_infra::{JsonDevRunStore, JsonStateStore, JsonTelemetryStore};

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

/// `python3 -c DETACH <dir> <argv…>`: forks, and the parent exits at once. The child
/// waits until it is re-parented, runs argv with stdout and stderr in `<dir>`, then
/// writes the exit code to `<dir>/code`. A test run under Claude Code would otherwise
/// give every call the same anchor (the `claude` ancestor), so that two sessions would
/// be one.
const DETACH: &str = r#"
import os, subprocess, sys, time
d, argv = sys.argv[1], sys.argv[2:]
parent = os.getpid()
if os.fork():
    os._exit(0)
while os.getppid() == parent:
    time.sleep(0.005)
with open(d + "/stdout", "wb") as o, open(d + "/stderr", "wb") as e:
    rc = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=o, stderr=e).returncode
with open(d + "/code.tmp", "w") as c:
    c.write(str(rc))
os.rename(d + "/code.tmp", d + "/code")
"#;

/// A state dir, a git repo with the config, and a port range of its own. Dropping it
/// force-stops `api`, waits for the instance file to go, and checks that no python
/// server of this test is left (also when the test panicked).
struct World {
    state: TempDir,
    repo: TempDir,
    home: TempDir,
    ports: support::PortRange,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        let test = std::thread::current().name().unwrap_or("main").to_owned();
        Ok(Self {
            state: TempDir::new()?,
            repo: support::git_repo(|repo| Ok(fs::write(repo.join("timeshare.toml"), CONFIG)?))?,
            home: TempDir::new()?,
            ports: support::port_range(&test)?,
        })
    }

    /// The binary as agent `session`, with a clean environment. It runs detached (see
    /// [`DETACH`]), so that a `claude` process above the test run is not its anchor.
    fn cmd(&self, session: &str, args: &[&str], out: &Path) -> Command {
        let mut cmd = self.launcher(args, out);
        cmd.env("TIMESHARE_SESSION", session);
        cmd
    }

    /// [`World::cmd`] for a caller without a session: a human, because [`DETACH`] also
    /// takes the command out from under any `claude` ancestor.
    fn launcher(&self, args: &[&str], out: &Path) -> Command {
        let mut cmd = support::launch(
            "python3",
            self.home.path(),
            self.state.path(),
            self.repo.path(),
            &support::host_path(),
        );
        cmd.args(["-I", "-c", DETACH])
            .arg(out)
            .arg(support::BIN)
            .args(args)
            .env(
                "TIMESHARE_PORT_RANGE",
                format!("{}-{}", self.ports.first, self.ports.last),
            )
            .env("TIMESHARE_HOLDER_CHECK_MS", "200")
            .env("TIMESHARE_STOP_GRACE_MS", "1000");
        cmd
    }

    /// Runs the command as a human and waits for it.
    #[track_caller]
    fn run_human(&self, args: &[&str]) -> TestResult<Output> {
        Ok(self
            .try_run_human(args)
            .ok_or_else(|| format!("{args:?} did not finish"))?)
    }

    /// `None` when the launcher failed or the command did not finish in time. It does
    /// not panic, so that `Drop` can use it.
    fn try_run_human(&self, args: &[&str]) -> Option<Output> {
        let dir = TempDir::new_in(self.home.path()).ok()?;
        let launched = self.launcher(args, dir.path()).status().ok()?;
        finish(&dir).filter(|_| launched.success())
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
    fn instances(&self) -> TestResult<Vec<Instance>> {
        Ok(JsonStateStore::new(self.state.path().to_path_buf()).instances()?)
    }

    /// The instances, or none when the store cannot be read: `Drop` must not panic.
    fn stored(&self) -> Vec<Instance> {
        JsonStateStore::new(self.state.path().to_path_buf())
            .instances()
            .unwrap_or_default()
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

    /// Pids of the python servers of this test: on a port of its range, and with its
    /// state dir in the environment.
    fn servers(&self) -> Vec<u32> {
        let marker = format!("TIMESHARE_STATE_DIR={}", self.state.path().display());
        let mut found = Vec::new();
        let Ok(proc) = fs::read_dir("/proc") else {
            return found;
        };
        for entry in proc.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(raw) = fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            let argv: Vec<String> = raw
                .split(|b| *b == 0)
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            let ours = argv.iter().any(|a| a == "http.server")
                && argv.iter().any(|a| {
                    a.parse::<u16>()
                        .is_ok_and(|p| (self.ports.first..=self.ports.last).contains(&p))
                });
            let ours = ours
                && fs::read(entry.path().join("environ"))
                    .is_ok_and(|env| env.split(|b| *b == 0).any(|v| v == marker.as_bytes()));
            if ours && alive(pid) {
                found.push(pid);
            }
        }
        found
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let supervisors: Vec<u32> = self
            .stored()
            .iter()
            .filter_map(|i| i.supervisor.as_ref().map(|s| s.pid))
            .collect();
        let held_by_human = self.stored().iter().any(|i| {
            i.holders
                .iter()
                .any(|c| matches!(c.session, SessionKey::Human { .. }))
        });
        if held_by_human {
            // An agent cannot stop an instance that a human holds.
            let _ = self.try_run_human(&["dev", "down", "--all"]);
        }
        let _ = self.try_run("sess-ab12", &["stop", "api", "--force"]);
        let gone = wait_until(|| self.stored().is_empty());
        let servers = wait_for_servers_to_end(self);
        // Never leak processes, whatever the assertions say.
        for pid in servers.iter().chain(&supervisors).filter(|p| alive(**p)) {
            if let Err(e) = Command::new("kill").args(["-9", &pid.to_string()]).status() {
                eprintln!("kill -9 {pid}: {e}");
            }
        }
        if !std::thread::panicking() {
            assert!(gone, "the instance file is still there");
            assert!(servers.is_empty(), "python servers left: {servers:?}");
        }
    }
}

fn wait_for_servers_to_end(world: &World) -> Vec<u32> {
    wait_until(|| world.servers().is_empty());
    world.servers()
}

/// The output of a command that [`World::start`] started. `None` when it does not finish
/// in time.
fn finish(dir: &TempDir) -> Option<Output> {
    let code = dir.path().join("code");
    if !wait_for(RUN_WAIT, || code.exists()) {
        return None;
    }
    let code: i32 = fs::read_to_string(code).ok()?.trim().parse().ok()?;
    Some(Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: fs::read(dir.path().join("stdout")).ok()?,
        stderr: fs::read(dir.path().join("stderr")).ok()?,
    })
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

#[track_caller]
fn child_pid(inst: &Instance) -> TestResult<u32> {
    Ok(inst.child.as_ref().ok_or("a child is recorded")?.pid)
}

#[track_caller]
fn repo_path(world: &World) -> TestResult<PathBuf> {
    Ok(fs::canonicalize(world.repo.path())?)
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
    let killed = Command::new("kill")
        .args(["-9", &child_pid(&before)?.to_string()])
        .status()?;
    assert!(killed.success());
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
        supervisor = world
            .instances()?
            .iter()
            .find_map(|i| i.supervisor.as_ref().map(|s| s.pid));
        Ok(supervisor.is_some())
    })?);
    let supervisor = supervisor.ok_or("no supervisor is recorded")?;
    let sent = Command::new("kill")
        .args(["-USR1", &supervisor.to_string()])
        .status()?;
    assert!(sent.success());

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
    let supervisor = api
        .supervisor
        .as_ref()
        .ok_or("no supervisor is recorded")?
        .pid;

    let sent = Command::new("kill")
        .args(["-TERM", &supervisor.to_string()])
        .status()?;
    assert!(sent.success());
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

/// `dev up` is not there yet: the test writes the record that it will write.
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
