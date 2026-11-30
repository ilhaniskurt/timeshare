//! The terminal of the viewer: raw mode, the alternate screen, mouse reports and a hidden
//! cursor. Every way out restores it, in reverse order: `Drop`, the panic hook (before the
//! message prints) and the end of the loop after a signal. The restore runs once.

use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::io::{self, Write};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::thread::{self, ThreadId};

/// Alternate screen, mouse reports (normal tracking, SGR coordinates), cursor hidden.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?25l";
/// The reverse of [`ENTER`].
const LEAVE: &[u8] = b"\x1b[?25h\x1b[?1006l\x1b[?1000l\x1b[?1049l";

static ACTIVE: AtomicBool = AtomicBool::new(false);
static MAIN: OnceLock<ThreadId> = OnceLock::new();
static HOOK: Once = Once::new();
/// What the hook saw of a panic on another thread: the thread's guard reports it.
static OTHER_PANIC: Mutex<Option<String>> = Mutex::new(None);

/// The terminal while the viewer owns it. Dropping it gives the terminal back.
pub(crate) struct Screen(());

impl Screen {
    /// Takes the terminal. The thread that calls this is the main thread of the viewer: a
    /// panic on it restores the terminal first.
    pub(crate) fn enter() -> io::Result<Self> {
        install_hook();
        MAIN.get_or_init(|| thread::current().id());
        enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        let screen = Self(());
        write_all(ENTER)?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

fn write_all(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

/// Gives the terminal back, once. Errors are dropped: the terminal may be gone already.
#[expect(
    clippy::let_underscore_must_use,
    reason = "a terminal that cannot be restored is gone (closed or hung up), and no one is left to tell"
)]
fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = write_all(LEAVE);
        let _ = disable_raw_mode();
    }
}

fn install_hook() {
    HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !ACTIVE.load(Ordering::SeqCst) {
                previous(info);
            } else if MAIN.get() == Some(&thread::current().id()) {
                restore();
                previous(info);
            } else if let Ok(mut slot) = OTHER_PANIC.lock() {
                *slot = Some(info.to_string());
            }
        }));
    });
}

/// What the hook saw of the last panic on a thread other than the main one, if the screen
/// is up. The text has the place and the message.
pub(crate) fn take_other_panic() -> Option<String> {
    OTHER_PANIC.lock().ok()?.take()
}
