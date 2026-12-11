//! The binary on a pty, with a terminal emulation of what it draws.
//!
//! The binary runs through a wrapper that reparents it (out from under any `claude`
//! ancestor of the test run, as in `detached`) and makes the pty its controlling terminal.
//! The wrapper writes the pid of the binary and its exit code into files. The test holds
//! the master side: it reads on a thread into a `vt100` screen and writes the keys.

use super::detached::{Detached, Seen};
use super::wait_for;
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::openpty;
use nix::sys::termios::{Termios, tcgetattr};
use std::fs;
use std::num::NonZeroU16;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use timeshare_app::testing::TestResult;

/// The size of the screen of a test: columns and rows.
pub(crate) const SIZE: (u16, u16) = (100, 30);
/// How long a text may take to show.
pub(crate) const SHOW: Duration = Duration::from_secs(20);

pub(crate) const CTRL_Q: &[u8] = b"\x11";
pub(crate) const CTRL_X: &[u8] = b"\x18";
pub(crate) const CTRL_C: &[u8] = b"\x03";
pub(crate) const ENTER: &[u8] = b"\r";

/// `python3 -I -c SCRIPT <dir> pty <binary> <args…>`: forks, and the parent exits at once.
/// The child waits until it is reparented, takes the terminal on its stdin as its own,
/// starts the binary, writes its pid to `<dir>/pid` and, when it ends, its code to
/// `<dir>/code` (negative: the signal that ended it) and the CPU time it used, in
/// milliseconds, to `<dir>/cpu`. In mode `pty-nohup` the binary blocks SIGHUP. In mode
/// `pty-piped` its stdout is a pipe, not the terminal: the bytes go to `<dir>/stdout`.
pub(crate) const SCRIPT: &str = r#"
import fcntl, os, resource, signal, subprocess, sys, termios, time
d, mode, argv = sys.argv[1], sys.argv[2], sys.argv[3:]
parent = os.getpid()
if os.fork():
    os._exit(0)
while os.getppid() == parent:
    time.sleep(0.005)
os.setsid()
fcntl.ioctl(0, termios.TIOCSCTTY, 0)
# A hang-up of the terminal must not end the wrapper before it writes the code.
signal.signal(signal.SIGHUP, signal.SIG_IGN)
# `pty-nohup`: the binary never gets SIGHUP; only the state of the terminal tells it.
def child():
    signal.signal(signal.SIGHUP, signal.SIG_DFL)
    if mode == "pty-nohup":
        signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGHUP])
piped = mode == "pty-piped"
p = subprocess.Popen(argv, preexec_fn=child, stdout=subprocess.PIPE if piped else None)
with open(d + "/pid.tmp", "w") as f:
    f.write(str(p.pid))
os.rename(d + "/pid.tmp", d + "/pid")
if piped:
    captured = p.communicate()[0]
    with open(d + "/stdout", "wb") as f:
        f.write(captured)
rc = p.wait()
# The end mark reaches the terminal after every byte the binary wrote; see END_MARK.
try:
    os.write(0, b"\x1b]7799;timeshare-pty-end\x07")
    open(d + "/mark", "w").close()
except OSError:
    pass
usage = resource.getrusage(resource.RUSAGE_CHILDREN)
with open(d + "/cpu", "w") as f:
    f.write(str(int((usage.ru_utime + usage.ru_stime) * 1000)))
with open(d + "/code.tmp", "w") as f:
    f.write(str(rc))
os.rename(d + "/code.tmp", d + "/code")
"#;

/// What [`SCRIPT`] writes to the terminal when the binary has ended, before `<dir>/code`
/// (and `<dir>/mark` when the write worked). An OSC that the screen ignores. The reader sees
/// it after every byte of the binary, so a screen that has it is complete.
const END_MARK: &[u8] = b"\x1b]7799;timeshare-pty-end\x07";

nix::ioctl_write_ptr_bad!(set_window_size, libc::TIOCSWINSZ, libc::winsize);
nix::ioctl_read_bad!(bytes_waiting, libc::FIONREAD, libc::c_int);

/// What the binary drew: every byte, and the screen they make.
struct Term {
    raw: Vec<u8>,
    parser: vt100::Parser,
}

fn size_of(columns: u16, rows: u16) -> TestResult<(NonZeroU16, NonZeroU16)> {
    let rows = NonZeroU16::new(rows).ok_or("a screen with no rows")?;
    let columns = NonZeroU16::new(columns).ok_or("a screen with no columns")?;
    Ok((rows, columns))
}

/// A running binary on a pty. Dropping it kills the binary if it still runs, only while it
/// is the process that was seen.
pub(crate) struct Pty {
    master: OwnedFd,
    /// Kept open: the master reads no hang-up, and the settings of the pty stay readable.
    slave: OwnedFd,
    term: Arc<Mutex<Term>>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    dir: TempDir,
    started: Instant,
    initial: Termios,
}

impl Pty {
    /// Starts `args` as a human of `world` on a screen of [`SIZE`]. `env` is added to the
    /// clean environment; `TERM` is set.
    #[track_caller]
    pub(crate) fn start(world: &Detached, args: &[&str], env: &[(&str, &str)]) -> TestResult<Self> {
        Self::start_in(world, args, env, SIZE)
    }

    #[track_caller]
    pub(crate) fn start_in(
        world: &Detached,
        args: &[&str],
        env: &[(&str, &str)],
        size: (u16, u16),
    ) -> TestResult<Self> {
        Self::start_with(world, "pty", args, env, size)
    }

    /// Like [`Pty::start`], but stdout of the binary is a pipe (as in `timeshare ls | cat`) and
    /// only stderr is the terminal. [`Pty::piped_stdout`] has what it wrote.
    #[track_caller]
    pub(crate) fn start_piped(
        world: &Detached,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> TestResult<Self> {
        Self::start_with(world, "pty-piped", args, env, SIZE)
    }

    /// The bytes that the binary wrote to its stdout pipe; call it after the binary ended.
    #[track_caller]
    pub(crate) fn piped_stdout(&self) -> TestResult<Vec<u8>> {
        Ok(fs::read(self.dir.path().join("stdout"))?)
    }

    /// Like [`Pty::start`], but the binary blocks SIGHUP: a hang-up of the terminal shows
    /// only in the state of the terminal.
    #[track_caller]
    pub(crate) fn start_without_hangup_signal(world: &Detached, args: &[&str]) -> TestResult<Self> {
        Self::start_with(world, "pty-nohup", args, &[], SIZE)
    }

    #[track_caller]
    fn start_with(
        world: &Detached,
        mode: &str,
        args: &[&str],
        env: &[(&str, &str)],
        size: (u16, u16),
    ) -> TestResult<Self> {
        Self::start_command(world.home.path(), size, |dir| {
            let mut cmd = world.command_with(SCRIPT, mode, args, dir);
            cmd.env("TERM", "xterm-256color").envs(env.iter().copied());
            cmd
        })
    }

    /// Runs the command that `make` builds on a pty. `make` gets the dir of the wrapper
    /// (inside `parent`) and returns the call of [`SCRIPT`] with that dir, its mode, the
    /// binary and its arguments, with the environment and the cwd of the test.
    #[track_caller]
    pub(crate) fn start_command(
        parent: &Path,
        (columns, rows): (u16, u16),
        make: impl FnOnce(&Path) -> std::process::Command,
    ) -> TestResult<Self> {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&size), None)?;
        // `openpty` leaves both ends open across exec: the binary would then hold the master,
        // and closing the master here would not hang the terminal up.
        for fd in [&pty.master, &pty.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }
        let initial = tcgetattr(&pty.master)?;
        let dir = TempDir::new_in(parent)?;
        let mut cmd = make(dir.path());
        cmd.stdin(Stdio::from(pty.slave.try_clone()?))
            .stdout(Stdio::from(pty.slave.try_clone()?))
            .stderr(Stdio::from(pty.slave.try_clone()?));
        let started = Instant::now();
        if !cmd.status()?.success() {
            return Err(format!("{cmd:?} did not start").into());
        }
        let (rows, cols) = size_of(columns, rows)?;
        let term = Arc::new(Mutex::new(Term {
            raw: Vec::new(),
            parser: vt100::Parser::new(rows, cols, 0),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (master, term, stop) = (
                pty.master.try_clone()?,
                Arc::clone(&term),
                Arc::clone(&stop),
            );
            std::thread::spawn(move || read_loop(&master, &term, &stop))
        };
        Ok(Self {
            master: pty.master,
            slave: pty.slave,
            term,
            stop,
            reader: Some(reader),
            dir,
            started,
            initial,
        })
    }

    fn term(&self) -> MutexGuard<'_, Term> {
        self.term
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The text of the screen, rows joined with a newline.
    pub(crate) fn screen(&self) -> String {
        self.term().parser.screen().contents()
    }

    /// The text of row `row` of the screen.
    pub(crate) fn row(&self, row: u16) -> String {
        let term = self.term();
        let (_, columns) = term.parser.screen().size();
        term.parser
            .screen()
            .rows(0, columns.get())
            .nth(usize::from(row))
            .unwrap_or_default()
    }

    /// Everything the binary wrote, as bytes.
    pub(crate) fn raw(&self) -> Vec<u8> {
        let raw = self.term().raw.clone();
        match rfind(&raw, END_MARK) {
            Some(at) => [&raw[..at], &raw[at + END_MARK.len()..]].concat(),
            None => raw,
        }
    }

    /// What the emulation says of the modes: (alternate screen, cursor hidden, mouse
    /// reporting on).
    pub(crate) fn modes(&self) -> (bool, bool, bool) {
        let term = self.term();
        let screen = term.parser.screen();
        (
            screen.alternate_screen(),
            screen.hide_cursor(),
            screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
        )
    }

    /// Sends `bytes` as typed.
    #[track_caller]
    pub(crate) fn send(&self, bytes: &[u8]) -> TestResult {
        let mut left = bytes;
        while !left.is_empty() {
            let n = nix::unistd::write(&self.master, left)?;
            left = &left[n..];
        }
        Ok(())
    }

    /// Waits until `ready` is true of the text of the screen, and fails with the screen.
    #[track_caller]
    pub(crate) fn wait_until(
        &self,
        what: &str,
        limit: Duration,
        ready: impl Fn(&str) -> bool,
    ) -> TestResult {
        if wait_for(limit, || ready(&self.screen())) {
            return Ok(());
        }
        Err(format!(
            "no {what} on the screen after {limit:?}\n{}\n-- the last bytes: {:?}",
            self.screen(),
            String::from_utf8_lossy(&tail(&self.raw(), 400))
        )
        .into())
    }

    /// Waits until `text` is on the screen.
    #[track_caller]
    pub(crate) fn wait_text(&self, text: &str) -> TestResult {
        self.wait_until(text, SHOW, |screen| screen.contains(text))
    }

    /// Closes both ends of the pty, as a terminal window that is closed: the reader stops
    /// and the screen keeps what it had.
    #[track_caller]
    pub(crate) fn hang_up(&mut self) -> TestResult {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            reader.join().map_err(|_| "the pty reader panicked")?;
        }
        let nothing = || -> TestResult<OwnedFd> { Ok(OwnedFd::from(fs::File::open("/dev/null")?)) };
        self.master = nothing()?;
        self.slave = nothing()?;
        Ok(())
    }

    /// The CPU time the binary used, in milliseconds; after it ended.
    #[track_caller]
    pub(crate) fn cpu_millis(&self) -> TestResult<u64> {
        Ok(fs::read_to_string(self.dir.path().join("cpu"))?
            .trim()
            .parse()?)
    }

    /// How long ago the binary was started.
    pub(crate) fn since_start(&self) -> Duration {
        self.started.elapsed()
    }

    /// The settings of the terminal before the binary started.
    pub(crate) fn initial_termios(&self) -> &Termios {
        &self.initial
    }

    /// The settings of the terminal.
    #[track_caller]
    pub(crate) fn termios(&self) -> TestResult<Termios> {
        Ok(tcgetattr(&self.master)?)
    }

    /// Gives the terminal the size `columns` x `rows`.
    #[track_caller]
    pub(crate) fn resize(&self, columns: u16, rows: u16) -> TestResult {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (r, c) = size_of(columns, rows)?;
        // SAFETY: the master is open and `size` is a valid `winsize`.
        unsafe {
            set_window_size(
                std::os::fd::AsRawFd::as_raw_fd(&self.master),
                &raw const size,
            )
        }?;
        self.term().parser.screen_mut().set_size(r, c);
        Ok(())
    }

    /// The binary as it is now, or `None` when it has ended.
    #[track_caller]
    pub(crate) fn process(&self) -> TestResult<Seen> {
        let file = self.dir.path().join("pid");
        if !wait_for(SHOW, || file.exists()) {
            return Err("the binary did not start".into());
        }
        let pid: u32 = fs::read_to_string(file)?.trim().parse()?;
        Ok(Seen::of(pid).ok_or("the binary is gone")?)
    }

    /// Sends the signal `name` (`TERM`, `HUP`) to the binary, while it is the process that
    /// was seen.
    #[track_caller]
    pub(crate) fn signal(&self, name: &str) -> TestResult {
        if !self.process()?.signal(name, false)? {
            return Err(format!("the binary is gone before SIG{name}").into());
        }
        Ok(())
    }

    /// Waits for the end of the binary and returns its exit code (negative: a signal). Then
    /// the screen has everything the binary wrote, unless the terminal was hung up.
    #[track_caller]
    pub(crate) fn exit_code(&self, limit: Duration) -> TestResult<i32> {
        let file = self.dir.path().join("code");
        if !wait_for(limit, || file.exists()) {
            return Err(format!("the binary did not end\n{}", self.screen()).into());
        }
        let marked = self.dir.path().join("mark").exists() && self.reader.is_some();
        if marked && !wait_for(limit, || rfind(&self.term().raw, END_MARK).is_some()) {
            return Err(format!("the end mark did not reach the screen\n{}", self.screen()).into());
        }
        Ok(fs::read_to_string(file)?.trim().parse()?)
    }

    /// Waits until no byte is left in the input of the terminal. The kernel hands a write to
    /// the master to the slave a moment later, so a first wait of up to 200 ms looks for the
    /// bytes to show (it ends at once when they do); if the binary has read them already, that
    /// first wait runs out and the second one ends at once. After it the input is empty, but
    /// the bytes may be read and not yet parsed: a test must not need more than that.
    #[track_caller]
    pub(crate) fn wait_input_taken(&self) -> TestResult {
        let failed = std::cell::Cell::new(None);
        let waiting = || {
            let mut waiting: libc::c_int = 0;
            // SAFETY: the slave is open and `waiting` is an int, as FIONREAD wants.
            let asked = unsafe {
                bytes_waiting(
                    std::os::fd::AsRawFd::as_raw_fd(&self.slave),
                    &raw mut waiting,
                )
            };
            match asked {
                Ok(_) => waiting,
                Err(e) => {
                    failed.set(Some(e));
                    // Both waits end at once.
                    1
                }
            }
        };
        wait_for(Duration::from_millis(200), || waiting() > 0);
        let taken = wait_for(SHOW, || failed.get().is_some() || waiting() == 0);
        if let Some(e) = failed.get() {
            return Err(format!("FIONREAD on the terminal failed: {e}").into());
        }
        if taken {
            return Ok(());
        }
        Err("the binary did not read its input".into())
    }

    /// Some thread of the binary named `name` waits for a file lock.
    pub(crate) fn thread_waits_on_a_lock(&self, name: &str) -> bool {
        let Ok(seen) = self.process() else {
            return false;
        };
        let Ok(tasks) = fs::read_dir(format!("/proc/{}/task", seen.pid())) else {
            return false;
        };
        tasks.flatten().any(|task| {
            let read = |file: &str| fs::read_to_string(task.path().join(file)).unwrap_or_default();
            read("comm").trim() == name && read("wchan").contains("lock_inode")
        })
    }

    /// The binary has ended.
    pub(crate) fn ended(&self) -> bool {
        self.dir.path().join("code").exists()
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if !self.ended()
            && let Ok(seen) = self.process()
        {
            seen.kill_now();
        }
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            eprintln!("the pty reader panicked");
        }
    }
}

fn read_loop(master: &OwnedFd, term: &Mutex<Term>, stop: &AtomicBool) {
    let mut buf = [0_u8; 8192];
    while !stop.load(Ordering::Relaxed) {
        let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
        if !matches!(poll(&mut fds, PollTimeout::from(20_u8)), Ok(n) if n > 0) {
            continue;
        }
        let Ok(n) = nix::unistd::read(master, &mut buf) else {
            return;
        };
        if n == 0 {
            return;
        }
        let mut term = term
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        term.raw.extend_from_slice(&buf[..n]);
        term.parser.process(&buf[..n]);
    }
}

/// The last `n` bytes of `bytes`.
pub(crate) fn tail(bytes: &[u8], n: usize) -> Vec<u8> {
    bytes[bytes.len().saturating_sub(n)..].to_vec()
}

/// The position of the last `needle` in `haystack`.
pub(crate) fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}
