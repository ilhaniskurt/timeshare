mod common;
#[path = "common/pid.rs"]
mod pid;

use common::KillOnDrop;
use pid::nix_pid;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use timeshare_app::ports::lock::{Lock, LockError, LockGuard};
use timeshare_app::ports::process::{
    ChildHandle, ProcessIdentityProbe, ProcessSignaller, SignalError,
};
use timeshare_app::runtime::StopSignal;
use timeshare_app::testing::TestResult;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::process::{ProbeResult, ProcessIdentity};
use timeshare_platform_linux::identity::LinuxIdentityProbe;
use timeshare_platform_linux::lock::FlockLock;
use timeshare_platform_linux::signal::LinuxSignaller;

#[track_caller]
fn spawn(mut make: impl FnMut() -> TestResult<Command>) -> TestResult<KillOnDrop> {
    for _ in 0..50 {
        match make()?.spawn() {
            Ok(c) => return Ok(KillOnDrop(c)),
            // A copied binary can be briefly busy while another test thread forks.
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("spawn: {e}").into()),
        }
    }
    Err("spawn: text file stayed busy".into())
}

#[track_caller]
fn sleep_bin() -> TestResult<PathBuf> {
    Ok(["/usr/bin/sleep", "/bin/sleep"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
        .ok_or("sleep binary")?)
}

#[track_caller]
fn sleep_cmd() -> TestResult<Command> {
    let mut c = Command::new(sleep_bin()?);
    c.arg("30");
    Ok(c)
}

/// A `sleep` that leads its own process group.
#[track_caller]
fn spawn_sleep() -> TestResult<KillOnDrop> {
    spawn(|| {
        let mut c = sleep_cmd()?;
        c.process_group(0);
        Ok(c)
    })
}

#[track_caller]
fn identity_of(probe: &LinuxIdentityProbe, child: &KillOnDrop) -> TestResult<ProcessIdentity> {
    Ok(probe
        .current(child.0.id())
        .ok_or("identity of live child")?)
}

fn handle(identity: ProcessIdentity) -> ChildHandle {
    let pgid = identity.pid;
    ChildHandle { identity, pgid }
}

fn state_of(pid: u32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    rest.split_whitespace().next()?.chars().next()
}

fn wait_for_zombie(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while state_of(pid) != Some('Z') {
        assert!(Instant::now() < deadline, "pid {pid} never became a zombie");
        thread::sleep(Duration::from_millis(10));
    }
}

#[track_caller]
fn still_running(child: &mut KillOnDrop) -> TestResult<bool> {
    Ok(child.0.try_wait()?.is_none())
}

fn signaller() -> LinuxSignaller {
    LinuxSignaller::new(LinuxIdentityProbe::new())
}

#[test]
fn current_identity_of_self() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let me = probe.current(std::process::id()).ok_or("own identity")?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    assert_eq!(me.pid, std::process::id());
    assert!(me.start_ticks > 0);
    assert_eq!(me.boot_id, boot.trim());
    assert_eq!(probe.probe(&me), ProbeResult::Same);
    Ok(())
}

#[test]
fn probe_same_for_live_child() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let child = spawn_sleep()?;
    let id = identity_of(&probe, &child)?;
    assert_eq!(probe.probe(&id), ProbeResult::Same);
    Ok(())
}

#[test]
fn probe_gone_after_exit_and_reap() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let mut child = spawn_sleep()?;
    let id = identity_of(&probe, &child)?;
    child.0.kill()?;
    child.0.wait()?;
    assert_eq!(probe.probe(&id), ProbeResult::Gone);
    Ok(())
}

#[test]
fn zombie_probes_gone() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let mut child = spawn_sleep()?;
    let id = identity_of(&probe, &child)?;
    nix::sys::signal::kill(nix_pid(id.pid)?, nix::sys::signal::Signal::SIGKILL)?;
    wait_for_zombie(id.pid);
    assert_eq!(probe.probe(&id), ProbeResult::Gone);
    assert_eq!(probe.current(id.pid), None);
    child.0.wait()?;
    Ok(())
}

#[test]
fn probe_different_for_fabricated_start_ticks() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let child = spawn_sleep()?;
    let mut id = identity_of(&probe, &child)?;
    id.start_ticks += 1;
    assert_eq!(probe.probe(&id), ProbeResult::Different);
    Ok(())
}

#[test]
fn probe_reports_gone_for_other_boot_id() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let child = spawn_sleep()?;
    let mut id = identity_of(&probe, &child)?;
    id.boot_id = "00000000-0000-0000-0000-000000000000".into();
    assert_eq!(probe.probe(&id), ProbeResult::Gone);
    Ok(())
}

#[test]
fn comm_with_parens_and_spaces_parses() -> TestResult {
    let dir = tempfile::tempdir()?;
    let odd = dir.path().join("a) b");
    // Not sleep: a multicall coreutils binary exits at once under another name.
    let shell = std::fs::canonicalize("/bin/sh")?;
    std::fs::copy(shell, &odd)?;
    let probe = LinuxIdentityProbe::new();
    let mut child = spawn(|| {
        let mut c = Command::new(&odd);
        c.args(["-c", "read x"]).stdin(Stdio::piped());
        Ok(c)
    })?;
    // A vfork-based spawn can return before execve sets the new comm.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", child.0.id()))?;
        if comm.trim_end() == "a) b" {
            break;
        }
        assert!(Instant::now() < deadline, "comm stayed {comm:?}");
        thread::sleep(Duration::from_millis(5));
    }
    let id = identity_of(&probe, &child)?;
    assert!(id.start_ticks > 0);
    assert_eq!(probe.probe(&id), ProbeResult::Same);
    assert!(still_running(&mut child)?);
    Ok(())
}

#[test]
fn leader_outside_its_own_group_is_unproven() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    // Stays in the test's process group, so its pgid is not its pid.
    let mut child = spawn(sleep_cmd)?;
    let h = handle(identity_of(&probe, &child)?);
    assert_eq!(probe.probe(&h.identity), ProbeResult::Same);
    assert_eq!(
        s.terminate_group(&h, StopSignal::Term),
        Err(SignalError::Unproven)
    );
    assert_eq!(s.kill_group(&h), Err(SignalError::Unproven));
    assert!(still_running(&mut child)?);
    Ok(())
}

#[test]
fn signaller_refuses_unproven() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut child = spawn_sleep()?;
    let mut id = identity_of(&probe, &child)?;
    id.start_ticks += 1;
    let forged = handle(id.clone());
    assert_eq!(
        s.terminate_group(&forged, StopSignal::Term),
        Err(SignalError::Unproven)
    );
    assert_eq!(s.kill_group(&forged), Err(SignalError::Unproven));
    assert_eq!(s.notify_supervisor(&id), Err(SignalError::Unproven));
    // kill_adopted kills every child of the calling process, so tests/spawn.rs runs it
    // only in a helper process.
    assert!(still_running(&mut child)?);
    Ok(())
}

#[test]
fn pgid_mismatch_is_unproven() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut a = spawn_sleep()?;
    let mut b = spawn_sleep()?;
    let wrong = ChildHandle {
        identity: identity_of(&probe, &a)?,
        pgid: b.0.id(),
    };
    assert_eq!(
        s.terminate_group(&wrong, StopSignal::Term),
        Err(SignalError::Unproven)
    );
    assert_eq!(s.kill_group(&wrong), Err(SignalError::Unproven));
    assert!(still_running(&mut a)?);
    assert!(still_running(&mut b)?);
    Ok(())
}

#[test]
fn term_then_group_empty() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut child = spawn_sleep()?;
    let h = handle(identity_of(&probe, &child)?);
    assert!(!s.group_empty(h.pgid));
    s.terminate_group(&h, StopSignal::Term)?;
    let status = child.0.wait()?;
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert!(s.group_empty(h.pgid));
    Ok(())
}

#[test]
fn group_empty_ignores_zombie_members() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut child = spawn_sleep()?;
    let h = handle(identity_of(&probe, &child)?);
    s.kill_group(&h)?;
    wait_for_zombie(h.identity.pid);
    assert!(s.group_empty(h.pgid));
    let status = child.0.wait()?;
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    Ok(())
}

#[test]
fn notify_supervisor_sends_sigusr1() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut child = spawn_sleep()?;
    s.notify_supervisor(&identity_of(&probe, &child)?)?;
    let status = child.0.wait()?;
    assert_eq!(status.signal(), Some(libc::SIGUSR1));
    Ok(())
}

#[test]
fn terminate_supervisor_sends_sigterm() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut child = spawn_sleep()?;
    s.terminate_supervisor(&identity_of(&probe, &child)?)?;
    let status = child.0.wait()?;
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    Ok(())
}

#[test]
fn terminate_supervisor_sends_nothing_to_an_identity_that_is_not_proven() -> TestResult {
    let probe = LinuxIdentityProbe::new();
    let s = signaller();
    let mut child = spawn_sleep()?;
    let proven = identity_of(&probe, &child)?;
    let mut wrong_start = proven.clone();
    wrong_start.start_ticks += 1;
    let mut wrong_boot = proven;
    wrong_boot.boot_id = "another-boot".into();

    assert_eq!(
        s.terminate_supervisor(&wrong_start),
        Err(SignalError::Unproven)
    );
    assert_eq!(
        s.terminate_supervisor(&wrong_boot),
        Err(SignalError::Unproven)
    );
    assert!(still_running(&mut child)?);
    Ok(())
}

/// Takes the lock on another thread, then takes it here, and checks that this second
/// holder gets it only after the first guard drops.
#[track_caller]
fn assert_second_holder_waits(
    take: fn(&FlockLock) -> Result<LockGuard, LockError>,
    root: &Path,
) -> TestResult {
    let first = FlockLock::new(root.to_path_buf());
    let second = FlockLock::new(root.to_path_buf());
    let released = Arc::new(AtomicBool::new(false));
    let (held_tx, held_rx) = mpsc::channel();
    let holder = {
        let released = Arc::clone(&released);
        thread::spawn(move || -> TestResult {
            let guard = take(&first)?;
            held_tx.send(())?;
            thread::sleep(Duration::from_millis(300));
            released.store(true, Ordering::SeqCst);
            drop(guard);
            Ok(())
        })
    };
    held_rx.recv()?;
    let _guard = take(&second)?;
    assert!(
        released.load(Ordering::SeqCst),
        "second holder got the lock while the first still held it"
    );
    holder.join().map_err(|_| "worker thread panicked")?
}

fn project() -> ProjectId {
    ProjectId("web-0123abcd".into())
}

#[test]
fn flock_contention_blocks_second_holder() -> TestResult {
    let dir = tempfile::tempdir()?;
    assert_second_holder_waits(Lock::ports, dir.path())?;
    assert_second_holder_waits(|l| l.project(&project()), dir.path())?;
    assert!(dir.path().join("ports.lock").exists());
    assert!(dir.path().join("projects/web-0123abcd.lock").exists());
    Ok(())
}

#[test]
fn sessions_lock_blocks_second_holder() -> TestResult {
    let dir = tempfile::tempdir()?;
    assert_second_holder_waits(Lock::sessions, dir.path())?;
    assert!(dir.path().join("sessions.lock").exists());
    Ok(())
}

#[track_caller]
fn mode(p: &Path) -> TestResult<u32> {
    Ok(std::fs::metadata(p)?.permissions().mode() & 0o777)
}

#[test]
fn lock_files_and_dirs_are_private() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("state");
    let lock = FlockLock::new(root.clone());
    drop(lock.project(&project())?);
    drop(lock.ports()?);
    assert_eq!(mode(&root)?, 0o700);
    assert_eq!(mode(&root.join("projects"))?, 0o700);
    assert_eq!(mode(&root.join("projects/web-0123abcd.lock"))?, 0o600);
    assert_eq!(mode(&root.join("ports.lock"))?, 0o600);
    Ok(())
}

#[test]
fn project_ids_that_escape_the_lock_dir_are_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let lock = FlockLock::new(dir.path().to_path_buf());
    for bad in ["../x", "a/b", "..", "a\0b", "a..b", ""] {
        assert!(lock.project(&ProjectId(bad.into())).is_err(), "{bad:?}");
    }
    assert!(!dir.path().join("x.lock").exists());
    assert!(!dir.path().join("projects/.lock").exists());
    assert!(!dir.path().join("projects/a..b.lock").exists());
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "taken again")]
fn same_thread_reentry_panics_in_debug() {
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let lock = FlockLock::new(dir.path().to_path_buf());
    let Ok(_g) = lock.ports() else {
        return;
    };
    let _h = lock.ports();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "while the sessions lock is held")]
fn wrong_order_panics_in_debug() {
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let lock = FlockLock::new(dir.path().to_path_buf());
    let Ok(_g) = lock.sessions() else {
        return;
    };
    let _h = lock.project(&project());
}
