//! The binary run out from under any `claude` ancestor of the test run, as a human or as
//! an agent session, with the state of a test around it.
//!
//! A command here has no terminal, and its output goes to files in a dir of its own.

use super::{BIN, PortRange, alive, git_repo, host_path, launch, port_range, wait_for};
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::time::Duration;
use tempfile::TempDir;
use timeshare_app::ports::process::ProcessIdentityProbe;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::TestResult;
use timeshare_domain::instance::Instance;
use timeshare_domain::process::{ProbeResult, ProcessIdentity};
use timeshare_infra::JsonStateStore;
use timeshare_platform_linux::identity::LinuxIdentityProbe;

/// How long a polled condition may take.
const WAIT: Duration = Duration::from_secs(20);
/// Longer than a readiness timeout (30 s) plus the wait of `up` (5 s).
const RUN_WAIT: Duration = Duration::from_secs(60);

/// How [`SCRIPT`] runs the binary.
#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Plain,
    /// In a session of its own whose leader is the wrapper; its pid is written to the
    /// file `group`. The wrapper ignores SIGINT, so that a SIGINT to the group reaches
    /// only the binary.
    Group,
    /// With a stdout pipe whose reading end is closed at once.
    ClosedStdout,
    /// With `/dev/full` as stdout: every write fails.
    FullStdout,
}

impl Mode {
    fn word(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Group => "group",
            Self::ClosedStdout => "closed-stdout",
            Self::FullStdout => "full-stdout",
        }
    }
}

/// `python3 -I -c SCRIPT <dir> <mode> <argv…>`: forks, and the parent exits at once. The
/// child waits until it is re-parented, runs argv with stdout and stderr in `<dir>`, then
/// writes the exit code to `<dir>/code`. A test run under Claude Code would otherwise give
/// every call the same anchor (the `claude` ancestor), so that two sessions would be one.
const SCRIPT: &str = r#"
import os, signal, subprocess, sys, time
d, mode, argv = sys.argv[1], sys.argv[2], sys.argv[3:]
parent = os.getpid()
if os.fork():
    os._exit(0)
while os.getppid() == parent:
    time.sleep(0.005)
extra = {}
if mode == "group":
    os.setsid()
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    with open(d + "/group", "w") as g:
        g.write(str(os.getpid()))
    extra["preexec_fn"] = lambda: signal.signal(signal.SIGINT, signal.SIG_DFL)
with open(d + "/stderr", "wb") as e:
    if mode == "closed-stdout":
        p = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=e)
        p.stdout.close()
        rc = p.wait()
    else:
        with open("/dev/full" if mode == "full-stdout" else d + "/stdout", "wb") as o:
            rc = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=o, stderr=e, **extra).returncode
with open(d + "/code.tmp", "w") as c:
    c.write(str(rc))
os.rename(d + "/code.tmp", d + "/code")
"#;

/// A process that a test saw: pid, start time and boot id. A signal goes out only while
/// the process is still the one that was seen.
pub(crate) struct Seen(ProcessIdentity);

impl Seen {
    pub(crate) fn of(pid: u32) -> Option<Self> {
        LinuxIdentityProbe::new().current(pid).map(Self)
    }

    /// A process that the state store proved: its recorded identity.
    pub(crate) fn from_identity(identity: ProcessIdentity) -> Self {
        Self(identity)
    }

    pub(crate) fn pid(&self) -> u32 {
        self.0.pid
    }

    pub(crate) fn is_same(&self) -> bool {
        LinuxIdentityProbe::new().probe(&self.0) == ProbeResult::Same
    }

    /// Whether the process is the leader of its own process group.
    pub(crate) fn leads_group(&self) -> bool {
        let stat = fs::read_to_string(format!("/proc/{}/stat", self.0.pid)).unwrap_or_default();
        let after = stat.rsplit(')').next().unwrap_or("");
        let mut fields = after.split_whitespace().skip(2);
        fields.next().and_then(|pgrp| pgrp.parse::<u32>().ok()) == Some(self.0.pid)
    }

    /// The argv of the process.
    pub(crate) fn argv(&self) -> Vec<String> {
        let raw = fs::read(format!("/proc/{}/cmdline", self.0.pid)).unwrap_or_default();
        raw.split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    }

    /// Sends `signal` (`INT`, `KILL`) to the process, or to its group, but only while it is
    /// still the process that was seen. `Ok(false)` when it is not. A group is signalled
    /// only when this process leads it.
    #[track_caller]
    pub(crate) fn signal(&self, signal: &str, group: bool) -> TestResult<bool> {
        if !self.is_same() || (group && !self.leads_group()) {
            return Ok(false);
        }
        let target = if group {
            format!("-{}", self.0.pid)
        } else {
            self.0.pid.to_string()
        };
        let sent = Command::new("kill")
            .args([format!("-{signal}"), "--".into(), target])
            .status()?;
        Ok(sent.success())
    }

    /// SIGKILLs the process while it is still the one that was seen. `Drop` uses this.
    pub(crate) fn kill_now(&self) {
        if let Err(e) = self.signal("KILL", false) {
            eprintln!("kill {}: {e:?}", self.0.pid);
        }
    }
}

/// A command that [`Detached::start`] started.
pub(crate) struct Started {
    dir: TempDir,
}

impl Started {
    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn stdout(&self) -> String {
        fs::read_to_string(self.dir.path().join("stdout")).unwrap_or_default()
    }

    pub(crate) fn done(&self) -> bool {
        self.dir.path().join("code").exists()
    }

    /// Waits for the command; `None` when it does not finish in time.
    pub(crate) fn finish(&self) -> Option<Output> {
        finish(self.dir.path(), RUN_WAIT)
    }

    /// The wrapper that leads the session of a [`Mode::Group`] command, as it is now.
    #[track_caller]
    pub(crate) fn group_leader(&self) -> TestResult<Seen> {
        let pid: u32 = fs::read_to_string(self.dir.path().join("group"))?
            .trim()
            .parse()?;
        Ok(Seen::of(pid).ok_or("the leader of the group is gone")?)
    }
}

/// The output of a command that [`Detached::start`] started. `None` when it does not
/// finish in `limit`.
pub(crate) fn finish(dir: &Path, limit: Duration) -> Option<Output> {
    let code = dir.join("code");
    if !wait_for(limit, || code.exists()) {
        return None;
    }
    let code: i32 = fs::read_to_string(code).ok()?.trim().parse().ok()?;
    Some(Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: fs::read(dir.join("stdout")).unwrap_or_default(),
        stderr: fs::read(dir.join("stderr")).ok()?,
    })
}

/// A state dir, a git repo with a config, a home and a port range of its own. Dropping it
/// ends the human claims, force-stops `api` and every service that has an instance, waits
/// for the instance files to go, and kills what is left of its servers, each only while it
/// is still the process that was seen.
/// Unless the test is panicking, it asserts that nothing was left.
pub(crate) struct Detached {
    pub state: TempDir,
    pub repo: TempDir,
    pub home: TempDir,
    pub ports: PortRange,
    needles: &'static [&'static str],
}

impl Detached {
    /// The world for `config`. `needles` are the argv words of the servers of the test,
    /// besides the port, by which [`Detached::servers`] finds them.
    #[track_caller]
    pub(crate) fn new(config: &str, needles: &'static [&'static str]) -> TestResult<Self> {
        let test = std::thread::current().name().unwrap_or("main").to_owned();
        Ok(Self {
            state: TempDir::new()?,
            repo: git_repo(|repo| Ok(fs::write(repo.join("timeshare.toml"), config)?))?,
            home: TempDir::new()?,
            ports: port_range(&test)?,
            needles,
        })
    }

    /// The binary through the wrapper: a human, unless the caller sets a session.
    pub(crate) fn command(&self, mode: Mode, args: &[&str], out: &Path) -> Command {
        self.command_with(SCRIPT, mode.word(), args, out)
    }

    /// [`Detached::command`] through another wrapper `script` (called as `script <dir> <mode>
    /// <binary> <args…>`).
    pub(crate) fn command_with(
        &self,
        script: &str,
        mode: &str,
        args: &[&str],
        out: &Path,
    ) -> Command {
        let mut cmd = launch(
            "python3",
            self.home.path(),
            self.state.path(),
            self.repo.path(),
            &host_path(),
        );
        cmd.args(["-I", "-c", script])
            .arg(out)
            .arg(mode)
            .arg(BIN)
            .args(args)
            .env(
                "TIMESHARE_PORT_RANGE",
                format!("{}-{}", self.ports.first, self.ports.last),
            )
            .env("TIMESHARE_HOLDER_CHECK_MS", "200")
            .env("TIMESHARE_STOP_GRACE_MS", "1000");
        cmd
    }

    /// Starts `args` and returns at once; `None` when the wrapper cannot start. It does
    /// not panic, so that `Drop` can use it.
    pub(crate) fn try_start(
        &self,
        mode: Mode,
        session: Option<&str>,
        args: &[&str],
    ) -> Option<Started> {
        let dir = TempDir::new_in(self.home.path()).ok()?;
        let mut cmd = self.command(mode, args, dir.path());
        if let Some(session) = session {
            cmd.env("TIMESHARE_SESSION", session);
        }
        cmd.status().ok()?.success().then_some(Started { dir })
    }

    /// Starts `args` as a human in `cwd` and returns at once.
    #[track_caller]
    pub(crate) fn start_in(&self, mode: Mode, args: &[&str], cwd: &Path) -> TestResult<Started> {
        let dir = TempDir::new_in(self.home.path())?;
        let mut cmd = self.command(mode, args, dir.path());
        cmd.current_dir(cwd);
        if !cmd.status()?.success() {
            return Err(format!("{args:?} did not start").into());
        }
        Ok(Started { dir })
    }

    #[track_caller]
    pub(crate) fn start(
        &self,
        mode: Mode,
        session: Option<&str>,
        args: &[&str],
    ) -> TestResult<Started> {
        Ok(self
            .try_start(mode, session, args)
            .ok_or_else(|| format!("{args:?} did not start"))?)
    }

    /// `None` when the command cannot start or does not finish in time.
    pub(crate) fn try_run(&self, session: Option<&str>, args: &[&str]) -> Option<Output> {
        self.try_start(Mode::Plain, session, args)?.finish()
    }

    /// Runs `args` and waits for it.
    #[track_caller]
    pub(crate) fn run(&self, session: Option<&str>, args: &[&str]) -> TestResult<Output> {
        Ok(self
            .try_run(session, args)
            .ok_or_else(|| format!("{args:?} did not finish"))?)
    }

    #[track_caller]
    pub(crate) fn instances(&self) -> TestResult<Vec<Instance>> {
        Ok(JsonStateStore::new(self.state.path().to_path_buf()).instances()?)
    }

    /// The instances, or none when the store cannot be read: `Drop` must not panic.
    pub(crate) fn stored(&self) -> Vec<Instance> {
        JsonStateStore::new(self.state.path().to_path_buf())
            .instances()
            .unwrap_or_default()
    }

    /// The servers of this test: processes with a needle and a port of its range in their
    /// argv, and its state dir in their environment.
    pub(crate) fn servers(&self) -> Vec<Seen> {
        let marker = format!("TIMESHARE_STATE_DIR={}", self.state.path().display());
        let Ok(proc) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        let pids = proc
            .flatten()
            .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok());
        pids.filter(|pid| alive(*pid))
            .filter_map(Seen::of)
            .filter(|seen| {
                let argv = seen.argv();
                argv.iter().any(|a| self.needles.contains(&a.as_str()))
                    && argv.iter().any(|a| {
                        a.parse::<u16>()
                            .is_ok_and(|p| (self.ports.first..=self.ports.last).contains(&p))
                    })
                    && fs::read(format!("/proc/{}/environ", seen.pid()))
                        .is_ok_and(|env| env.split(|b| *b == 0).any(|v| v == marker.as_bytes()))
            })
            .collect()
    }

    /// Every file under the state dir, relative to it.
    pub(crate) fn state_files(&self) -> Vec<String> {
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
}

impl Drop for Detached {
    fn drop(&mut self) {
        let supervisors: Vec<ProcessIdentity> = self
            .stored()
            .into_iter()
            .filter_map(|i| i.supervisor)
            .collect();
        // An agent cannot stop an instance that a human holds.
        let _ = self.try_run(None, &["dev", "down", "--all"]);
        let mut services: Vec<String> =
            self.stored().into_iter().map(|i| i.key.service.0).collect();
        services.push("api".into());
        services.sort();
        services.dedup();
        for service in &services {
            let _ = self.try_run(Some("sess-cleanup"), &["stop", service, "--force"]);
        }
        let gone = wait_for(WAIT, || self.stored().is_empty());
        wait_for(WAIT, || self.servers().is_empty());
        let servers = self.servers();
        // Never leak processes, whatever the assertions say.
        for seen in &servers {
            seen.kill_now();
        }
        let probe = LinuxIdentityProbe::new();
        for id in &supervisors {
            if probe.probe(id) == ProbeResult::Same {
                Seen(id.clone()).kill_now();
            }
        }
        if !std::thread::panicking() {
            assert!(gone, "the instance file is still there");
            let pids: Vec<u32> = servers.iter().map(Seen::pid).collect();
            assert!(servers.is_empty(), "servers left: {pids:?}");
        }
    }
}
