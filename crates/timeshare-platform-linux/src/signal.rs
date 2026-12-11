use crate::identity::LinuxIdentityProbe;
use crate::procfs::{self, StatError};
use crate::spawn;
use nix::errno::Errno;
use nix::libc;
use nix::sys::signal::{SigSet, Signal, kill, killpg};
use nix::unistd::Pid;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};
use timeshare_app::ports::process::{
    ChildHandle, ProcessIdentityProbe, ProcessSignaller, SignalError,
};
use timeshare_app::runtime::StopSignal;
use timeshare_domain::process::{ProbeResult, ProcessIdentity, may_signal};

fn notify_set() -> SigSet {
    let mut set = SigSet::empty();
    set.add(Signal::SIGUSR1);
    set
}

/// Blocks the notify signal (SIGUSR1) in the calling thread. The spawner calls it
/// between fork and exec (`pthread_sigmask` is async-signal-safe), and the mask stays
/// over the exec: a notify that comes before the new supervisor handles the signal stays
/// pending and does not end the process.
pub(crate) fn block_notify() -> io::Result<()> {
    Ok(notify_set().thread_block()?)
}

/// Lets the notify signal (SIGUSR1) through again. A supervisor calls it once its handler
/// is set and before it starts a thread or a child, so a notify sent since the spawn is
/// then handled and nothing inherits the mask.
pub fn unblock_notify() -> io::Result<()> {
    Ok(notify_set().thread_unblock()?)
}

/// Sends signals with `kill`/`killpg`/`pidfd_send_signal`, only to identities the probe
/// proves `Same`.
#[derive(Clone, Debug)]
pub struct LinuxSignaller {
    probe: LinuxIdentityProbe,
}

impl LinuxSignaller {
    /// Signals only what `probe` proves `Same`.
    pub fn new(probe: LinuxIdentityProbe) -> Self {
        Self { probe }
    }

    fn signal_group(&self, c: &ChildHandle, sig: Signal) -> Result<(), SignalError> {
        // The recorded leader must lead its own group: pid == pgid, and the kernel agrees.
        if c.identity.pid != c.pgid {
            return Err(SignalError::Unproven);
        }
        let pgid = target(c.pgid)?;
        match self.probe.probe_stat(&c.identity) {
            (r, Some(stat)) if may_signal(r) && stat.pgid == c.pgid => sent(killpg(pgid, sig)),
            _ => Err(SignalError::Unproven),
        }
    }

    fn require_same(&self, s: &ProcessIdentity) -> Result<(), SignalError> {
        if may_signal(self.probe.probe_stat(s).0) {
            Ok(())
        } else {
            Err(SignalError::Unproven)
        }
    }

    /// Opens a pidfd before the probe, so a pid reused after the probe cannot receive
    /// the signal. Falls back to `kill` only when pidfd is missing (ENOSYS) or blocked
    /// (EPERM from seccomp). The one path of `notify_supervisor` and `terminate_supervisor`.
    fn signal_supervisor(&self, s: &ProcessIdentity, sig: Signal) -> Result<(), SignalError> {
        let pid = target(s.pid)?;
        let fd = match open_pidfd(pid) {
            Ok(fd) => fd,
            Err(Errno::ESRCH) => return Err(SignalError::Unproven),
            Err(e) => return Err(SignalError::Io(format!("pidfd_open {}: {e}", s.pid))),
        };
        self.require_same(s)?;
        sent(send(fd.as_ref(), pid, sig))
    }

    /// SIGKILL to our child `pid`. `Ok(false)` when it ended first.
    fn kill_child(&self, pid: u32, me: u32) -> Result<bool, SignalError> {
        let Some(identity) = self.probe.current(pid) else {
            return Ok(false);
        };
        let target = target(pid)?;
        let fd = match open_pidfd(target) {
            Ok(fd) => fd,
            Err(Errno::ESRCH) => return Ok(false),
            Err(e) => return Err(SignalError::Io(format!("pidfd_open {pid}: {e}"))),
        };
        match reprobe(self.probe.probe_stat(&identity), me) {
            Reprobe::Kill => sent(send(fd.as_ref(), target, Signal::SIGKILL)).map(|()| true),
            Reprobe::Ended => Ok(false),
            Reprobe::Refuse => Err(SignalError::Unproven),
        }
    }
}

/// A pid that `kill`/`killpg` treat as one process or group. 0 and negatives would
/// address the caller's own group or every process.
fn target(raw: u32) -> Result<Pid, SignalError> {
    spawn::positive_pid(raw).ok_or(SignalError::Unproven)
}

/// ESRCH after a `Same` probe means the target ended in between: nothing left to signal.
fn sent(r: nix::Result<()>) -> Result<(), SignalError> {
    match r {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(e) => Err(SignalError::Io(format!("signal failed: {e}"))),
    }
}

fn pidfd_open(pid: Pid) -> nix::Result<OwnedFd> {
    // SAFETY: pidfd_open takes two integers and returns a new fd or -1.
    let r = unsafe { libc::syscall(libc::SYS_pidfd_open, pid.as_raw(), 0 as libc::c_uint) };
    let fd = RawFd::try_from(Errno::result(r)?).map_err(|_| Errno::EBADF)?;
    // SAFETY: the kernel just returned this fd and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn pidfd_send_signal(fd: &OwnedFd, sig: Signal) -> nix::Result<()> {
    // SAFETY: a valid fd, a signal number, a null siginfo and zero flags.
    let r = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            sig as libc::c_int,
            std::ptr::null::<libc::siginfo_t>(),
            0 as libc::c_uint,
        )
    };
    Errno::result(r).map(drop)
}

/// A pidfd for `pid`, or `None` when pidfd is missing (ENOSYS) or blocked (EPERM from
/// seccomp). The caller then probes and falls back to `kill`.
fn open_pidfd(pid: Pid) -> nix::Result<Option<OwnedFd>> {
    match pidfd_open(pid) {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::ENOSYS | Errno::EPERM) => Ok(None),
        Err(e) => Err(e),
    }
}

fn send(fd: Option<&OwnedFd>, pid: Pid, sig: Signal) -> nix::Result<()> {
    match fd {
        Some(fd) => pidfd_send_signal(fd, sig),
        None => kill(pid, sig),
    }
}

/// Rounds of `kill_adopted`: each kill can adopt the killed process's children.
const ADOPTED_ROUNDS: usize = 16;
const DEATH_WAIT: Duration = Duration::from_secs(2);

/// What the re-probe right before a kill allows.
#[derive(Debug, PartialEq, Eq)]
enum Reprobe {
    Kill,
    Ended,
    Refuse,
}

/// Only a `Same` process whose ppid is still `me` may be killed.
fn reprobe((r, stat): (ProbeResult, Option<procfs::Stat>), me: u32) -> Reprobe {
    match (r, stat) {
        (r, Some(stat)) if may_signal(r) && stat.ppid == me => Reprobe::Kill,
        (ProbeResult::Gone, _) => Reprobe::Ended,
        _ => Reprobe::Refuse,
    }
}

/// The rounds of `kill_adopted`. `scan` lists live adopted pids, `kill` kills one
/// (`Ok(false)`: it ended first), `wait_dead` waits for the killed ones. Fails with
/// `Io` when adopted processes remain alive, or when the last round still killed some
/// (it may have adopted more).
fn kill_rounds(
    rounds: usize,
    mut scan: impl FnMut() -> Result<Vec<u32>, SignalError>,
    mut kill: impl FnMut(u32) -> Result<bool, SignalError>,
    mut wait_dead: impl FnMut(&[u32]),
) -> Result<(), SignalError> {
    let mut unproven = false;
    let mut exhausted = true;
    for _ in 0..rounds {
        let mut killed = Vec::new();
        for pid in scan()? {
            match kill(pid) {
                Ok(true) => killed.push(pid),
                Ok(false) => {}
                Err(SignalError::Unproven) => unproven = true,
                Err(e) => return Err(e),
            }
        }
        if killed.is_empty() {
            exhausted = false;
            break;
        }
        // A dead process's children are adopted before it turns zombie.
        wait_dead(&killed);
    }
    let left = scan()?;
    if exhausted || !left.is_empty() {
        return Err(SignalError::Io(format!(
            "adopted processes still alive: {left:?}"
        )));
    }
    if unproven {
        Err(SignalError::Unproven)
    } else {
        Ok(())
    }
}

/// Live children of `me` that are not main children.
fn adopted(me: u32) -> Result<Vec<u32>, SignalError> {
    let children =
        spawn::adopted_children(me).map_err(|e| SignalError::Io(format!("list /proc: {e}")))?;
    Ok(children
        .into_iter()
        .filter(|(_, stat)| !stat.is_dead())
        .map(|(pid, _)| pid)
        .collect())
}

/// Waits up to `DEATH_WAIT` until each of `pids` is a zombie or gone.
fn wait_dead(pids: &[u32]) {
    let deadline = Instant::now() + DEATH_WAIT;
    while Instant::now() < deadline
        && pids
            .iter()
            .any(|&p| procfs::read_stat(p).is_ok_and(|s| !s.is_dead()))
    {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Decides `group_empty` from `killpg(pgid, 0)` and a /proc scan that is true when no
/// member is alive. Anything unclear counts as not empty.
fn group_empty_from(exists: nix::Result<()>, mut no_live_member: impl FnMut() -> bool) -> bool {
    match exists {
        Err(Errno::ESRCH) => true,
        // Members exist but may be zombies only. Two scans must agree, so a process that
        // one scan misses while it changes group or starts does not count as empty.
        Ok(()) => no_live_member() && no_live_member(),
        // EPERM: a member exists that this user may not signal.
        Err(_) => false,
    }
}

fn no_live_member(pgid: u32) -> bool {
    let Ok(pids) = procfs::pids() else {
        return false;
    };
    pids.into_iter().all(|pid| match procfs::read_stat(pid) {
        Ok(stat) => stat.pgid != pgid || stat.is_dead(),
        Err(StatError::Missing) => true,
        Err(StatError::Unreadable) => false,
    })
}

impl ProcessSignaller for LinuxSignaller {
    fn terminate_group(&self, c: &ChildHandle, sig: StopSignal) -> Result<(), SignalError> {
        let sig = match sig {
            StopSignal::Term => Signal::SIGTERM,
            StopSignal::Int => Signal::SIGINT,
        };
        self.signal_group(c, sig)
    }

    fn kill_group(&self, c: &ChildHandle) -> Result<(), SignalError> {
        self.signal_group(c, Signal::SIGKILL)
    }

    /// Zombies are not members. Anything unclear counts as not empty.
    fn group_empty(&self, pgid: u32) -> bool {
        let Ok(group) = target(pgid) else {
            return false;
        };
        group_empty_from(killpg(group, None), || no_live_member(pgid))
    }

    /// SIGKILL to each adopted process: our child (ppid is this process) that is not the
    /// main child. Each one gets a pidfd, then a re-probe that must be `Same` with the
    /// ppid still ours. Repeats while a kill adopts more (the killed one's children).
    /// `Io` when adopted processes stay alive, so the caller retries. Else `Unproven`
    /// when some child could not be proven; the others are still killed.
    fn kill_adopted(&self) -> Result<(), SignalError> {
        let me = std::process::id();
        kill_rounds(
            ADOPTED_ROUNDS,
            || adopted(me),
            |pid| self.kill_child(pid, me),
            wait_dead,
        )
    }

    fn notify_supervisor(&self, s: &ProcessIdentity) -> Result<(), SignalError> {
        self.signal_supervisor(s, Signal::SIGUSR1)
    }

    fn terminate_supervisor(&self, s: &ProcessIdentity) -> Result<(), SignalError> {
        self.signal_supervisor(s, Signal::SIGTERM)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use timeshare_app::testing::TestResult;

    fn decide(exists: nix::Result<()>, scans: &[bool]) -> (bool, usize) {
        let calls = Cell::new(0);
        let empty = group_empty_from(exists, || {
            let i = calls.get();
            calls.set(i + 1);
            scans[i]
        });
        (empty, calls.get())
    }

    fn stat(ppid: u32) -> procfs::Stat {
        procfs::Stat {
            state: 'S',
            ppid,
            pgid: 9,
            start_ticks: 1,
            utime: 0,
            stime: 0,
            cutime: 0,
            cstime: 0,
            rss: 0,
        }
    }

    #[test]
    fn reprobe_kills_only_same_with_our_ppid() {
        assert_eq!(
            reprobe((ProbeResult::Same, Some(stat(10))), 10),
            Reprobe::Kill
        );
        assert_eq!(
            reprobe((ProbeResult::Same, Some(stat(1))), 10),
            Reprobe::Refuse
        );
        assert_eq!(
            reprobe((ProbeResult::Different, Some(stat(10))), 10),
            Reprobe::Refuse
        );
        assert_eq!(
            reprobe((ProbeResult::Unreadable, None), 10),
            Reprobe::Refuse
        );
        assert_eq!(reprobe((ProbeResult::Gone, None), 10), Reprobe::Ended);
    }

    #[test]
    fn kill_rounds_reports_survivors_after_the_last_round() -> TestResult {
        let kills = Cell::new(0);
        let r = kill_rounds(
            3,
            || Ok(vec![5]),
            |_| {
                kills.set(kills.get() + 1);
                Ok(true)
            },
            |_| {},
        );
        assert_eq!(kills.get(), 3);
        let Err(SignalError::Io(m)) = &r else {
            return Err(format!("expected Io, got {r:?}").into());
        };
        assert!(m.contains("[5]"), "{m}");
        Ok(())
    }

    #[test]
    fn kill_rounds_reports_a_child_it_may_not_kill() {
        let r = kill_rounds(3, || Ok(vec![7]), |_| Err(SignalError::Unproven), |_| {});
        assert!(matches!(r, Err(SignalError::Io(m)) if m.contains("[7]")));
    }

    #[test]
    fn kill_rounds_ok_when_no_adopted_child_is_left() {
        let scans = Cell::new(0);
        let scan = || {
            scans.set(scans.get() + 1);
            Ok(if scans.get() == 1 { vec![5] } else { vec![] })
        };
        assert_eq!(kill_rounds(3, scan, |_| Ok(true), |_| {}), Ok(()));
        let ended = kill_rounds(3, || Ok(vec![]), |_| Ok(false), |_| {});
        assert_eq!(ended, Ok(()));
    }

    #[test]
    fn no_such_group_is_empty_without_a_scan() {
        assert_eq!(decide(Err(Errno::ESRCH), &[]), (true, 0));
    }

    #[test]
    fn eperm_means_a_member_exists() {
        assert_eq!(decide(Err(Errno::EPERM), &[]), (false, 0));
        assert_eq!(decide(Err(Errno::EINVAL), &[]), (false, 0));
    }

    #[test]
    fn existing_group_is_empty_only_when_two_scans_agree() {
        assert_eq!(decide(Ok(()), &[true, true]), (true, 2));
        assert_eq!(decide(Ok(()), &[true, false]), (false, 2));
        assert_eq!(decide(Ok(()), &[false]), (false, 1));
    }
}
