//! Starting supervisors and service children, and reaping what the subreaper adopts.
//!
//! Two places reap, and a status must never be lost. The invariant: a main child (from
//! `spawn_child`) is reaped only by `wait_child`, with `wait4(pid)`. Every other child
//! is reaped only by `reap_adopted`, with `waitpid(pid, WNOHANG)` per pid that /proc
//! lists as our child, skipping main children. Nothing calls `waitpid(-1)`, so the main
//! child's status cannot go to the wrong caller, and its zombie keeps pinning the pgid
//! until the group signal is done. `spawn_child` records the pid while it holds the lock
//! that `reap_adopted` takes, so a child that exits at once is never mistaken for an
//! adopted one.

use crate::procfs::{self, Stat};
use crate::signal;
use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::pty::{PtyMaster, grantpt, posix_openpt, ptsname_r, unlockpt};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{Pid, setsid};
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use timeshare_app::ports::process::{
    ChildHandle, ExitInfo, ExitUsage, ProcessSpawner, ResolvedLaunch, SpawnError,
};
use timeshare_app::ports::session::env;
use timeshare_app::runtime::ChildStdin;
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::process::ProcessIdentity;

/// Whether `name` belongs to the caller's Claude Code session or to a test of it: every
/// `CLAUDE*` variable (including `CLAUDECODE` and the messaging token), `TIMESHARE_SESSION`
/// and every `TIMESHARE_TEST_*` variable. A supervisor or a service child serves
/// every session, so it must not carry the session that started it. Every other variable
/// (the state dir, the hidden knobs) is not session env and is inherited.
fn is_session_env(name: &std::ffi::OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name.starts_with(b"CLAUDE")
        || name == env::SESSION.as_bytes()
        || name.starts_with(b"TIMESHARE_TEST_")
}

/// Removes the session env of this process from `cmd`. Env set on `cmd` afterwards still
/// applies, so a service's own configured env (from `render_launch`) can set a `CLAUDE*`
/// variable on purpose.
fn remove_session_env(cmd: &mut Command) {
    for (name, _) in std::env::vars_os().filter(|(n, _)| is_session_env(n)) {
        cmd.env_remove(name);
    }
}

/// Pids of main children that `wait_child` has not reaped yet. Process-wide, like
/// `waitpid` itself.
static MAIN_CHILDREN: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

fn main_children() -> MutexGuard<'static, BTreeSet<u32>> {
    MAIN_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The children of `me` that are not main children (`kill_adopted` skips those), alive
/// or dead, each with its stat.
pub(crate) fn adopted_children(me: u32) -> io::Result<Vec<(u32, Stat)>> {
    // A copy, so that the lock is not held during the /proc scan.
    let main = main_children().clone();
    adopted_outside(&main, me)
}

fn adopted_outside(main: &BTreeSet<u32>, me: u32) -> io::Result<Vec<(u32, Stat)>> {
    Ok(procfs::pids()?
        .into_iter()
        .filter(|pid| !main.contains(pid))
        .filter_map(|pid| Some((pid, procfs::read_stat(pid).ok()?)))
        .filter(|(_, stat)| stat.ppid == me)
        .collect())
}

/// Starts supervisors (`exe __supervise <id>`), dev run starters (`exe __dev-up <project> <id>`)
/// and service children with `std::process`.
#[derive(Clone, Debug)]
pub struct LinuxSpawner {
    /// The timeshare binary that runs `__supervise` and `__dev-up`; `None` when it cannot be
    /// located.
    pub exe: Option<PathBuf>,
    /// The absolute state dir, set as `TIMESHARE_STATE_DIR` on each detached process; `None`
    /// leaves the inherited env as it is.
    pub state_dir: Option<PathBuf>,
}

impl LinuxSpawner {
    /// The current executable (if it can be located), and the state dir that is set now.
    /// A relative state dir is made absolute: the supervisor runs in `/`.
    pub fn new() -> Self {
        let state_dir = std::env::var(env::STATE_DIR)
            .ok()
            .map(|dir| std::path::absolute(&dir).unwrap_or_else(|_| dir.into()));
        Self {
            exe: std::env::current_exe().ok(),
            state_dir,
        }
    }
}

impl LinuxSpawner {
    /// Starts `exe args` in its own session, in `/`, with null stdio and without the
    /// session env, and returns its identity. `before_setsid` runs between fork and exec,
    /// so it may call only async-signal-safe functions. Not waited for: a detached thread
    /// reaps the child, so a long-lived caller (the MCP server) keeps no zombies.
    fn spawn_detached(
        &self,
        args: &[&str],
        before_setsid: fn() -> io::Result<()>,
    ) -> Result<ProcessIdentity, SpawnError> {
        let boot_id = boot_id()?;
        let exe = self
            .exe
            .as_ref()
            .ok_or_else(|| SpawnError::Io("cannot locate the timeshare binary".into()))?;
        let mut cmd = Command::new(exe);
        remove_session_env(&mut cmd);
        cmd.args(args)
            .current_dir("/")
            .envs(self.state_dir.iter().map(|dir| (env::STATE_DIR, dir)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: the closure runs between fork and exec and calls only `before_setsid`
        // (async-signal-safe by its contract), setsid, close_range, getrlimit and fcntl,
        // which are async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                before_setsid()?;
                setsid().map_err(io::Error::from)?;
                cloexec_from_3()
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| io_err(&format!("spawn {}", exe.display()), e))?;
        let identity = identify_or_kill(&mut child, &boot_id)?;
        // The child already runs: if no thread can start, a zombie is acceptable.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the thread only reaps the detached child (R60); its exit status has no reader, and a zombie is acceptable when no thread can start"
        )]
        let _ = std::thread::Builder::new()
            .name("reap-detached".into())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(identity)
    }
}

impl Default for LinuxSpawner {
    fn default() -> Self {
        Self::new()
    }
}

fn io_err(what: &str, e: impl std::fmt::Display) -> SpawnError {
    SpawnError::Io(format!("{what}: {e}"))
}

/// A pseudo-terminal for a child's stdin. `O_NOCTTY` on both ends: the supervisor is a
/// session leader without a terminal, and must not get this one as its controlling terminal.
fn open_terminal() -> Result<(PtyMaster, File), SpawnError> {
    let master = posix_openpt(OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC)
        .map_err(|e| io_err("open a pseudo-terminal", e))?;
    grantpt(&master).map_err(|e| io_err("grantpt", e))?;
    unlockpt(&master).map_err(|e| io_err("unlockpt", e))?;
    let name = ptsname_r(&master).map_err(|e| io_err("ptsname", e))?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(&name)
        .map_err(|e| io_err(&format!("open {name}"), e))?;
    Ok((master, slave))
}

/// Reads and drops what the child writes to its terminal, so that a write never blocks.
/// Ends with `EIO` once the last process that holds the slave side has closed it.
fn drain(mut master: PtyMaster) {
    let mut buf = [0_u8; 4096];
    loop {
        match master.read(&mut buf) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The stdin for a child. A terminal's master side is drained on its own thread, started
/// before the child so that a failure leaves no child behind.
fn child_stdin(mode: ChildStdin) -> Result<Stdio, SpawnError> {
    match mode {
        ChildStdin::Null => Ok(Stdio::null()),
        ChildStdin::Terminal => {
            let (master, slave) = open_terminal()?;
            std::thread::Builder::new()
                .name("drain-pty".into())
                .spawn(move || drain(master))
                .map_err(|e| io_err("start the terminal reader", e))?;
            Ok(Stdio::from(slave))
        }
    }
}

/// Ends a child we just started and takes its exit status, so that no zombie stays.
#[expect(
    clippy::let_underscore_must_use,
    reason = "the caller already returns the error that made the child useless; a kill of a child that already ended fails, and the wait still reaps it"
)]
fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The identity of a child we just started. It is not reaped, so its pid is not reused,
/// and the identity is valid before it execs: start ticks do not change at exec. A
/// child we cannot identify is killed and reaped, so none is left that no one can find.
fn identify_or_kill(child: &mut Child, boot_id: &str) -> Result<ProcessIdentity, SpawnError> {
    let pid = child.id();
    match procfs::read_stat(pid) {
        Ok(stat) => Ok(ProcessIdentity {
            pid,
            start_ticks: stat.start_ticks,
            boot_id: boot_id.to_owned(),
        }),
        Err(e) => {
            kill_and_reap(child);
            Err(io_err(&format!("read stat of {pid}"), format!("{e:?}")))
        }
    }
}

fn boot_id() -> Result<String, SpawnError> {
    procfs::read_boot_id().ok_or_else(|| SpawnError::Io("cannot read the boot id".into()))
}

/// `raw` as a pid that names one process or group: above 0 and in the range of `pid_t`.
pub(crate) fn positive_pid(raw: u32) -> Option<Pid> {
    i32::try_from(raw)
        .ok()
        .filter(|p| *p > 0)
        .map(Pid::from_raw)
}

fn pid_of(raw: u32) -> Result<Pid, SpawnError> {
    positive_pid(raw).ok_or_else(|| SpawnError::Io(format!("invalid pid {raw}")))
}

fn tv_ms(t: &libc::timeval) -> u64 {
    let secs = u64::try_from(t.tv_sec).unwrap_or(0);
    let micros = u64::try_from(t.tv_usec).unwrap_or(0);
    secs * 1000 + micros / 1000
}

/// CPU time and peak memory of the child that `wait4` reaped. `ru_maxrss` is in KiB.
fn exit_usage(r: &libc::rusage) -> ExitUsage {
    ExitUsage {
        cpu_ms: tv_ms(&r.ru_utime) + tv_ms(&r.ru_stime),
        max_rss_bytes: u64::try_from(r.ru_maxrss).unwrap_or(0) * 1024,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "nix `WaitStatus` is a foreign enum; only an exit and a kill by signal end the child, every other status is not an exit"
)]
fn exit_info(s: WaitStatus, usage: ExitUsage) -> Option<ExitInfo> {
    match s {
        WaitStatus::Exited(_, code) => Some(ExitInfo {
            code: Some(code),
            signal: None,
            usage: Some(usage),
        }),
        WaitStatus::Signaled(_, sig, _) => Some(ExitInfo {
            code: None,
            signal: Some(sig as i32),
            usage: Some(usage),
        }),
        _ => None,
    }
}

/// Marks every fd from 3 up close-on-exec, so no fd that a caller left inheritable (a
/// lock, a pipe someone waits on) reaches the new process. Runs between fork and exec,
/// so it uses only async-signal-safe calls: `close_range`, else (kernels before 5.11)
/// `fcntl` on each fd below the open-files limit. Reading /proc/self/fd would need
/// `opendir`, which allocates.
fn cloexec_from_3() -> io::Result<()> {
    // SAFETY: close_range takes three integers and touches only the fd table.
    let r = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if r == 0 {
        return Ok(());
    }
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes into the rlimit we own.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let top = libc::c_int::try_from(limit.rlim_cur).unwrap_or(libc::c_int::MAX);
    for fd in 3..top {
        // SAFETY: F_SETFD on an fd that is not open fails with EBADF and changes nothing.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(())
}

impl ProcessSpawner for LinuxSpawner {
    /// Not waited for: the caller may exit, and the supervisor records its own identity.
    /// A detached thread reaps it, so a long-lived caller (the MCP server) keeps no
    /// zombies. It runs in `/`, without the caller's session env, so it holds no
    /// checkout dir busy and names no session.
    fn spawn_supervisor(&self, id: &InstanceId) -> Result<ProcessIdentity, SpawnError> {
        // The caller records the supervisor when this spawn returns, so a notify can come
        // before the supervisor handles it.
        self.spawn_detached(&["__supervise", &id.0], signal::block_notify)
    }

    /// Like a supervisor: detached, in `/`, reaped by a thread. It blocks no signal: the
    /// starter has no notify to wait for.
    fn spawn_dev_run(
        &self,
        project: &ProjectId,
        id: &DevRunId,
    ) -> Result<ProcessIdentity, SpawnError> {
        self.spawn_detached(&["__dev-up", &project.0, &id.0], || Ok(()))
    }

    fn spawn_child(&self, l: &ResolvedLaunch, log: &Path) -> Result<ChildHandle, SpawnError> {
        let boot_id = boot_id()?;
        let (program, args) = l
            .argv
            .split_first()
            .ok_or_else(|| SpawnError::Io("empty argv".into()))?;
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| io_err(&format!("create {}", dir.display()), e))?;
        }
        // One O_APPEND fd for both streams: copy-truncate rotation relies on it.
        let out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|e| io_err(&format!("open {}", log.display()), e))?;
        let err = out
            .try_clone()
            .map_err(|e| io_err(&format!("dup {}", log.display()), e))?;
        let stdin = child_stdin(l.stdin)?;
        let mut cmd = Command::new(program);
        remove_session_env(&mut cmd);
        cmd.args(args)
            .current_dir(&l.cwd)
            .envs(&l.env)
            .stdin(stdin)
            .stdout(out)
            .stderr(err)
            .process_group(0);
        // SAFETY: the closure runs between fork and exec and calls only close_range,
        // getrlimit and fcntl, which are async-signal-safe.
        unsafe {
            cmd.pre_exec(cloexec_from_3);
        }
        let mut main = main_children();
        let mut child = cmd
            .spawn()
            .map_err(|e| io_err(&format!("spawn {program}"), e))?;
        let pid = child.id();
        main.insert(pid);
        drop(main);
        let identity = identify_or_kill(&mut child, &boot_id);
        if identity.is_err() {
            main_children().remove(&pid);
        }
        Ok(ChildHandle {
            identity: identity?,
            pgid: pid,
        })
    }

    fn wait_child(&self, c: &ChildHandle) -> Result<ExitInfo, SpawnError> {
        let pid = pid_of(c.identity.pid)?;
        loop {
            let mut status: libc::c_int = 0;
            // SAFETY: rusage is plain integers, so all zeroes is a valid value.
            let mut rusage: libc::rusage = unsafe { std::mem::zeroed() };
            // SAFETY: wait4 writes only into `status` and `rusage`, which we own and
            // which outlive the call.
            let r = unsafe { libc::wait4(pid.as_raw(), &raw mut status, 0, &raw mut rusage) };
            if r < 0 {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "nix `Errno` is a foreign enum with hundreds of values; only EINTR retries"
                )]
                match Errno::last() {
                    Errno::EINTR => continue,
                    e => return Err(io_err(&format!("wait {}", c.identity.pid), e)),
                }
            }
            if let Some(info) = WaitStatus::from_raw(pid, status)
                .ok()
                .and_then(|s| exit_info(s, exit_usage(&rusage)))
            {
                main_children().remove(&c.identity.pid);
                return Ok(info);
            }
        }
    }

    fn become_subreaper(&self) -> Result<(), SpawnError> {
        nix::sys::prctl::set_child_subreaper(true).map_err(|e| io_err("become subreaper", e))
    }

    fn reap_adopted(&self) -> Vec<u32> {
        let main = main_children();
        let me = std::process::id();
        let Ok(children) = adopted_outside(&main, me) else {
            return Vec::new();
        };
        children
            .into_iter()
            .filter(|(_, stat)| stat.is_dead())
            .map(|(pid, _)| pid)
            .filter(|&pid| {
                let Ok(p) = pid_of(pid) else {
                    return false;
                };
                matches!(
                    waitpid(p, Some(WaitPidFlag::WNOHANG)),
                    Ok(WaitStatus::Exited(..) | WaitStatus::Signaled(..))
                )
            })
            .collect()
    }
}
