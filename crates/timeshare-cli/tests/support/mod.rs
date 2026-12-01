//! What the tests of the real binary share: the clean-env launch, git repos, child guards,
//! and simulated Claude Code sessions against real processes.
//!
//! Each [`Session`] has its own `sleep` as its anchor, passed as `CLAUDE_PID` with the
//! debug-build opt-in. Without it, every simulated session would be keyed by the outer
//! `claude` process when the tests run under Claude Code.

// Each test file uses a part of this module.
#![allow(
    dead_code,
    reason = "shared by several test binaries; none uses every item"
)]

pub(crate) mod detached;
pub(crate) mod install;
pub(crate) mod pty;

use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::TestResult;
use timeshare_domain::instance::Instance;
use timeshare_domain::session::Session as StoredSession;
use timeshare_infra::JsonStateStore;

/// How long a polled condition may take.
pub(crate) const WAIT: Duration = Duration::from_secs(20);
/// Longer than the longest readiness timeout of a test config (180 s for a first
/// `dotnet` build) plus the grace of `up` (5 s).
const RUN_WAIT: Duration = Duration::from_secs(200);
const PORTS_WIDE: u16 = 20;
const SLOTS: u64 = 500;

/// The built `timeshare` binary.
pub(crate) const BIN: &str = env!("CARGO_BIN_EXE_timeshare");

/// The `PATH` of the test run.
pub(crate) fn host_path() -> OsString {
    std::env::var_os("PATH").unwrap_or_default()
}

/// `program` with a clean env that holds only `PATH` and `HOME`.
///
/// `LLVM_PROFILE_FILE` passes through: without it a coverage build writes `.profraw`
/// files into the cwd of the child, which changes a checkout fingerprint, and the
/// coverage of the run is lost.
pub(crate) fn clean_command(program: impl AsRef<OsStr>, home: &Path, path: &OsStr) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .envs(std::env::vars_os().filter(|(k, _)| k == "LLVM_PROFILE_FILE"))
        .env("PATH", path)
        .env("HOME", home);
    cmd
}

/// [`clean_command`] in `cwd`, with the config home `<home>/.config` and the state dir
/// `state`, so that no real user config or state is read.
pub(crate) fn launch(
    program: impl AsRef<OsStr>,
    home: &Path,
    state: &Path,
    cwd: &Path,
    path: &OsStr,
) -> Command {
    let mut cmd = clean_command(program, home, path);
    cmd.env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TIMESHARE_STATE_DIR", state)
        .current_dir(cwd);
    cmd
}

/// The built binary through [`launch`]. Every test starts the binary through this.
pub(crate) fn timeshare(home: &Path, state: &Path, cwd: &Path, path: &OsStr) -> Command {
    launch(BIN, home, state, cwd, path)
}

/// Runs `git args` in `dir`, without the git config of the user.
#[track_caller]
pub(crate) fn git(dir: &Path, args: &[&str]) -> TestResult {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()?;
    if !status.success() {
        return Err(format!("git {args:?}: {status}").into());
    }
    Ok(())
}

/// Commits everything in the checkout `dir` (also when nothing changed).
#[track_caller]
pub(crate) fn git_commit_all(dir: &Path, message: &str) -> TestResult {
    git(dir, &["add", "."])?;
    let identity = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let commit = [
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--allow-empty",
    ];
    git(
        dir,
        &[&identity[..], &commit[..], &["-m", message]].concat(),
    )
}

/// A new git repo on branch `main`, with the files that `fill` writes in its one commit.
#[track_caller]
pub(crate) fn git_repo(fill: impl FnOnce(&Path) -> TestResult) -> TestResult<TempDir> {
    let repo = TempDir::new()?;
    fill(repo.path())?;
    git(repo.path(), &["init", "-q", "-b", "main"])?;
    git_commit_all(repo.path(), "init")?;
    Ok(repo)
}

/// Writes an executable script: the file is written and closed under another name, then
/// renamed into place.
#[track_caller]
pub(crate) fn write_script(path: &Path, text: &str) -> TestResult {
    let tmp = path.with_extension("new");
    fs::write(&tmp, text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// A child process that is killed and reaped when this drops, whatever the test did.
pub(crate) struct KillOnDrop(pub(crate) Child);

impl KillOnDrop {
    /// A `sleep 3600` that stands in for a process (a `claude`, a supervisor).
    #[track_caller]
    pub(crate) fn sleeper() -> TestResult<Self> {
        Ok(Self(Command::new("sleep").arg("3600").spawn()?))
    }

    pub(crate) fn pid(&self) -> u32 {
        self.0.id()
    }

    /// Kills and reaps the child now.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "`Drop` calls this and cannot report an error; a kill of a child that already ended fails, and the wait still reaps it"
    )]
    pub(crate) fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.kill();
    }
}

/// True when `TIMESHARE_E2E=1`; otherwise prints why the test is skipped.
pub(crate) fn enabled() -> bool {
    let on = std::env::var("TIMESHARE_E2E").is_ok_and(|v| v == "1");
    if !on {
        println!("skipped: set TIMESHARE_E2E=1");
    }
    on
}

/// One simulated Claude Code session: its id and its anchor (a `sleep 3600`, killed on
/// drop).
pub(crate) struct Session {
    pub name: String,
    anchor: KillOnDrop,
}

impl Session {
    #[track_caller]
    pub(crate) fn new(name: &str) -> TestResult<Self> {
        Ok(Self {
            name: name.into(),
            anchor: KillOnDrop::sleeper()?,
        })
    }

    pub(crate) fn anchor_pid(&self) -> u32 {
        self.anchor.pid()
    }

    /// Kills the anchor, as when the session's `claude` process dies.
    pub(crate) fn crash(&mut self) {
        self.anchor.kill();
    }
}

/// A port range that one test holds, on this machine, until it drops this.
///
/// Two state dirs do not see each other's instances. Two tests on one port could both
/// find it free and start a server on it, and the readiness probe of one would get its
/// answer from the server of the other.
pub(crate) struct PortRange {
    pub first: u16,
    pub last: u16,
    /// The lock on the slot file; closing it ends the lock.
    _held: File,
}

/// A range of [`PORTS_WIDE`] ports in 20000-29999 that no other test holds: not in this
/// process and not in a concurrent cargo run (another worktree). Each slot has a lock
/// file in the temp dir. The search starts at a hash of the test name and the process id.
#[track_caller]
pub(crate) fn port_range(test: &str) -> TestResult<PortRange> {
    let dir = std::env::temp_dir().join("timeshare-test-ports");
    fs::create_dir_all(&dir)?;
    let mut h = DefaultHasher::new();
    (test, std::process::id()).hash(&mut h);
    let start = h.finish() % SLOTS;
    for slot in (0..SLOTS).map(|i| (start + i) % SLOTS) {
        let file = File::create(dir.join(format!("slot-{slot}.lock")))?;
        if file.try_lock().is_ok() {
            let first = 20000 + u16::try_from(slot)? * PORTS_WIDE;
            return Ok(PortRange {
                first,
                last: first + PORTS_WIDE - 1,
                _held: file,
            });
        }
    }
    Err("every port slot is held".into())
}

/// A git repo with a `timeshare.toml`, a state dir, a home and a port range of its own.
///
/// Dropping it force-stops every instance, waits for the instance files to go, and
/// SIGKILLs any process of this test that is left. Unless the test is already panicking,
/// it then asserts that nothing was left.
pub(crate) struct Project {
    pub state: TempDir,
    repo: TempDir,
    root: PathBuf,
    home: TempDir,
    trees: TempDir,
    pub ports: (u16, u16),
    _ports_held: PortRange,
    /// Extra env for every command.
    pub env: Vec<(String, String)>,
}

impl Project {
    /// A committed repo with `toml` as its config and a tracked `src.txt`. The port range
    /// comes from the name of the current test thread.
    #[track_caller]
    pub(crate) fn git_with(toml: &str) -> TestResult<Self> {
        Self::git_init(|repo| {
            fs::write(repo.join("timeshare.toml"), toml)?;
            fs::write(repo.join("src.txt"), "one\n")?;
            Ok(())
        })
    }

    /// A committed repo with a copy of the tree `src`. A `node_modules` dir becomes a
    /// symlink to the original (see [`link_node_modules`]).
    #[track_caller]
    pub(crate) fn git_from(src: &Path) -> TestResult<Self> {
        Self::git_init(|repo| copy_tree(src, repo))
    }

    /// A committed repo whose files `fill` writes.
    #[track_caller]
    fn git_init(fill: impl FnOnce(&Path) -> TestResult) -> TestResult<Self> {
        let test = std::thread::current().name().unwrap_or("main").to_owned();
        let range = port_range(&test)?;
        let repo = git_repo(fill)?;
        Ok(Self {
            state: TempDir::new()?,
            root: fs::canonicalize(repo.path())?,
            repo,
            home: TempDir::new()?,
            trees: TempDir::new()?,
            ports: (range.first, range.last),
            _ports_held: range,
            env: Vec::new(),
        })
    }

    /// The primary checkout.
    pub(crate) fn root(&self) -> PathBuf {
        self.root.clone()
    }

    /// A new linked worktree `name` on a branch of the same name.
    #[track_caller]
    pub(crate) fn worktree(&self, name: &str) -> TestResult<PathBuf> {
        let dir = self.trees.path().join(name);
        let path = dir.to_str().ok_or("the worktree path is not UTF-8")?;
        git(
            self.repo.path(),
            &["worktree", "add", "-q", "-b", name, path],
        )?;
        Ok(fs::canonicalize(dir)?)
    }

    /// Replaces the config in the primary checkout (not committed).
    #[track_caller]
    pub(crate) fn write_config(&self, toml: &str) -> TestResult {
        Ok(fs::write(self.repo.path().join("timeshare.toml"), toml)?)
    }

    /// The binary in `dir`, with a clean env; as `session` when given, else as a human.
    fn command(&self, session: Option<&Session>, dir: &Path) -> Command {
        let mut cmd = timeshare(self.home.path(), self.state.path(), dir, &host_path());
        cmd.env(
            "TIMESHARE_PORT_RANGE",
            format!("{}-{}", self.ports.0, self.ports.1),
        )
        .env("TIMESHARE_HOLDER_CHECK_MS", "200")
        .env("TIMESHARE_STOP_GRACE_MS", "1000")
        .envs(self.env.iter().map(|(k, v)| (k, v)));
        if let Some(s) = session {
            cmd.env("CLAUDE_CODE_SESSION_ID", &s.name)
                .env("CLAUDE_PID", s.anchor_pid().to_string())
                .env("CLAUDECODE", "1")
                .env("TIMESHARE_TEST_ACCEPT_CLAUDE_PID", "1");
        }
        cmd
    }

    /// Runs `args` in `dir`. `None` when it cannot start or does not finish in time; it
    /// does not panic, so that `Drop` can use it. A command that ends before it reads its
    /// stdin is not a failure.
    fn try_run(
        &self,
        session: Option<&Session>,
        dir: &Path,
        args: &[&str],
        stdin: &str,
    ) -> Option<Output> {
        // Files, not pipes: a supervisor that inherited a pipe would keep it open.
        let out = TempDir::new_in(self.home.path()).ok()?;
        let (o, e) = (out.path().join("stdout"), out.path().join("stderr"));
        let spawned = self
            .command(session, dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(File::create(&o).ok()?)
            .stderr(File::create(&e).ok()?)
            .spawn()
            .ok()?;
        // Dropped on every way out: a command that does not finish in time is killed.
        let mut child = KillOnDrop(spawned);
        let mut input = child.0.stdin.take()?;
        if let Err(e) = input.write_all(stdin.as_bytes())
            && e.kind() != ErrorKind::BrokenPipe
        {
            return None;
        }
        drop(input);
        let end = Instant::now() + RUN_WAIT;
        let status = loop {
            if let Some(status) = child.0.try_wait().ok()? {
                break status;
            }
            if Instant::now() > end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        Some(Output {
            status,
            stdout: fs::read(o).ok()?,
            stderr: fs::read(e).ok()?,
        })
    }

    /// Starts `args` as a human in the primary checkout and returns at once. Its stdout
    /// and stderr are the files `stdout` and `stderr` of the returned dir. The child is
    /// killed when it drops.
    #[track_caller]
    pub(crate) fn spawn_human(&self, args: &[&str]) -> TestResult<(KillOnDrop, TempDir)> {
        let out = TempDir::new_in(self.home.path())?;
        let child = self
            .command(None, &self.root())
            .args(args)
            .stdin(Stdio::null())
            .stdout(File::create(out.path().join("stdout"))?)
            .stderr(File::create(out.path().join("stderr"))?)
            .spawn()?;
        Ok((KillOnDrop(child), out))
    }

    /// Runs `args` as `session` in `dir`.
    #[track_caller]
    pub(crate) fn run_in(
        &self,
        session: &Session,
        dir: &Path,
        args: &[&str],
    ) -> TestResult<Output> {
        Ok(self
            .try_run(Some(session), dir, args, "")
            .ok_or_else(|| format!("{args:?} did not finish"))?)
    }

    /// Runs `args` as `session` in the primary checkout.
    #[track_caller]
    pub(crate) fn run(&self, session: &Session, args: &[&str]) -> TestResult<Output> {
        self.run_in(session, &self.root(), args)
    }

    /// [`Project::run_in`], expecting exit 0; returns stdout.
    #[track_caller]
    pub(crate) fn ok_in(&self, session: &Session, dir: &Path, args: &[&str]) -> TestResult<String> {
        let out = self.run_in(session, dir, args)?;
        assert_eq!(
            out.status.code(),
            Some(0),
            "{} {args:?}\n{}",
            session.name,
            show(&out)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    /// [`Project::run`], expecting exit 0; returns stdout.
    #[track_caller]
    pub(crate) fn ok(&self, session: &Session, args: &[&str]) -> TestResult<String> {
        self.ok_in(session, &self.root(), args)
    }

    /// `--json <args>` in `dir`, expecting exit 0; returns the envelope's `data`.
    #[track_caller]
    pub(crate) fn json_in(
        &self,
        session: &Session,
        dir: &Path,
        args: &[&str],
    ) -> TestResult<Value> {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let out = self.ok_in(session, dir, &full)?;
        let v: Value = serde_json::from_str(&out).map_err(|e| format!("{e}: {out}"))?;
        Ok(v["data"].clone())
    }

    /// `ls --json` as `session` in the primary checkout: its instances.
    #[track_caller]
    pub(crate) fn ls(&self, session: &Session) -> TestResult<Vec<Value>> {
        let data = self.json_in(session, &self.root(), &["ls"])?;
        Ok(data["instances"].as_array().cloned().unwrap_or_default())
    }

    /// `timeshare __hook` for `event` as `session`, in `cwd`, with the extra input fields
    /// of `extra`. Checks exit 0 and an empty stderr; returns stdout.
    #[track_caller]
    pub(crate) fn hook(
        &self,
        session: &Session,
        event: &str,
        cwd: &Path,
        extra: &Value,
    ) -> TestResult<String> {
        let mut input = json!({
            "session_id": session.name,
            "transcript_path": "/tmp/t.jsonl",
            "cwd": cwd,
            "hook_event_name": event,
        });
        for (k, v) in extra
            .as_object()
            .ok_or("the extra fields are not an object")?
        {
            input[k] = v.clone();
        }
        let out = self
            .try_run(Some(session), cwd, &["__hook"], &input.to_string())
            .ok_or_else(|| format!("hook {event} did not finish"))?;
        assert_eq!(out.status.code(), Some(0), "{event}\n{}", show(&out));
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{event}");
        Ok(String::from_utf8(out.stdout)?)
    }

    /// The stored instances (sorted by id).
    #[track_caller]
    pub(crate) fn instances(&self) -> TestResult<Vec<Instance>> {
        let mut all = JsonStateStore::new(self.state.path().to_path_buf()).instances()?;
        all.sort_by(|a, b| a.id.0.cmp(&b.id.0));
        Ok(all)
    }

    /// The stored sessions.
    #[track_caller]
    pub(crate) fn sessions(&self) -> TestResult<Vec<StoredSession>> {
        Ok(JsonStateStore::new(self.state.path().to_path_buf()).sessions()?)
    }

    /// The only stored instance.
    #[track_caller]
    pub(crate) fn only(&self) -> TestResult<Instance> {
        let mut all = self.instances()?;
        assert_eq!(all.len(), 1, "{all:?}");
        Ok(all.remove(0))
    }

    /// The instances, or none when the store cannot be read: `Drop` must not panic.
    fn stored(&self) -> Vec<Instance> {
        JsonStateStore::new(self.state.path().to_path_buf())
            .instances()
            .unwrap_or_default()
    }

    /// Live processes started for this test: every process whose env names this test's
    /// state dir (supervisors, children and their descendants inherit it).
    pub(crate) fn processes(&self) -> Vec<u32> {
        self.marked().iter().map(detached::Seen::pid).collect()
    }

    /// [`Project::processes`] with the identity of each one. The identity is taken before
    /// the environment is read and checked again after it, so the environment that names
    /// this test's state dir is the one of the process that is returned.
    fn marked(&self) -> Vec<detached::Seen> {
        let marker = format!("TIMESHARE_STATE_DIR={}", self.state.path().display());
        let mut found = Vec::new();
        let Ok(proc) = fs::read_dir("/proc") else {
            return found;
        };
        for entry in proc.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Some(seen) = detached::Seen::of(pid) else {
                continue;
            };
            let Ok(env) = fs::read(entry.path().join("environ")) else {
                continue;
            };
            let ours = env.split(|b| *b == 0).any(|v| v == marker.as_bytes());
            if ours && alive(pid) && seen.is_same() {
                found.push(seen);
            }
        }
        found
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        for inst in self.stored() {
            let _ = self.try_run(
                None,
                &inst.key.checkout,
                &["stop", &inst.key.service.0, "--force"],
                "",
            );
        }
        let gone = wait_for(WAIT, || self.stored().is_empty());
        let mut left = Vec::new();
        wait_for(WAIT, || {
            left = self.marked();
            left.is_empty()
        });
        // Never leak processes, whatever the assertions say. Each one dies only while it is
        // still the process that was seen when its environment was read.
        for seen in &left {
            seen.kill_now();
        }
        if !std::thread::panicking() {
            assert!(gone, "instance files left: {:?}", self.stored());
            let pids: Vec<u32> = left.iter().map(detached::Seen::pid).collect();
            assert!(left.is_empty(), "processes left: {pids:?}");
        }
    }
}

/// Copies `src` into `dst`, without the build outputs `bin`, `obj` and `node_modules`.
/// Each `node_modules` becomes a symlink to the original, so no test installs packages.
#[track_caller]
fn copy_tree(src: &Path, dst: &Path) -> TestResult {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "bin" || name == "obj" {
            continue;
        }
        let (from, to) = (entry.path(), dst.join(&name));
        if name == "node_modules" {
            std::os::unix::fs::symlink(&from, &to)?;
        } else if entry.file_type()?.is_dir() {
            fs::create_dir(&to)?;
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Links each `node_modules` of `src` into the same place under `checkout` (a worktree
/// gets only the tracked files).
#[track_caller]
pub(crate) fn link_node_modules(src: &Path, checkout: &Path) -> TestResult {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), checkout.join(entry.file_name()));
        if entry.file_name() == "node_modules" {
            std::os::unix::fs::symlink(&from, &to)?;
        } else if entry.file_type()?.is_dir() && to.is_dir() {
            link_node_modules(&from, &to)?;
        }
    }
    Ok(())
}

/// `Ok` for a write to a child's stdin that worked, and for one that met a closed pipe (a
/// child that ended before it read its stdin).
#[track_caller]
pub(crate) fn written_or_closed(result: std::io::Result<()>) -> TestResult {
    match result {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(format!("write stdin: {e}").into()),
        _ => Ok(()),
    }
}

/// Exit code, stdout and stderr, for assertion messages.
pub(crate) fn show(out: &Output) -> String {
    format!(
        "code: {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Polls `f` every 50 ms until it is true or `limit` has passed.
pub(crate) fn wait_for(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

/// [`wait_for`] with a condition that can fail: its first error ends the wait.
#[track_caller]
pub(crate) fn try_wait_for(
    limit: Duration,
    mut f: impl FnMut() -> TestResult<bool>,
) -> TestResult<bool> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if f()? {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

/// True while `pid` runs (a zombie has ended).
pub(crate) fn alive(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        let state = stat.rsplit(')').next().unwrap_or("").trim_start();
        !state.starts_with('Z') && !state.starts_with('X')
    })
}
