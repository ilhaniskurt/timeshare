//! `dev up` and `dev down`, against real `python3 -m http.server` processes.
//!
//! Every command runs as a human: [`DETACH`] takes it out from under any `claude` ancestor
//! of the test run, and gives it no terminal.

mod support;

use serde_json::Value;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::time::Duration;
use support::{alive, try_wait_for, wait_for};
use tempfile::TempDir;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::TestResult;
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::session::SessionKey;
use timeshare_infra::JsonStateStore;

const FAST: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` listens 2 s after it starts.
const SLOW: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "sleep 2; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` never listens within the test.
const NEVER: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "sleep 25", "{port}"]
ready = { http = "/" }
linger = "1s"
"#;

/// `api` exits at once.
const BROKEN: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "echo boom-from-api; exit 3"]
ready = { http = "/" }
"#;

const WAIT: Duration = Duration::from_secs(20);
/// Longer than a readiness timeout (30 s) plus the wait of `up` (5 s).
const RUN_WAIT: Duration = Duration::from_secs(60);

/// `python3 -c DETACH <dir> <argv…>`: forks, and the parent exits at once. The child
/// waits until it is re-parented, runs argv with stdout and stderr in `<dir>`, then
/// writes the exit code to `<dir>/code`.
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

/// [`DETACH`] in a session of its own, whose id is written to `<dir>/group`. The wrapper
/// ignores SIGINT, so that a SIGINT to the group reaches only the command.
const DETACH_GROUP: &str = r#"
import os, signal, subprocess, sys, time
d, argv = sys.argv[1], sys.argv[2:]
parent = os.getpid()
if os.fork():
    os._exit(0)
while os.getppid() == parent:
    time.sleep(0.005)
os.setsid()
signal.signal(signal.SIGINT, signal.SIG_IGN)
with open(d + "/group", "w") as g:
    g.write(str(os.getpid()))
def default_sigint():
    signal.signal(signal.SIGINT, signal.SIG_DFL)
with open(d + "/stdout", "wb") as o, open(d + "/stderr", "wb") as e:
    rc = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=o, stderr=e,
                        preexec_fn=default_sigint).returncode
with open(d + "/code.tmp", "w") as c:
    c.write(str(rc))
os.rename(d + "/code.tmp", d + "/code")
"#;

/// [`DETACH`] with a stdout pipe whose reading end is closed at once.
const DETACH_CLOSED_STDOUT: &str = r#"
import os, subprocess, sys, time
d, argv = sys.argv[1], sys.argv[2:]
parent = os.getpid()
if os.fork():
    os._exit(0)
while os.getppid() == parent:
    time.sleep(0.005)
with open(d + "/stderr", "wb") as e:
    p = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=e)
    p.stdout.close()
    rc = p.wait()
with open(d + "/code.tmp", "w") as c:
    c.write(str(rc))
os.rename(d + "/code.tmp", d + "/code")
"#;

/// A state dir, a git repo with the config, and a port range of its own. Dropping it
/// brings the human claims down, force-stops `api`, and checks that no python server of
/// this test is left (also when the test panicked).
struct World {
    state: TempDir,
    repo: TempDir,
    home: TempDir,
    ports: support::PortRange,
}

/// A command that [`World::start`] started.
struct Started {
    dir: TempDir,
}

impl Started {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn stdout(&self) -> String {
        fs::read_to_string(self.dir.path().join("stdout")).unwrap_or_default()
    }

    fn done(&self) -> bool {
        self.dir.path().join("code").exists()
    }

    #[track_caller]
    fn finish(&self) -> TestResult<Output> {
        Ok(finish(&self.dir).ok_or("the command did not finish")?)
    }
}

impl World {
    #[track_caller]
    fn new(config: &str) -> TestResult<Self> {
        let test = std::thread::current().name().unwrap_or("main").to_owned();
        Ok(Self {
            state: TempDir::new()?,
            repo: support::git_repo(|repo| Ok(fs::write(repo.join("timeshare.toml"), config)?))?,
            home: TempDir::new()?,
            ports: support::port_range(&test)?,
        })
    }

    fn command(&self, script: &str, args: &[&str], out: &Path) -> Command {
        let mut cmd = support::launch(
            "python3",
            self.home.path(),
            self.state.path(),
            self.repo.path(),
            &support::host_path(),
        );
        cmd.args(["-I", "-c", script])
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

    /// Starts `args` as a human through `script` and returns at once.
    #[track_caller]
    fn start_with(&self, script: &str, args: &[&str]) -> TestResult<Started> {
        let dir = TempDir::new_in(self.home.path())?;
        let launched = self.command(script, args, dir.path()).status()?;
        assert!(launched.success());
        Ok(Started { dir })
    }

    #[track_caller]
    fn start(&self, args: &[&str]) -> TestResult<Started> {
        self.start_with(DETACH, args)
    }

    /// Runs `args` as a human and waits for it.
    #[track_caller]
    fn run(&self, args: &[&str]) -> TestResult<Output> {
        self.start(args)?.finish()
    }

    /// `None` when the launcher failed or the command did not finish in time. It does
    /// not panic, so that `Drop` can use it.
    fn try_run(&self, session: Option<&str>, args: &[&str]) -> Option<Output> {
        let dir = TempDir::new_in(self.home.path()).ok()?;
        let mut cmd = self.command(DETACH, args, dir.path());
        if let Some(session) = session {
            cmd.env("TIMESHARE_SESSION", session);
        }
        cmd.status().ok()?.success().then_some(())?;
        finish(&dir)
    }

    /// Runs `args` as the agent session `session` and waits for it.
    #[track_caller]
    fn run_agent(&self, session: &str, args: &[&str]) -> TestResult<Output> {
        Ok(self
            .try_run(Some(session), args)
            .ok_or_else(|| format!("{args:?} did not finish"))?)
    }

    #[track_caller]
    fn instances(&self) -> TestResult<Vec<Instance>> {
        Ok(JsonStateStore::new(self.state.path().to_path_buf()).instances()?)
    }

    fn stored(&self) -> Vec<Instance> {
        JsonStateStore::new(self.state.path().to_path_buf())
            .instances()
            .unwrap_or_default()
    }

    /// Every file under the state dir, relative to it.
    fn state_files(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut todo = vec![self.state.path().to_path_buf()];
        while let Some(dir) = todo.pop() {
            let entries: Vec<PathBuf> = fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .collect();
            let (dirs, files): (Vec<PathBuf>, Vec<PathBuf>) =
                entries.into_iter().partition(|path| path.is_dir());
            todo.extend(dirs);
            found.extend(files.iter().filter_map(|path| {
                let rest = path.strip_prefix(self.state.path()).ok()?;
                Some(rest.display().to_string())
            }));
        }
        found
    }

    /// The record files of the dev runs of this test.
    fn dev_run_files(&self) -> Vec<PathBuf> {
        let projects = self.state.path().join("projects");
        let dirs: Vec<PathBuf> = fs::read_dir(projects)
            .into_iter()
            .flatten()
            .flatten()
            .map(|project| project.path().join("dev-runs"))
            .collect();
        let files = dirs
            .iter()
            .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten());
        files
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect()
    }

    /// Pids of the servers of this test: on a port of its range, and with its state dir in
    /// the environment.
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
            let ours = argv.iter().any(|a| a == "http.server" || a == "sleep 25")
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
        let _ = self.try_run(None, &["dev", "down", "--all"]);
        let _ = self.try_run(Some("sess-cleanup"), &["stop", "api", "--force"]);
        let gone = wait_for(WAIT, || self.stored().is_empty());
        wait_for(WAIT, || self.servers().is_empty());
        let servers = self.servers();
        // Never leak processes, whatever the assertions say.
        for pid in servers.iter().chain(&supervisors).filter(|p| alive(**p)) {
            if let Err(e) = Command::new("kill").args(["-9", &pid.to_string()]).status() {
                eprintln!("kill -9 {pid}: {e}");
            }
        }
        if !std::thread::panicking() {
            assert!(gone, "the instance file is still there");
            assert!(servers.is_empty(), "servers left: {servers:?}");
        }
    }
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
        stdout: fs::read(dir.path().join("stdout")).unwrap_or_default(),
        stderr: fs::read(dir.path().join("stderr")).ok()?,
    })
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[track_caller]
fn assert_code(out: &Output, code: i32) {
    assert_eq!(out.status.code(), Some(code), "{}", support::show(out));
}

#[test]
fn dev_up_refused_in_agent_session_exit_16() -> TestResult {
    let world = World::new(FAST)?;

    let out = world.run_agent("sess-ab12", &["dev", "up"])?;

    assert_code(&out, 16);
    assert!(
        text(&out.stderr).contains("timeshare up"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

#[test]
fn dev_down_refused_in_agent_session_exit_16() -> TestResult {
    let world = World::new(FAST)?;

    let out = world.run_agent("sess-ab12", &["dev", "down"])?;

    assert_code(&out, 16);
    assert!(
        text(&out.stderr).contains("timeshare leave"),
        "{}",
        support::show(&out)
    );
    assert_nothing_written(&world);
    Ok(())
}

/// A refused command leaves no instance, session, dev run or request in the state dir.
#[track_caller]
fn assert_nothing_written(world: &World) {
    let files = world.state_files();
    let written: Vec<&String> = files
        .iter()
        .filter(|f| {
            ["instances", "sessions", "dev-runs", "requests"]
                .iter()
                .any(|part| f.split('/').any(|c| c == *part))
        })
        .collect();
    assert!(written.is_empty(), "{written:?} in {files:?}");
}

#[test]
fn dev_alone_prints_help() -> TestResult {
    let world = World::new(FAST)?;
    let out = support::timeshare(
        world.home.path(),
        world.state.path(),
        world.repo.path(),
        &support::host_path(),
    )
    .arg("dev")
    .output()?;

    let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(shown.contains("Usage: timeshare dev"), "{shown}");
    assert!(shown.contains("up") && shown.contains("down"), "{shown}");
    assert_eq!(world.instances()?, Vec::<Instance>::new());
    Ok(())
}

#[test]
fn dev_up_needs_no_terminal() -> TestResult {
    let world = World::new(FAST)?;

    let out = world.run(&["dev", "up"])?;

    assert_code(&out, 0);
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with("api  started    http://localhost:"),
        "{stdout}"
    );
    let api = world.instances()?;
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].state, InstanceState::Ready);
    assert!(
        api[0]
            .holders
            .iter()
            .any(|c| matches!(c.session, SessionKey::Human { .. })),
        "{:?}",
        api[0].holders
    );
    Ok(())
}

#[test]
fn dev_up_prints_each_line_as_it_happens() -> TestResult {
    let world = World::new(SLOW)?;

    let up = world.start(&["dev", "up"])?;

    let early = wait_for(WAIT, || up.stdout().contains("started"));
    assert!(early, "no started line: {}", up.stdout());
    assert!(!up.done(), "the command ended before the service listened");
    let out = up.finish()?;
    assert_code(&out, 0);
    let stdout = text(&out.stdout);
    assert!(stdout.contains("api  ready"), "{stdout}");
    assert!(stdout.find("started") < stdout.find("ready"), "{stdout}");
    Ok(())
}

#[test]
fn dev_up_exit_code_is_the_error_of_up() -> TestResult {
    let world = World::new(BROKEN)?;

    let out = world.run(&["dev", "up"])?;

    assert_code(&out, 14);
    let stderr = text(&out.stderr);
    assert!(stderr.contains("api did not become ready"), "{stderr}");
    assert!(stderr.contains("boom-from-api"), "{stderr}");
    Ok(())
}

#[test]
fn dev_up_json_prints_one_envelope() -> TestResult {
    let world = World::new(FAST)?;

    let out = world.run(&["--json", "dev", "up"])?;

    assert_code(&out, 0);
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let env: Value = serde_json::from_str(&stdout)?;
    assert_eq!(env["ok"], true);
    let service = &env["data"]["services"][0];
    assert_eq!(service["service"], "api");
    assert!(
        service["instance"]
            .as_str()
            .is_some_and(|i| i.contains("api"))
    );
    assert!(
        service["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("http://localhost:"))
    );
    assert_eq!(service["action"], "started");
    assert!(service.get("started_by").is_some(), "{service}");
    assert_eq!(env["data"]["services"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[test]
fn dev_up_json_failure_has_the_recorded_error() -> TestResult {
    let world = World::new(BROKEN)?;

    let out = world.run(&["--json", "dev", "up"])?;

    assert_code(&out, 14);
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let env: Value = serde_json::from_str(&stdout)?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "readiness_failed");
    assert_eq!(env["exit_code"], 14);
    assert!(
        env["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("api did not become ready")),
        "{env}"
    );
    assert!(env["error"]["hint_commands"].is_array(), "{env}");
    Ok(())
}

#[test]
fn dev_up_does_not_fail_on_a_closed_stdout() -> TestResult {
    let world = World::new(FAST)?;

    let up = world.start_with(DETACH_CLOSED_STDOUT, &["dev", "up"])?;

    let out = up.finish()?;
    assert_code(&out, 0);
    assert!(
        !text(&out.stderr).contains("panicked"),
        "{}",
        support::show(&out)
    );
    Ok(())
}

#[test]
fn ctrl_c_ends_only_the_wait() -> TestResult {
    let world = World::new(SLOW)?;
    let up = world.start_with(DETACH_GROUP, &["dev", "up"])?;
    assert!(
        wait_for(WAIT, || up.stdout().contains("started")),
        "{}",
        up.stdout()
    );
    let group = fs::read_to_string(up.path().join("group"))?;

    let sent = Command::new("kill")
        .args(["-INT", "--", &format!("-{}", group.trim())])
        .status()?;

    assert!(sent.success());
    let out = up.finish()?;
    assert_ne!(out.status.code(), Some(0), "{}", support::show(&out));
    let ready = try_wait_for(WAIT, || {
        Ok(world
            .instances()?
            .iter()
            .any(|i| i.state == InstanceState::Ready))
    })?;
    assert!(ready, "the service did not become ready");
    let api = world.instances()?;
    assert!(
        api[0]
            .holders
            .iter()
            .any(|c| matches!(c.session, SessionKey::Human { .. })),
        "{:?}",
        api[0].holders
    );
    Ok(())
}

#[test]
fn dev_down_cancels_a_running_dev_up() -> TestResult {
    let world = World::new(NEVER)?;
    let up = world.start(&["dev", "up"])?;
    assert!(
        wait_for(WAIT, || up.stdout().contains("started")),
        "{}",
        up.stdout()
    );

    let down = world.run(&["dev", "down"])?;

    assert_code(&down, 0);
    let out = up.finish()?;
    assert_code(&out, 1);
    assert!(
        text(&out.stderr).contains("timeshare: cancelled"),
        "{}",
        support::show(&out)
    );
    Ok(())
}

#[test]
fn a_cancelled_dev_up_has_the_code_cancelled_in_json() -> TestResult {
    let world = World::new(NEVER)?;
    let up = world.start(&["--json", "dev", "up"])?;
    assert!(
        wait_for(WAIT, || !world.instances().unwrap_or_default().is_empty()),
        "api never started"
    );

    assert_code(&world.run(&["dev", "down"])?, 0);

    let out = up.finish()?;
    assert_code(&out, 1);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "cancelled");
    assert_eq!(env["exit_code"], 1);
    Ok(())
}

#[test]
fn a_run_that_cannot_be_followed_ends_dev_up_with_exit_1() -> TestResult {
    let world = World::new(NEVER)?;
    let up = world.start(&["dev", "up"])?;
    assert!(
        wait_for(WAIT, || up.stdout().contains("started")),
        "{}",
        up.stdout()
    );

    for record in world.dev_run_files() {
        fs::remove_file(record)?;
    }

    let out = up.finish()?;
    assert_code(&out, 1);
    let stderr = text(&out.stderr);
    assert!(stderr.starts_with("timeshare: dev run "), "{stderr}");
    assert!(stderr.contains("has no record any more"), "{stderr}");
    Ok(())
}

#[test]
fn dev_down_prints_a_line_for_each_service() -> TestResult {
    let world = World::new(FAST)?;
    assert_code(&world.run(&["dev", "up"])?, 0);

    let out = world.run(&["dev", "down"])?;

    assert_code(&out, 0);
    assert_eq!(text(&out.stdout), "api  stopped\n");
    Ok(())
}

#[test]
fn dev_down_json_keeps_its_shape() -> TestResult {
    let world = World::new(FAST)?;
    assert_code(&world.run(&["dev", "up"])?, 0);

    let out = world.run(&["--json", "dev", "down"])?;

    assert_code(&out, 0);
    let env: Value = serde_json::from_str(&text(&out.stdout))?;
    assert_eq!(env["data"]["stopped"][0]["service"], "api");
    assert!(env["data"]["kept"].is_array());
    assert!(env["data"]["warnings"].is_array());
    Ok(())
}
