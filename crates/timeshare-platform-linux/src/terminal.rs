use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nix::sys::termios::{
    LocalFlags, SetArg, SpecialCharacterIndices, Termios, tcgetattr, tcsetattr,
};
use nix::unistd::{read, write};
use std::collections::VecDeque;
use std::io;
use std::os::fd::{BorrowedFd, RawFd};
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use timeshare_app::ports::terminal::{Key, Terminal};

const ESC: u8 = 0x1b;
const ETX: u8 = 0x03;
/// How long the tail of an escape sequence may lag behind its ESC byte.
const ESC_TAIL_WAIT: Duration = Duration::from_millis(30);

/// The `dev` terminal: cbreak on the caller's terminal, inline, with no screen control.
#[derive(Debug)]
pub struct LinuxTerminal {
    input: RawFd,
    output: RawFd,
    saved: Mutex<Option<Termios>>,
    pending: Mutex<VecDeque<Key>>,
    escape_tail_wait: Duration,
}

impl LinuxTerminal {
    /// The process terminal: keys from stdin, output to stdout. All viewer output must go
    /// through `Terminal::write`, so that nothing else buffers stdout out of order.
    pub fn new() -> Self {
        Self::on(0, 1)
    }

    /// A terminal on one fd for both keys and output. A test seam: `dev` uses
    /// [`LinuxTerminal::new`].
    ///
    /// # Safety
    ///
    /// The terminal uses the number `fd` without owning it. For the life of the terminal
    /// the caller must not close `fd`, and `fd` must name only what the terminal may read
    /// from, write to and change the terminal modes of.
    #[must_use]
    pub unsafe fn with_fd(fd: RawFd) -> Self {
        Self::on(fd, fd)
    }

    fn on(input: RawFd, output: RawFd) -> Self {
        Self {
            input,
            output,
            saved: Mutex::new(None),
            pending: Mutex::new(VecDeque::new()),
            escape_tail_wait: ESC_TAIL_WAIT,
        }
    }

    /// Sets how long the tail of an escape sequence may lag behind its ESC byte (30 ms
    /// when not set). A test seam: a test sets a long wait, so that its late tail is
    /// always in time.
    #[must_use]
    pub fn escape_tail_wait(mut self, wait: Duration) -> Self {
        self.escape_tail_wait = wait;
        self
    }

    fn input_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the owner of the fd keeps it open for the life of this terminal.
        unsafe { BorrowedFd::borrow_raw(self.input) }
    }

    fn output_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: as for `input_fd`.
        unsafe { BorrowedFd::borrow_raw(self.output) }
    }

    fn saved(&self) -> MutexGuard<'_, Option<Termios>> {
        self.saved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn pending(&self) -> MutexGuard<'_, VecDeque<Key>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn input_ready(&self, timeout: Duration) -> io::Result<bool> {
        let timeout = PollTimeout::try_from(timeout).unwrap_or(PollTimeout::MAX);
        let mut fds = [PollFd::new(self.input_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, timeout) {
            Ok(n) => Ok(n > 0),
            Err(Errno::EINTR) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Waits briefly for the tail of an escape sequence, then throws away all input that
    /// is available, so the tail is not read as keys.
    fn discard_escape_tail(&self) -> io::Result<()> {
        let mut scratch = [0u8; 64];
        let mut wait = self.escape_tail_wait;
        while self.input_ready(wait)? {
            wait = Duration::ZERO;
            match read(self.input_fd(), &mut scratch) {
                Ok(n) if n > 0 => {}
                Err(Errno::EINTR) => {}
                _ => break,
            }
        }
        Ok(())
    }

    fn wait_writable(&self) -> io::Result<()> {
        let mut fds = [PollFd::new(self.output_fd(), PollFlags::POLLOUT)];
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) | Err(Errno::EINTR) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

impl Default for LinuxTerminal {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LinuxTerminal {
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "`drop` cannot return an error; a terminal that went away needs no restore"
        )]
        let _ = self.leave_cbreak();
    }
}

impl Terminal for LinuxTerminal {
    fn enter_cbreak(&self) -> io::Result<()> {
        let mut saved = self.saved();
        if saved.is_some() {
            return Ok(());
        }
        let original = tcgetattr(self.input_fd())?;
        let mut raw = original.clone();
        raw.local_flags
            .remove(LocalFlags::ICANON | LocalFlags::ECHO);
        raw.control_chars[SpecialCharacterIndices::VMIN as usize] = 1;
        raw.control_chars[SpecialCharacterIndices::VTIME as usize] = 0;
        set_termios(self.input_fd(), &raw)?;
        *saved = Some(original);
        Ok(())
    }

    fn leave_cbreak(&self) -> io::Result<()> {
        let mut saved = self.saved();
        if let Some(original) = saved.as_ref() {
            set_termios(self.input_fd(), original)?;
            // Cleared only after a successful restore, so a failed one can be retried.
            *saved = None;
        }
        Ok(())
    }

    fn read_key(&self, timeout: Duration) -> io::Result<Option<Key>> {
        let pending = self.pending().pop_front();
        if let Some(key) = pending {
            return Ok(Some(key));
        }
        if !self.input_ready(timeout)? {
            return Ok(None);
        }
        let mut buf = [0u8; 32];
        let n = match read(self.input_fd(), &mut buf) {
            Ok(n) => n,
            Err(Errno::EINTR | Errno::EAGAIN) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut keys = VecDeque::new();
        let mut escaped = false;
        for &byte in &buf[..n] {
            if byte == ESC {
                // The rest of the input belongs to the escape sequence.
                keys.push_back(Key::Other);
                escaped = true;
                break;
            }
            keys.push_back(decode(byte));
        }
        if escaped {
            self.discard_escape_tail()?;
        }
        let first = keys.pop_front();
        self.pending().extend(keys);
        Ok(first)
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() {
            match write(self.output_fd(), rest) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => rest = &rest[n..],
                Err(Errno::EINTR) => {}
                Err(Errno::EAGAIN) => self.wait_writable()?,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn run_pager(&self, path: &Path) -> io::Result<()> {
        let was_cbreak = self.saved().is_some();
        self.leave_cbreak()?;
        // Ctrl+C belongs to less (it stops following), not to the viewer.
        let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
        // SAFETY: SIG_IGN is async-signal-safe, and the previous action is put back below.
        let previous = unsafe { sigaction(Signal::SIGINT, &ignore) };
        let ran = Command::new("less")
            .args(["-R", "+F"])
            .arg(path)
            .status()
            .map(|_| ())
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    io::Error::new(io::ErrorKind::NotFound, "less not found")
                } else {
                    e
                }
            });
        if let Ok(previous) = previous {
            // SAFETY: `previous` is the action that `sigaction` returned.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "this puts back the SIGINT action that `sigaction` returned a moment ago; it can fail only for an invalid signal number"
            )]
            let _ = unsafe { sigaction(Signal::SIGINT, &previous) };
        }
        let entered = if was_cbreak {
            self.enter_cbreak()
        } else {
            Ok(())
        };
        ran.and(entered)
    }
}

fn set_termios(fd: BorrowedFd<'_>, termios: &Termios) -> io::Result<()> {
    loop {
        match tcsetattr(fd, SetArg::TCSANOW, termios) {
            Err(Errno::EINTR) => {}
            result => return result.map_err(io::Error::from),
        }
    }
}

fn decode(byte: u8) -> Key {
    match byte {
        b'1'..=b'9' => Key::Digit(byte - b'0'),
        b'a'..=b'z' | b'A'..=b'Z' => Key::Char(char::from(byte)),
        ETX => Key::CtrlC,
        _ => Key::Other,
    }
}
