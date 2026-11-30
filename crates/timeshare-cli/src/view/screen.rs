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
/// What the hook saw of the last panic on a thread other than the main one, with that
/// thread: only its own guard may take it.
static OTHER_PANIC: Mutex<Option<(ThreadId, String)>> = Mutex::new(None);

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
                *slot = Some((thread::current().id(), info.to_string()));
            }
        }));
    });
}

/// What the hook saw of the panic that is being caught on this thread, if the screen is up:
/// the place and the message. A text of another thread stays where it is and is never given
/// as the cause of this one.
pub(crate) fn take_other_panic() -> Option<String> {
    let mut slot = OTHER_PANIC.lock().ok()?;
    if slot.as_ref()?.0 != thread::current().id() {
        return None;
    }
    slot.take().map(|(_, text)| text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[expect(
        clippy::panic,
        reason = "the hook is tested with a real panic, which runs it"
    )]
    fn boom(text: &'static str) {
        panic!("{text}");
    }

    /// Panics on a new thread, catches it there and takes the text: what the guard of a
    /// worker thread sees.
    fn caught_on_a_thread(text: &'static str) -> Result<Option<String>, String> {
        thread::spawn(move || {
            let caught = catch_unwind(AssertUnwindSafe(|| boom(text)));
            assert!(caught.is_err());
            take_other_panic()
        })
        .join()
        .map_err(|_| "the thread panicked outside its guard".to_owned())
    }

    fn screen_up() {
        MAIN.get_or_init(|| thread::current().id());
        install_hook();
        ACTIVE.store(true, Ordering::SeqCst);
    }

    /// A real panic on another thread, with the screen up: the hook keeps the text for that
    /// thread and prints nothing.
    #[test]
    fn the_hook_keeps_the_panic_of_another_thread_for_that_thread() -> Result<(), String> {
        screen_up();

        let text = caught_on_a_thread("first cause")?;

        ACTIVE.store(false, Ordering::SeqCst);
        let text = text.ok_or("the hook kept no text for the thread")?;
        assert!(text.contains("first cause"), "{text}");
        assert_eq!(take_other_panic(), None, "taken once");
        Ok(())
    }

    #[test]
    fn a_text_that_nobody_took_is_not_the_cause_of_the_next_panic() -> Result<(), String> {
        screen_up();
        // The first thread panics, uncaught, and nobody takes its text.
        let first = thread::spawn(|| boom("old cause")).join();
        assert!(first.is_err());

        let second = caught_on_a_thread("new cause")?;

        ACTIVE.store(false, Ordering::SeqCst);
        let text = second.ok_or("no text for the second thread")?;
        assert!(
            text.contains("new cause") && !text.contains("old cause"),
            "{text}"
        );
        Ok(())
    }

    /// A panic that does not run the hook (`resume_unwind`) on a thread that is not the one
    /// of the kept text: the text of the other panic is not its cause.
    #[test]
    fn the_text_of_another_thread_is_not_the_cause_of_a_panic_that_left_none() -> Result<(), String>
    {
        screen_up();
        let first = thread::spawn(|| boom("cause of the first"));
        assert!(first.join().is_err());

        let second = thread::spawn(|| {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                panic::resume_unwind(Box::new("no hook"));
            }));
            assert!(caught.is_err());
            take_other_panic()
        })
        .join()
        .map_err(|_| "the thread panicked outside its guard")?;
        ACTIVE.store(false, Ordering::SeqCst);

        assert_eq!(second, None);
        Ok(())
    }

    #[test]
    fn a_panic_with_no_screen_up_keeps_nothing() -> Result<(), String> {
        MAIN.get_or_init(|| thread::current().id());
        install_hook();

        let text = caught_on_a_thread("quiet")?;

        assert_eq!(text, None);
        Ok(())
    }
}
