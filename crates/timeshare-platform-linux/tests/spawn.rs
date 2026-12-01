//! The spawner and the subreaper, with real processes and a temp state dir each.
//!
//! A test that becomes a subreaper or calls `kill_adopted` runs in a helper: this test
//! binary run again for that one test with `HELPER` set. So the cargo test process
//! never adopts, reaps or kills another test's processes.

#[path = "common/pid.rs"]
mod pid;

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::sys::signal::{
    SaFlags, SigAction, SigHandler, SigSet, Signal, kill, killpg, raise, sigaction, signal,
};
use pid::nix_pid;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use timeshare_app::ports::lock::Lock;
use timeshare_app::ports::process::{
    ChildHandle, ExitInfo, ProcessIdentityProbe, ProcessSignaller, ProcessSpawner, ResolvedLaunch,
    SpawnError,
};
use timeshare_app::runtime::{ChildStdin, StopSignal};
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::process::{ProbeResult, ProcessIdentity};
use timeshare_platform_linux::identity::LinuxIdentityProbe;
use timeshare_platform_linux::lock::FlockLock;
use timeshare_platform_linux::signal::{LinuxSignaller, unblock_notify};
use timeshare_platform_linux::spawn::LinuxSpawner;

const HELPER: &str = "TIMESHARE_SPAWN_TEST_HELPER";
const HELPER_OK: &str = "HELPER-OK";
const DEADLINE: Duration = Duration::from_secs(10);
const O_APPEND: u32 = 0o2000;

/// True inside the helper process that runs `name`.
fn in_helper(name: &str) -> bool {
    std::env::var(HELPER).as_deref() == Ok(name)
}

/// Runs the test `name` again in a helper process. Returns whether it passed (it must
/// also print `HELPER_OK`, so a filter that matched nothing fails) and its output.
#[track_caller]
fn run_helper(name: &str) -> TestResult<(bool, String)> {
    run_helper_with(name, &[])
}

/// [`run_helper`] with `env` added to the helper's environment.
#[track_caller]
fn run_helper_with(name: &str, env: &[(&str, &str)]) -> TestResult<(bool, String)> {
    let out = Command::new(std::env::current_exe()?)
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(HELPER, name)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let text = format!("{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success() && stdout.contains(HELPER_OK), text))
}

/// The fields of `/proc/<pid>/stat` the tests check.
#[derive(Debug)]
struct Stat {
    state: char,
    ppid: u32,
    pgid: u32,
    sid: u32,
    /// `tty_nr`: the controlling terminal, 0 for none.
    tty: u32,
    start: u64,
}

fn stat(pid: u32) -> Option<Stat> {
    let line = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let close = line.iter().rposition(|&b| b == b')')?;
    let rest = std::str::from_utf8(line.get(close + 1..)?).ok()?;
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some(Stat {
        state: f.first()?.chars().next()?,
        ppid: f.get(1)?.parse().ok()?,
        pgid: f.get(2)?.parse().ok()?,
        sid: f.get(3)?.parse().ok()?,
        tty: f.get(4)?.parse().ok()?,
        start: f.get(19)?.parse().ok()?,
    })
}

/// The stat of a process that must be there.
#[track_caller]
fn stat_of(pid: u32) -> TestResult<Stat> {
    Ok(stat(pid).ok_or_else(|| format!("no stat for pid {pid}"))?)
}

fn comm(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm")).map_or_default(|c| c.trim_end().to_owned())
}

#[track_caller]
fn children(ppid: u32) -> TestResult<Vec<u32>> {
    let mut out: Vec<u32> = fs::read_dir("/proc")?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&pid| stat(pid).is_some_and(|s| s.ppid == ppid))
        .collect();
    out.sort_unstable();
    Ok(out)
}

#[track_caller]
fn fd_target(pid: u32, fd: u32) -> TestResult<PathBuf> {
    Ok(fs::read_link(format!("/proc/{pid}/fd/{fd}"))?)
}

#[track_caller]
fn fd_flags(pid: u32, fd: u32) -> TestResult<u32> {
    let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}"))?;
    let flags = info
        .lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .ok_or("flags line")?;
    Ok(u32::from_str_radix(flags.trim(), 8)?)
}

/// Polls `f` every 10 ms until it gives a value; an error after `DEADLINE`, or when `f`
/// gives one.
#[track_caller]
fn wait_for<T>(what: &str, mut f: impl FnMut() -> TestResult<Option<T>>) -> TestResult<T> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(v) = f()? {
            return Ok(v);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[track_caller]
fn wait_exec(pid: u32, name: &str) -> TestResult {
    wait_for(&format!("pid {pid} to exec {name}"), || {
        Ok((comm(pid) == name).then_some(()))
    })
}

/// Still the same process: present, not dead, same start ticks.
fn alive(pid: u32, start: u64) -> bool {
    stat(pid).is_some_and(|s| s.start == start && !matches!(s.state, 'Z' | 'X'))
}

fn launch(argv: &[&str], cwd: &Path) -> ResolvedLaunch {
    ResolvedLaunch {
        argv: argv.iter().map(ToString::to_string).collect(),
        cwd: cwd.to_path_buf(),
        env: BTreeMap::new(),
        stdin: ChildStdin::Null,
    }
}

fn spawner() -> LinuxSpawner {
    LinuxSpawner::new()
}

fn signaller() -> LinuxSignaller {
    LinuxSignaller::new(LinuxIdentityProbe::new())
}

/// A spawned child that is killed and waited for when the test ends, unless the test
/// waited for it already.
struct Owned<'a> {
    spawner: &'a LinuxSpawner,
    child: ChildHandle,
    waited: bool,
}

impl<'a> Owned<'a> {
    #[track_caller]
    fn spawn(spawner: &'a LinuxSpawner, l: &ResolvedLaunch, log: &Path) -> TestResult<Self> {
        let child = spawner.spawn_child(l, log)?;
        Ok(Owned {
            spawner,
            child,
            waited: false,
        })
    }

    fn handle(&self) -> &ChildHandle {
        &self.child
    }

    fn pid(&self) -> u32 {
        self.child.identity.pid
    }

    #[track_caller]
    fn wait(&mut self) -> TestResult<ExitInfo> {
        if self.waited {
            return Err("the child was waited for already".into());
        }
        self.waited = true;
        Ok(self.spawner.wait_child(&self.child)?)
    }
}

impl Drop for Owned<'_> {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "`Drop` cannot report an error; a kill of a group that already ended fails, and the wait still reaps the child"
    )]
    fn drop(&mut self) {
        if !self.waited {
            let _ = signaller().kill_group(&self.child);
            let _ = self.spawner.wait_child(&self.child);
        }
    }
}

/// A supervisor stand-in: records its argv in `$TIMESHARE_STATE_DIR/argv`, then sleeps.
#[track_caller]
fn stand_in(dir: &Path) -> TestResult<LinuxSpawner> {
    let exe = dir.join("supervisor-stand-in");
    fs::write(
        &exe,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$TIMESHARE_STATE_DIR/argv\"\nexec sleep 1000\n",
    )?;
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
    Ok(LinuxSpawner {
        exe: Some(exe),
        state_dir: Some(dir.to_path_buf()),
    })
}

#[test]
fn spawn_supervisor_without_exe_is_an_error() -> TestResult {
    let spawner = LinuxSpawner {
        exe: None,
        state_dir: None,
    };
    let err = expect_err(spawner.spawn_supervisor(&InstanceId("x".into())))?;
    assert!(
        err.to_string()
            .contains("cannot locate the timeshare binary"),
        "{err}"
    );
    Ok(())
}

/// The text of an `ExecutableFileBusy` (ETXTBSY) I/O error.
fn text_file_busy() -> String {
    let e = std::io::Error::from_raw_os_error(libc::ETXTBSY);
    assert_eq!(e.kind(), std::io::ErrorKind::ExecutableFileBusy);
    e.to_string()
}

/// A started supervisor or dev run starter, killed when the test ends. The spawner's thread
/// reaps it.
///
/// Test-only cleanup: probe, then `kill`, without a pidfd. The pid of a child of this
/// process is not reused before the spawner's thread reaps it, and the window after
/// that is accepted in tests.
struct Detached(ProcessIdentity);

impl Detached {
    #[track_caller]
    fn spawn(spawner: &LinuxSpawner) -> TestResult<Self> {
        let id = InstanceId("demo.web.0123abcd.0".into());
        Self::retrying(|| spawner.spawn_supervisor(&id))
    }

    #[track_caller]
    fn spawn_dev_run(spawner: &LinuxSpawner) -> TestResult<Self> {
        let project = ProjectId("demo-0123abcd".into());
        let id = DevRunId("run-1".into());
        Self::retrying(|| spawner.spawn_dev_run(&project, &id))
    }

    #[track_caller]
    fn retrying(
        mut spawn: impl FnMut() -> Result<ProcessIdentity, SpawnError>,
    ) -> TestResult<Self> {
        for _ in 0..50 {
            match spawn() {
                Ok(identity) => return Ok(Self(identity)),
                // The stand-in can be briefly busy while another test thread forks.
                // SpawnError carries only text, so this matches the ETXTBSY message.
                Err(e) if e.to_string().contains(&text_file_busy()) => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(format!("spawn: {e}").into()),
            }
        }
        Err("spawn: text file stayed busy".into())
    }
}

impl Drop for Detached {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "`Drop` cannot report an error; the kill fails only when the supervisor ended after the probe"
    )]
    fn drop(&mut self) {
        if LinuxIdentityProbe::new().probe(&self.0) == ProbeResult::Same
            && let Ok(pid) = nix_pid(self.0.pid)
        {
            let _ = kill(pid, Signal::SIGKILL);
        }
    }
}

#[test]
fn child_gets_own_group_and_null_stdin() -> TestResult {
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let sp = spawner();
    let child = Owned::spawn(&sp, &launch(&["sleep", "1000"], dir.path()), &log)?;
    let c = child.handle();
    let pid = child.pid();

    assert_eq!(c.pgid, pid);
    let st = stat_of(pid)?;
    assert_eq!(st.pgid, pid, "leads its own process group");
    assert_eq!(st.ppid, std::process::id());
    assert_eq!(st.start, c.identity.start_ticks);
    assert_eq!(
        LinuxIdentityProbe::new().probe(&c.identity),
        ProbeResult::Same
    );
    wait_exec(pid, "sleep")?;
    assert_eq!(fd_target(pid, 0)?, Path::new("/dev/null"));
    assert_eq!(fd_target(pid, 1)?, log);
    assert_eq!(fd_target(pid, 2)?, log);
    Ok(())
}

#[test]
fn terminal_stdin_is_a_pty_and_no_controlling_terminal() -> TestResult {
    let name = "terminal_stdin_is_a_pty_and_no_controlling_terminal";
    if in_helper(name) {
        return terminal_stdin_in_session_leader();
    }
    let (ok, out) = run_helper(name)?;
    assert!(ok, "helper failed:\n{out}");
    Ok(())
}

/// A session leader without a terminal, like the supervisor: a pty slave opened without
/// `O_NOCTTY` would become its controlling terminal.
fn terminal_stdin_in_session_leader() -> TestResult {
    nix::unistd::setsid()?;
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let sp = spawner();
    let mut l = launch(&["sleep", "1000"], dir.path());
    l.stdin = ChildStdin::Terminal;
    let child = Owned::spawn(&sp, &l, &log)?;
    let pid = child.pid();
    wait_exec(pid, "sleep")?;

    let stdin = fd_target(pid, 0)?;
    assert!(stdin.starts_with("/dev/pts/"), "{}", stdin.display());
    assert_eq!(fd_target(pid, 1)?, log);
    assert_eq!(
        stat_of(pid)?.tty,
        0,
        "the child has no controlling terminal"
    );
    assert_eq!(
        stat_of(std::process::id())?.tty,
        0,
        "the spawner has no controlling terminal"
    );
    drop(child);
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn terminal_stdin_output_is_drained() -> TestResult {
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let sp = spawner();
    // A terminal buffers a few KiB. Without a reader on the master side, this write blocks.
    let mut l = launch(
        &[
            "sh",
            "-c",
            "test -t 0 && head -c 1000000 /dev/zero >&0 && echo done",
        ],
        dir.path(),
    );
    l.stdin = ChildStdin::Terminal;
    let mut child = Owned::spawn(&sp, &l, &log)?;
    let exit = child.wait()?;

    assert_eq!((exit.code, exit.signal), (Some(0), None));
    assert_eq!(fs::read_to_string(&log)?, "done\n");
    Ok(())
}

#[test]
fn child_output_appended_to_log() -> TestResult {
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    fs::write(&log, "old\n")?;
    let sp = spawner();
    let script = launch(&["sh", "-c", "echo out; echo err >&2"], dir.path());
    let mut child = Owned::spawn(&sp, &script, &log)?;
    let exit = child.wait()?;

    assert_eq!((exit.code, exit.signal), (Some(0), None));
    assert_eq!(fs::read_to_string(&log)?, "old\nout\nerr\n");

    // Copy-truncate rotation relies on O_APPEND on both streams.
    let child = Owned::spawn(&sp, &launch(&["sleep", "1000"], dir.path()), &log)?;
    wait_exec(child.pid(), "sleep")?;
    for fd in [1, 2] {
        assert_ne!(
            fd_flags(child.pid(), fd)? & O_APPEND,
            0,
            "fd {fd} has O_APPEND"
        );
    }
    Ok(())
}

#[test]
fn env_reaches_child() -> TestResult {
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let sp = spawner();
    let mut l = launch(
        &[
            "sh",
            "-c",
            r#"printf '%s|%s|%s|%s\n' "$TS_SPAWN_PROBE" "$HOME" "${PATH:+path}" "$(pwd)""#,
        ],
        dir.path(),
    );
    l.env.insert("TS_SPAWN_PROBE".into(), "from-launch".into());
    l.env.insert("HOME".into(), "/launch-home".into());
    let mut child = Owned::spawn(&sp, &l, &log)?;
    assert_eq!(child.wait()?.code, Some(0));

    let cwd = dir.path().canonicalize()?;
    assert_eq!(
        fs::read_to_string(&log)?,
        format!("from-launch|/launch-home|path|{}\n", cwd.display()),
        "launch env added and overriding, parent env (PATH) kept, cwd set"
    );
    Ok(())
}

#[test]
fn stop_kills_term_ignoring_and_setsid_descendants() -> TestResult {
    let name = "stop_kills_term_ignoring_and_setsid_descendants";
    if in_helper(name) {
        return stop_sequence_in_subreaper();
    }
    let (ok, out) = run_helper(name)?;
    // The helper printed each descendant as it saw it. Kill any that survived, so a
    // failure leaves no orphans, then fail.
    let recorded: BTreeSet<(u32, u64)> = out
        .lines()
        .filter_map(|l| {
            let (pid, start) = l.split_once("DESCENDANT ")?.1.trim().split_once(':')?;
            Some((pid.parse().ok()?, start.parse().ok()?))
        })
        .collect();
    let survivors: Vec<u32> = recorded
        .iter()
        .filter(|&&(pid, start)| alive(pid, start))
        .map(|&(pid, _)| pid)
        .collect();
    let mut not_killed = Vec::new();
    for &survivor in &survivors {
        match kill(nix_pid(survivor)?, Signal::SIGKILL) {
            Ok(()) | Err(Errno::ESRCH) => {}
            Err(e) => not_killed.push((survivor, e)),
        }
    }
    assert!(ok, "helper failed:\n{out}");
    assert_eq!(recorded.len(), 3, "leader and two sleeps recorded:\n{out}");
    assert!(
        survivors.is_empty(),
        "descendants survived: {survivors:?}; kills that failed: {not_killed:?}"
    );
    Ok(())
}

fn stop_sequence_in_subreaper() -> TestResult {
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stubborn.sh");
    let sp = spawner();
    sp.become_subreaper()?;
    let sig = signaller();
    let mut child = Owned::spawn(
        &sp,
        &launch(
            &["sh", fixture.to_str().ok_or("the fixture path is UTF-8")?],
            dir.path(),
        ),
        &log,
    )?;
    let c = child.handle().clone();
    let leader = c.identity.pid;

    // Each descendant is printed as soon as it is seen, so that the parent can clean up
    // after a helper that fails at any point.
    let mut seen = BTreeSet::new();
    let mut report = |pid: u32| {
        if let Some(s) = stat(pid)
            && seen.insert(pid)
        {
            println!("DESCENDANT {pid}:{}", s.start);
        }
    };
    report(leader);
    let kids = wait_for("two sleeping children", || {
        let kids = children(leader)?;
        for &k in &kids {
            report(k);
        }
        Ok((kids.len() == 2 && kids.iter().all(|&k| comm(k) == "sleep")).then_some(kids))
    })?;
    let mut detached = Vec::new();
    for &k in &kids {
        if stat_of(k)?.sid == k {
            detached.push(k);
        }
    }
    assert_eq!(detached.len(), 1, "one sleep leads its own session");
    let detached = detached[0];
    let tree = std::iter::once(leader)
        .chain(kids.iter().copied())
        .map(|pid| Ok((pid, stat_of(pid)?.start)))
        .collect::<TestResult<Vec<(u32, u64)>>>()?;

    // The stop sequence: SIGTERM, a grace period, SIGKILL, then the adopted ones.
    sig.terminate_group(&c, StopSignal::Term)?;
    thread::sleep(Duration::from_millis(300));
    assert!(!sig.group_empty(c.pgid), "the group ignores SIGTERM");
    sig.kill_group(&c)?;
    wait_for("the group to empty", || {
        Ok(sig.group_empty(c.pgid).then_some(()))
    })?;
    let detached_start = stat_of(detached)?.start;
    assert!(
        alive(detached, detached_start),
        "setsid escapes the group kill"
    );
    assert_eq!(stat_of(detached)?.ppid, std::process::id(), "adopted");
    sig.kill_adopted()?;
    let reaped = sp.reap_adopted();

    assert!(reaped.contains(&detached), "reaped {reaped:?}");
    assert!(
        !reaped.contains(&leader),
        "the leader is left for wait_child"
    );
    let exit = child.wait()?;
    assert_eq!((exit.code, exit.signal), (None, Some(9)));
    for &(pid, start) in &tree {
        assert!(
            stat(pid).is_none_or(|s| s.start != start),
            "pid {pid} still in /proc"
        );
    }
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn reap_adopted_never_loses_main_child_status() -> TestResult {
    let name = "reap_adopted_never_loses_main_child_status";
    if !in_helper(name) {
        let (ok, out) = run_helper(name)?;
        assert!(ok, "helper failed:\n{out}");
        return Ok(());
    }
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let sp = spawner();
    sp.become_subreaper()?;
    let mut child = Owned::spawn(
        &sp,
        &launch(&["sh", "-c", "sleep 0.3 & exit 7"], dir.path()),
        &log,
    )?;
    let main = child.pid();
    let me = std::process::id();

    let orphan = wait_for("the adopted sleep", || {
        Ok(children(me)?.into_iter().find(|&p| p != main))
    })?;
    wait_for("the main child to exit", || {
        Ok(stat(main).is_some_and(|s| s.state == 'Z').then_some(()))
    })?;
    let mut reaped = Vec::new();
    wait_for("the orphan to be reaped", || {
        reaped.extend(sp.reap_adopted());
        Ok(reaped.contains(&orphan).then_some(()))
    })?;

    assert!(!reaped.contains(&main), "reaped {reaped:?}");
    assert_eq!(
        stat(main).map(|s| s.state),
        Some('Z'),
        "the main child stays unreaped and pins its pgid"
    );
    let exit = child.wait()?;
    assert_eq!((exit.code, exit.signal), (Some(7), None));
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn kill_adopted_skips_non_children() -> TestResult {
    let name = "kill_adopted_skips_non_children";
    if !in_helper(name) {
        let (ok, out) = run_helper(name)?;
        assert!(ok, "helper failed:\n{out}");
        return Ok(());
    }
    let dir = TempDir::new()?;
    let log = dir.path().join("web.log");
    let sp = spawner();
    sp.become_subreaper()?;
    let sig = signaller();
    let probe = LinuxIdentityProbe::new();
    let child = Owned::spawn(
        &sp,
        &launch(&["sh", "-c", "sleep 1000 & wait"], dir.path()),
        &log,
    )?;
    let grandchild = wait_for("the grandchild sleep", || {
        Ok(children(child.pid())?
            .into_iter()
            .find(|&p| comm(p) == "sleep"))
    })?;
    let grandchild = probe
        .current(grandchild)
        .ok_or("identity of the live grandchild")?;

    sig.kill_adopted()?;

    assert_eq!(
        probe.probe(&child.handle().identity),
        ProbeResult::Same,
        "the main child is not adopted"
    );
    assert_eq!(
        probe.probe(&grandchild),
        ProbeResult::Same,
        "a grandchild is not our child"
    );
    drop(child);
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn supervisor_is_session_leader() -> TestResult {
    let dir = TempDir::new()?;
    let sp = stand_in(dir.path())?;
    let sup = Detached::spawn(&sp)?;
    let pid = sup.0.pid;

    assert_eq!(LinuxIdentityProbe::new().probe(&sup.0), ProbeResult::Same);
    wait_exec(pid, "sleep")?;
    let st = stat_of(pid)?;
    assert_eq!(st.sid, pid, "leads its own session");
    assert_eq!(st.pgid, pid);
    for fd in [0, 1, 2] {
        assert_eq!(fd_target(pid, fd)?, Path::new("/dev/null"), "fd {fd}");
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("argv"))?,
        "__supervise\ndemo.web.0123abcd.0\n",
        "argv and the passed-on state dir"
    );
    Ok(())
}

#[test]
fn supervisor_inherits_no_lock_fd() -> TestResult {
    let dir = TempDir::new()?;
    let lock = FlockLock::new(dir.path().to_path_buf());
    let _held = lock.ports()?;
    let sp = stand_in(dir.path())?;
    let sup = Detached::spawn(&sp)?;
    let pid = sup.0.pid;
    wait_exec(pid, "sleep")?;

    let fds: Vec<PathBuf> = fs::read_dir(format!("/proc/{pid}/fd"))?
        .filter_map(|e| fs::read_link(e.ok()?.path()).ok())
        .collect();
    assert!(
        fds.iter().all(|t| !t.starts_with(dir.path())),
        "fds of the supervisor: {fds:?}"
    );
    Ok(())
}

/// A signal mask line (`SigBlk`, `ShdPnd`) of `/proc/<pid>/status`, as bits.
#[track_caller]
fn status_mask(pid: u32, field: &str) -> TestResult<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let line = status
        .lines()
        .find_map(|l| l.strip_prefix(field)?.strip_prefix(':'))
        .ok_or_else(|| format!("no {field} in {status}"))?;
    Ok(u64::from_str_radix(line.trim(), 16)?)
}

/// `up` records the supervisor when the spawn returns, so a notify can come before the
/// supervisor handles SIGUSR1. Its default action would end the process.
#[test]
fn a_notify_right_after_the_spawn_stays_pending() -> TestResult {
    let usr1 = 1u64 << (Signal::SIGUSR1 as i32 - 1);
    let dir = TempDir::new()?;
    let sp = stand_in(dir.path())?;
    let sup = Detached::spawn(&sp)?;
    let pid = sup.0.pid;
    assert_ne!(status_mask(pid, "SigBlk")? & usr1, 0, "SIGUSR1 is blocked");

    signaller().notify_supervisor(&sup.0)?;

    assert_ne!(status_mask(pid, "ShdPnd")? & usr1, 0, "SIGUSR1 is pending");
    assert!(alive(pid, sup.0.start_ticks));
    Ok(())
}

static GOT_USR1: AtomicBool = AtomicBool::new(false);

extern "C" fn note_usr1(_: libc::c_int) {
    GOT_USR1.store(true, Ordering::SeqCst);
}

/// What a supervisor does at its start: with the handler set, the end of the block
/// delivers the notify that came meanwhile.
#[test]
fn unblock_notify_delivers_a_pending_notify() -> TestResult {
    let name = "unblock_notify_delivers_a_pending_notify";
    if !in_helper(name) {
        let (ok, out) = run_helper(name)?;
        assert!(ok, "helper failed:\n{out}");
        return Ok(());
    }
    let mut usr1 = SigSet::empty();
    usr1.add(Signal::SIGUSR1);
    usr1.thread_block()?;
    // To this thread, which blocks it: no other thread can take it.
    raise(Signal::SIGUSR1)?;
    let handler = SigAction::new(
        SigHandler::Handler(note_usr1),
        SaFlags::empty(),
        SigSet::empty(),
    );
    // SAFETY: the handler only stores into an atomic.
    unsafe { sigaction(Signal::SIGUSR1, &handler) }?;
    assert!(!GOT_USR1.load(Ordering::SeqCst), "delivered while blocked");

    unblock_notify()?;

    assert!(GOT_USR1.load(Ordering::SeqCst), "not delivered");
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn spawn_supervisor_leaves_no_zombie() -> TestResult {
    let dir = TempDir::new()?;
    let sp = stand_in(dir.path())?;
    let sup = Detached::spawn(&sp)?;
    let pid = sup.0.pid;
    wait_exec(pid, "sleep")?;
    kill(nix_pid(pid)?, Signal::SIGKILL)?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while stat(pid).is_some_and(|s| s.start == sup.0.start_ticks) {
        assert!(
            Instant::now() < deadline,
            "the exited supervisor stays a zombie"
        );
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn child_sees_only_fds_0_to_2() -> TestResult {
    let name = "child_sees_only_fds_0_to_2";
    if !in_helper(name) {
        let (ok, out) = run_helper(name)?;
        assert!(ok, "helper failed:\n{out}");
        return Ok(());
    }
    // A caller fd without close-on-exec, which std would pass on to the child.
    let dir = TempDir::new()?;
    let leaked = fs::File::create(dir.path().join("leaked"))?;
    let flags = FdFlag::from_bits_truncate(fcntl(&leaked, FcntlArg::F_GETFD)?);
    fcntl(&leaked, FcntlArg::F_SETFD(flags - FdFlag::FD_CLOEXEC))?;
    let sp = spawner();
    let log = dir.path().join("web.log");
    let child = Owned::spawn(&sp, &launch(&["sleep", "60"], dir.path()), &log)?;
    wait_exec(child.pid(), "sleep")?;

    // Right after exec, the dynamic loader briefly holds a library open as fd 3. A
    // leaked fd stays open, so this times out only on a leak.
    wait_for("only fds 0, 1 and 2", || {
        let Ok(entries) = fs::read_dir(format!("/proc/{}/fd", child.pid())) else {
            return Ok(None);
        };
        let mut fds: Vec<u32> = entries
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect();
        fds.sort_unstable();
        Ok((fds == [0, 1, 2]).then_some(()))
    })?;
    drop(child);
    println!("{HELPER_OK}");
    Ok(())
}

/// The names of the environment of `pid`.
#[track_caller]
fn env_names(pid: u32) -> TestResult<BTreeSet<String>> {
    Ok(fs::read(format!("/proc/{pid}/environ"))?
        .split(|b| *b == 0)
        .filter_map(|kv| {
            let kv = String::from_utf8_lossy(kv);
            Some(kv.split_once('=')?.0.to_owned())
        })
        .collect())
}

/// The value of the variable `name` in the environment of `pid`, as bytes.
#[track_caller]
fn env_value(pid: u32, name: &str) -> TestResult<Option<Vec<u8>>> {
    let prefix = format!("{name}=");
    Ok(fs::read(format!("/proc/{pid}/environ"))?
        .split(|b| *b == 0)
        .find_map(|kv| kv.strip_prefix(prefix.as_bytes()).map(<[u8]>::to_vec)))
}

const SESSION_VARS: [&str; 8] = [
    "CLAUDECODE",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_FOO",
    "TIMESHARE_TEST_OTHER",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_PID",
    "TIMESHARE_SESSION",
    "TIMESHARE_TEST_ACCEPT_CLAUDE_PID",
];

#[test]
fn supervisor_and_child_get_no_session_env_and_supervisor_runs_in_root() -> TestResult {
    let name = "supervisor_and_child_get_no_session_env_and_supervisor_runs_in_root";
    if !in_helper(name) {
        let env: Vec<(&str, &str)> = SESSION_VARS
            .iter()
            .map(|k| match *k {
                "CLAUDE_CODE_MESSAGING_TOKEN" => (*k, "x"),
                "CLAUDE_FOO" => (*k, "y"),
                _ => (*k, "1"),
            })
            .collect();
        let (ok, out) = run_helper_with(name, &env)?;
        assert!(ok, "{out}");
        return Ok(());
    }
    for k in SESSION_VARS {
        assert!(std::env::var_os(k).is_some(), "the helper has {k}");
    }
    let dir = TempDir::new()?;
    let sup = Detached::spawn(&stand_in(dir.path())?)?;
    wait_exec(sup.0.pid, "sleep")?;
    let sp = spawner();
    // A service's own configured env is applied after the scrub.
    let mut l = launch(&["sleep", "1000"], dir.path());
    l.env.insert("CLAUDE_EXPLICIT".into(), "z".into());
    let child = Owned::spawn(&sp, &l, &dir.path().join("web.log"))?;
    wait_exec(child.pid(), "sleep")?;

    for pid in [sup.0.pid, child.pid()] {
        let names = env_names(pid)?;
        for k in SESSION_VARS {
            assert!(!names.contains(k), "pid {pid} has {k}");
        }
        assert!(names.contains("PATH"), "pid {pid} keeps the rest");
    }
    assert!(
        env_names(sup.0.pid)?.contains("TIMESHARE_STATE_DIR"),
        "the supervisor keeps the passed state dir"
    );
    assert!(
        env_names(child.pid())?.contains("CLAUDE_EXPLICIT"),
        "the plan env can set a CLAUDE variable"
    );
    assert_eq!(
        fs::read_link(format!("/proc/{}/cwd", sup.0.pid))?,
        Path::new("/")
    );
    assert_eq!(
        fs::read_link(format!("/proc/{}/cwd", child.pid()))?,
        dir.path().canonicalize()?,
        "the child keeps its plan cwd"
    );
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn spawn_dev_run_without_exe_is_an_error() -> TestResult {
    let spawner = LinuxSpawner {
        exe: None,
        state_dir: None,
    };
    let err = expect_err(spawner.spawn_dev_run(
        &ProjectId("demo-0123abcd".into()),
        &DevRunId("run-1".into()),
    ))?;
    assert!(
        err.to_string()
            .contains("cannot locate the timeshare binary"),
        "{err}"
    );
    Ok(())
}

#[test]
fn dev_run_gets_project_and_id_as_args() -> TestResult {
    let dir = TempDir::new()?;
    let run = Detached::spawn_dev_run(&stand_in(dir.path())?)?;
    wait_exec(run.0.pid, "sleep")?;

    assert_eq!(
        fs::read_to_string(dir.path().join("argv"))?,
        "__dev-up\ndemo-0123abcd\nrun-1\n",
    );
    Ok(())
}

#[test]
fn dev_run_is_its_own_session_leader() -> TestResult {
    let dir = TempDir::new()?;
    let run = Detached::spawn_dev_run(&stand_in(dir.path())?)?;
    let pid = run.0.pid;
    wait_exec(pid, "sleep")?;

    assert_eq!(LinuxIdentityProbe::new().probe(&run.0), ProbeResult::Same);
    let st = stat_of(pid)?;
    assert_eq!(st.sid, pid, "leads its own session");
    assert_eq!(st.pgid, pid);
    assert_eq!(st.tty, 0, "no controlling terminal");
    for fd in [0, 1, 2] {
        assert_eq!(fd_target(pid, fd)?, Path::new("/dev/null"), "fd {fd}");
    }
    assert_eq!(fs::read_link(format!("/proc/{pid}/cwd"))?, Path::new("/"));
    Ok(())
}

/// A helper process in its own process group, and the dev run it started. Both are killed
/// when this goes out of scope, so an early return of the test leaves nothing running.
struct HelperGroup {
    child: std::process::Child,
    dir: PathBuf,
}

impl Drop for HelperGroup {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "`Drop` cannot report an error; the group or the helper may be gone already, and the wait still reaps the helper"
    )]
    fn drop(&mut self) {
        // A helper that ended is reaped by `try_wait` (or was by the test), so its pid and
        // group are never signalled after they could be reused. A running one is not
        // reaped, so its pid stays ours.
        if matches!(self.child.try_wait(), Ok(None))
            && let Ok(pid) = nix_pid(self.child.id())
        {
            let _ = killpg(pid, Signal::SIGKILL);
        }
        let _ = self.child.wait();
        // The dev run is in its own session: the group kill does not reach it. `Detached`
        // signals it only when the probe proves the identity.
        if let Some(identity) = dev_run_in(&self.dir) {
            drop(Detached(identity));
        }
    }
}

/// The identity that the helper wrote to `dir`, if it did.
fn dev_run_in(dir: &Path) -> Option<ProcessIdentity> {
    let line = fs::read_to_string(dir.join("identity")).ok()?;
    let (pid, start) = line.split_once(' ')?;
    Some(ProcessIdentity {
        pid: pid.parse().ok()?,
        start_ticks: start.parse().ok()?,
        boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()?
            .trim()
            .to_owned(),
    })
}

/// The starter runs `up`, which can take a minute: the signal that a Ctrl+C or a closing
/// terminal sends to the group of the caller must not end it.
fn dev_run_survives_a_signal_to_the_parent_group(name: &str, sig: Signal) -> TestResult {
    const DIR: &str = "TIMESHARE_SPAWN_TEST_DIR";
    if in_helper(name) {
        let dir = PathBuf::from(std::env::var(DIR)?);
        // SAFETY: the helper has no other thread yet, and the default action is a plain
        // signal disposition that the stand-in inherits.
        unsafe { signal(sig, SigHandler::SigDfl) }?;
        let run = Detached::spawn_dev_run(&stand_in(&dir)?)?;
        let line = format!("{} {}", run.0.pid, run.0.start_ticks);
        fs::write(dir.join("identity.tmp"), line)?;
        fs::rename(dir.join("identity.tmp"), dir.join("identity"))?;
        thread::sleep(DEADLINE * 3);
        return Err("the helper was not stopped by the signal".into());
    }
    let dir = TempDir::new()?;
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(HELPER, name)
        .env(DIR, dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let mut helper = HelperGroup {
        child,
        dir: dir.path().to_path_buf(),
    };
    let run = wait_for("the identity of the dev run", || Ok(dev_run_in(dir.path())))?;
    let (pid, start) = (run.pid, run.start_ticks);
    wait_exec(pid, "sleep")?;

    killpg(nix_pid(helper.child.id())?, sig)?;
    let status = helper.child.wait()?;

    assert_eq!(status.signal(), Some(sig as i32), "{status:?}");
    assert!(alive(pid, start), "the dev run died with the group");
    Ok(())
}

#[test]
fn dev_run_survives_sigint_to_the_parent_group() -> TestResult {
    dev_run_survives_a_signal_to_the_parent_group(
        "dev_run_survives_sigint_to_the_parent_group",
        Signal::SIGINT,
    )
}

#[test]
fn dev_run_survives_sighup_to_the_parent_group() -> TestResult {
    dev_run_survives_a_signal_to_the_parent_group(
        "dev_run_survives_sighup_to_the_parent_group",
        Signal::SIGHUP,
    )
}

#[test]
fn dev_run_gets_no_session_env() -> TestResult {
    let name = "dev_run_gets_no_session_env";
    if !in_helper(name) {
        let env: Vec<(&str, &str)> = SESSION_VARS.iter().map(|k| (*k, "1")).collect();
        let (ok, out) = run_helper_with(name, &env)?;
        assert!(ok, "{out}");
        return Ok(());
    }
    for k in SESSION_VARS {
        assert!(std::env::var_os(k).is_some(), "the helper has {k}");
    }
    let dir = TempDir::new()?;
    let run = Detached::spawn_dev_run(&stand_in(dir.path())?)?;
    wait_exec(run.0.pid, "sleep")?;

    let names = env_names(run.0.pid)?;
    for k in SESSION_VARS {
        assert!(!names.contains(k), "the dev run has {k}");
    }
    assert!(names.contains("PATH"), "it keeps the rest");
    assert_eq!(
        env_value(run.0.pid, "TIMESHARE_STATE_DIR")?.as_deref(),
        Some(dir.path().as_os_str().as_encoded_bytes()),
        "it gets the passed state dir"
    );
    println!("{HELPER_OK}");
    Ok(())
}

#[test]
fn dev_run_leaves_no_zombie() -> TestResult {
    let dir = TempDir::new()?;
    let run = Detached::spawn_dev_run(&stand_in(dir.path())?)?;
    let pid = run.0.pid;
    wait_exec(pid, "sleep")?;
    kill(nix_pid(pid)?, Signal::SIGKILL)?;

    wait_for("the dev run to be reaped", || {
        Ok(stat(pid)
            .is_none_or(|s| s.start != run.0.start_ticks)
            .then_some(()))
    })
}

/// Only the supervisor has a notify to wait for: the dev run starter has none.
#[test]
fn dev_run_does_not_block_signals() -> TestResult {
    let usr1 = 1u64 << (Signal::SIGUSR1 as i32 - 1);
    let dir = TempDir::new()?;
    let run = Detached::spawn_dev_run(&stand_in(dir.path())?)?;
    wait_exec(run.0.pid, "sleep")?;

    assert_eq!(status_mask(run.0.pid, "SigBlk")? & usr1, 0);
    Ok(())
}
