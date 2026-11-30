//! `run_pager` with a stub `less` on PATH. The tests change process-wide state (PATH and the
//! SIGINT action), so each one holds `GLOBAL`.

use nix::pty::{OpenptyResult, openpty};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction, signal};
use nix::sys::termios::{LocalFlags, tcgetattr};
use nix::unistd::ttyname;
use std::fs;
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use tempfile::TempDir;
use timeshare_app::ports::terminal::Terminal;
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_platform_linux::terminal::LinuxTerminal;

static GLOBAL: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn set_path(path: &str) {
    // SAFETY: tests that touch PATH hold GLOBAL, and no other test thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };
}

/// Sets the default SIGINT action and gives the action that was set before.
#[track_caller]
fn default_sigint() -> TestResult<SigHandler> {
    // SAFETY: SIG_DFL is async-signal-safe.
    Ok(unsafe { signal(Signal::SIGINT, SigHandler::SigDfl) }?)
}

#[track_caller]
fn is_cbreak(p: &OpenptyResult) -> TestResult<bool> {
    Ok(!tcgetattr(&p.slave)?
        .local_flags
        .contains(LocalFlags::ICANON))
}

/// A `less` that records its argv, the terminal settings of `tty`, and its ignored signals.
struct Stub {
    dir: TempDir,
}

impl Stub {
    #[track_caller]
    fn new(tty: &Path) -> TestResult<Self> {
        let dir = TempDir::new()?;
        let script = dir.path().join("less");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" > '{d}/args'\nstty -a < '{tty}' > '{d}/stty' 2>&1\n\
                 grep '^SigIgn' /proc/$$/status > '{d}/sigign'\n",
                d = dir.path().display(),
                tty = tty.display()
            ),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        Ok(Self { dir })
    }

    fn on_path(&self) {
        set_path(&format!("{}:/usr/bin:/bin", self.dir.path().display()));
    }

    #[track_caller]
    fn file(&self, name: &str) -> TestResult<String> {
        Ok(fs::read_to_string(self.dir.path().join(name))?)
    }

    /// Whether SIGINT (signal 2, bit 1) was ignored while the stub ran.
    #[track_caller]
    fn sigint_ignored(&self) -> TestResult<bool> {
        let line = self.file("sigign")?;
        let hex = line
            .split_whitespace()
            .nth(1)
            .ok_or("the SigIgn line has a mask")?;
        Ok(u64::from_str_radix(hex, 16)? & (1 << 1) != 0)
    }

    /// Whether the terminal was in canonical mode (`icanon` rather than `-icanon`).
    #[track_caller]
    fn cooked(&self) -> TestResult<bool> {
        let stty = self.file("stty")?;
        let words: Vec<&str> = stty.split_whitespace().collect();
        Ok(words.contains(&"icanon") && !words.contains(&"-icanon"))
    }
}

#[track_caller]
fn tty_path(p: &OpenptyResult) -> TestResult<PathBuf> {
    Ok(ttyname(&p.slave)?)
}

#[test]
fn pager_runs_less_cooked_with_sigint_ignored_then_returns_to_cbreak() -> TestResult {
    let _g = lock();
    let p = openpty(None, None)?;
    let stub = Stub::new(&tty_path(&p)?)?;
    stub.on_path();
    default_sigint()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    assert!(is_cbreak(&p)?);

    term.run_pager(Path::new("/tmp/some.log"))?;

    assert_eq!(stub.file("args")?, "-R +F /tmp/some.log\n");
    assert!(
        stub.cooked()?,
        "the pager runs on a cooked terminal: {}",
        stub.file("stty")?
    );
    assert!(stub.sigint_ignored()?, "{}", stub.file("sigign")?);
    assert!(is_cbreak(&p)?, "cbreak is back after the pager");
    assert!(matches!(default_sigint()?, SigHandler::SigDfl));
    Ok(())
}

extern "C" fn custom_handler(_: i32) {}

#[test]
fn pager_restores_a_custom_sigint_handler() -> TestResult {
    let _g = lock();
    let p = openpty(None, None)?;
    let stub = Stub::new(&tty_path(&p)?)?;
    stub.on_path();
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    let action = SigAction::new(
        SigHandler::Handler(custom_handler),
        SaFlags::empty(),
        SigSet::empty(),
    );
    // SAFETY: the handler does nothing.
    unsafe { sigaction(Signal::SIGINT, &action) }?;

    term.run_pager(Path::new("/tmp/some.log"))?;

    let current = default_sigint()?;
    assert!(
        matches!(current, SigHandler::Handler(h) if h as *const () == custom_handler as *const ()),
        "the custom handler must come back, not SIG_DFL"
    );
    Ok(())
}

#[test]
fn missing_less_is_an_error_and_cbreak_stays() -> TestResult {
    let _g = lock();
    let p = openpty(None, None)?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    let empty = TempDir::new()?;
    set_path(&empty.path().display().to_string());

    let err = expect_err(term.run_pager(Path::new("/tmp/some.log")))?;

    assert_eq!(err.kind(), ErrorKind::NotFound);
    assert_eq!(err.to_string(), "less not found");
    assert!(is_cbreak(&p)?);
    Ok(())
}

#[test]
fn pager_leaves_a_cooked_terminal_cooked() -> TestResult {
    let _g = lock();
    let p = openpty(None, None)?;
    let stub = Stub::new(&tty_path(&p)?)?;
    stub.on_path();
    default_sigint()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };

    term.run_pager(Path::new("/tmp/some.log"))?;

    assert!(stub.cooked()?);
    assert!(!is_cbreak(&p)?, "the pager must not enter cbreak by itself");
    Ok(())
}
