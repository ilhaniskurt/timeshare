//! `LinuxTerminal` against a pty: the tests pass the slave fd.

use nix::fcntl::OFlag;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::openpty;
use nix::sys::termios::{
    InputFlags, LocalFlags, OutputFlags, SetArg, Termios, tcgetattr, tcsetattr,
};
use nix::unistd::{dup, dup2, pipe, pipe2, read, write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::time::Duration;
use timeshare_app::ports::terminal::{Key, Terminal};
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_platform_linux::terminal::LinuxTerminal;

const WAIT: Duration = Duration::from_millis(500);
/// For a step that another thread must do first.
const LONG: Duration = Duration::from_secs(20);

struct Pty {
    master: OwnedFd,
    slave: OwnedFd,
}

#[track_caller]
fn pty() -> TestResult<Pty> {
    let p = openpty(None, None)?;
    Ok(Pty {
        master: p.master,
        slave: p.slave,
    })
}

#[track_caller]
fn termios(fd: &OwnedFd) -> TestResult<Termios> {
    Ok(tcgetattr(fd)?)
}

#[track_caller]
fn readable(fd: &OwnedFd, ms: u16) -> TestResult<bool> {
    let mut fds = [PollFd::new(fd.as_fd(), PollFlags::POLLIN)];
    Ok(poll(&mut fds, PollTimeout::from(ms))? == 1)
}

#[test]
fn cbreak_keeps_opost_and_isig() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    let t = termios(&p.slave)?;
    assert!(!t.local_flags.contains(LocalFlags::ICANON));
    assert!(!t.local_flags.contains(LocalFlags::ECHO));
    assert!(t.local_flags.contains(LocalFlags::ISIG));
    assert!(t.output_flags.contains(OutputFlags::OPOST));
    assert!(t.input_flags.contains(InputFlags::ICRNL));
    term.leave_cbreak()?;
    Ok(())
}

#[test]
fn restores_termios_on_drop() -> TestResult {
    let p = pty()?;
    let before = termios(&p.slave)?;
    {
        // SAFETY: `p` keeps the fd open and outlives `term`.
        let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
        term.enter_cbreak()?;
        assert_ne!(termios(&p.slave)?, before);
    }
    assert_eq!(termios(&p.slave)?, before);
    Ok(())
}

#[test]
fn leave_cbreak_restores_termios() -> TestResult {
    let p = pty()?;
    let before = termios(&p.slave)?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    term.leave_cbreak()?;
    assert_eq!(termios(&p.slave)?, before);
    Ok(())
}

#[test]
fn reads_digit_key() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    write(&p.master, b"3")?;
    assert_eq!(term.read_key(WAIT)?, Some(Key::Digit(3)));
    Ok(())
}

#[test]
fn decodes_letters_and_other_bytes() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    for (byte, key) in [
        (b'q', Key::Char('q')),
        (b'L', Key::Char('L')),
        (b'0', Key::Other),
        (b' ', Key::Other),
    ] {
        write(&p.master, &[byte])?;
        assert_eq!(term.read_key(WAIT)?, Some(key), "byte {byte:#x}");
    }
    Ok(())
}

#[test]
fn ctrl_c_byte_decodes_as_ctrl_c_when_isig_is_off() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    // With ISIG on, the kernel turns 0x03 into SIGINT and it never reaches read_key.
    let mut t = termios(&p.slave)?;
    t.local_flags.remove(LocalFlags::ISIG);
    tcsetattr(&p.slave, SetArg::TCSANOW, &t)?;
    write(&p.master, &[0x03])?;
    assert_eq!(term.read_key(WAIT)?, Some(Key::CtrlC));
    Ok(())
}

#[test]
fn escape_sequence_is_other() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    write(&p.master, b"\x1b[A")?;
    assert_eq!(term.read_key(WAIT)?, Some(Key::Other));
    assert_eq!(term.read_key(Duration::from_millis(50))?, None);
    Ok(())
}

#[test]
fn read_key_times_out_with_none() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    assert_eq!(term.read_key(Duration::from_millis(20))?, None);
    Ok(())
}

#[test]
fn not_a_tty_is_an_error() -> TestResult {
    let (r, _w) = pipe()?;
    // SAFETY: `r` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(r.as_raw_fd()) };
    let err = expect_err(term.enter_cbreak())?;
    assert_eq!(err.raw_os_error(), Some(libc::ENOTTY));
    Ok(())
}

#[test]
fn no_escape_sequences_written() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    term.write(b"x")?;
    term.leave_cbreak()?;

    assert!(readable(&p.master, 500)?);
    let mut buf = [0u8; 64];
    let n = read(&p.master, &mut buf)?;
    assert_eq!(&buf[..n], b"x");
    assert!(!readable(&p.master, 100)?, "nothing else may be written");
    Ok(())
}

#[test]
fn escape_then_a_separate_tail_is_one_other_key() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    write(&p.master, b"\x1b")?;
    write(&p.master, b"5~")?;
    assert_eq!(term.read_key(WAIT)?, Some(Key::Other));
    // The tail must not turn into Digit(5).
    assert_eq!(term.read_key(Duration::from_millis(50))?, None);
    Ok(())
}

#[test]
fn long_escape_payload_is_one_other_key() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    write(&p.master, b"\x1b[1;5A12345678901234567890")?;
    assert_eq!(term.read_key(WAIT)?, Some(Key::Other));
    assert_eq!(term.read_key(Duration::from_millis(50))?, None);
    Ok(())
}

#[test]
fn escape_tail_arriving_late_is_not_read_as_keys() -> TestResult {
    let p = pty()?;
    // The read ends when the tail arrives, so the long wait costs no time. With the
    // default 30 ms, a writer thread that is scheduled late would miss the wait.
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) }.escape_tail_wait(LONG);
    term.enter_cbreak()?;
    write(&p.master, b"\x1b")?;
    std::thread::scope(|s| -> TestResult {
        let writer = s.spawn(|| -> TestResult {
            std::thread::sleep(Duration::from_millis(20));
            write(&p.master, b"5~")?;
            Ok(())
        });
        assert_eq!(term.read_key(LONG)?, Some(Key::Other));
        writer.join().map_err(|_| "writer thread panicked")?
    })?;
    assert_eq!(term.read_key(Duration::from_millis(100))?, None);
    Ok(())
}

#[test]
fn type_ahead_keys_are_not_dropped() -> TestResult {
    let p = pty()?;
    // SAFETY: `p` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(p.slave.as_raw_fd()) };
    term.enter_cbreak()?;
    write(&p.master, b"3q4")?;
    assert_eq!(term.read_key(WAIT)?, Some(Key::Digit(3)));
    assert_eq!(term.read_key(WAIT)?, Some(Key::Char('q')));
    assert_eq!(term.read_key(WAIT)?, Some(Key::Digit(4)));
    assert_eq!(term.read_key(Duration::from_millis(20))?, None);
    Ok(())
}

#[test]
fn a_failed_restore_keeps_the_saved_termios_for_a_retry() -> TestResult {
    let p = pty()?;
    let before = termios(&p.slave)?;
    let mut fd = dup(&p.slave)?;
    // SAFETY: `fd` outlives `term`, and names the pty or the pipe of this test only.
    let term = unsafe { LinuxTerminal::with_fd(fd.as_raw_fd()) };
    term.enter_cbreak()?;
    assert_ne!(termios(&p.slave)?, before);

    // Point the same fd number at a pipe: tcsetattr fails with ENOTTY.
    let (r, _w) = pipe()?;
    dup2(&r, &mut fd)?;
    assert!(term.leave_cbreak().is_err());

    dup2(&p.slave, &mut fd)?;
    term.leave_cbreak()?;
    assert_eq!(termios(&p.slave)?, before);
    Ok(())
}

#[test]
fn errors_other_than_not_a_tty_pass_through() -> TestResult {
    // An fd number that is not open: EBADF.
    // SAFETY: nothing opens fd 9999 in this test, so the terminal only gets EBADF.
    let term = unsafe { LinuxTerminal::with_fd(9999) };
    let err = expect_err(term.enter_cbreak())?;
    assert_eq!(err.raw_os_error(), Some(libc::EBADF));
    Ok(())
}

#[test]
fn write_waits_when_a_non_blocking_pipe_is_full() -> TestResult {
    let (r, w) = pipe2(OFlag::O_NONBLOCK)?;
    // SAFETY: `w` keeps the fd open and outlives `term`.
    let term = unsafe { LinuxTerminal::with_fd(w.as_raw_fd()) };
    let data = vec![b'x'; 256 * 1024];
    std::thread::scope(|s| -> TestResult {
        let writer = s.spawn(|| term.write(&data));
        std::thread::sleep(Duration::from_millis(50));
        let mut got = 0;
        let mut buf = [0u8; 8192];
        while got < data.len() {
            assert!(readable(&r, 2000)?, "the writer stalled at {got} bytes");
            got += read(&r, &mut buf)?;
        }
        writer.join().map_err(|_| "writer thread panicked")??;
        Ok(())
    })
}
