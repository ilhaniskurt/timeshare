//! The terminal of the viewer: raw mode, the alternate screen, mouse reports and a hidden
//! cursor. Every way out restores it, in reverse order: `Drop`, the panic hook (before the
//! message prints) and the end of the loop after a signal. The restore runs once.

use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::cell::Cell;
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

thread_local! {
    /// Set on the threads that the viewer starts: a panic on one of them is caught by its
    /// guard and reported, so the hook does not print it over the screen.
    static VIEWER_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as one of the viewer's: its panics are kept for its guard.
pub(crate) fn mark_viewer_thread() {
    VIEWER_THREAD.with(|mark| mark.set(true));
}

/// What the hook does with a panic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Print it as the previous hook does.
    Print,
    /// Give the terminal back first, then print it.
    RestoreAndPrint,
    /// Keep the text for the guard of the thread; print nothing over the screen.
    Keep,
}

/// What to do with a panic: it depends on whether the screen is up, and on which thread.
fn verdict(screen_up: bool, main_thread: bool, viewer_thread: bool) -> Verdict {
    if !screen_up {
        Verdict::Print
    } else if main_thread {
        Verdict::RestoreAndPrint
    } else if viewer_thread {
        Verdict::Keep
    } else {
        Verdict::Print
    }
}

fn install_hook() {
    HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let id = thread::current().id();
            let seen = verdict(
                ACTIVE.load(Ordering::SeqCst),
                MAIN.get() == Some(&id),
                VIEWER_THREAD.with(Cell::get),
            );
            match seen {
                Verdict::Print => previous(info),
                Verdict::RestoreAndPrint => {
                    restore();
                    previous(info);
                }
                Verdict::Keep => keep_panic(id, info.to_string()),
            }
        }));
    });
}

fn keep_panic(id: ThreadId, text: String) {
    if let Ok(mut slot) = OTHER_PANIC.lock() {
        *slot = Some((id, text));
    }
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

    /// The tests that run the real hook share its statics: one at a time. Only a thread that
    /// a test marks as the viewer's is kept; a panic of any other test prints as always.
    static HOOK_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn a_panic_with_no_screen_prints() {
        for (main, viewer) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(verdict(false, main, viewer), Verdict::Print);
        }
    }

    #[test]
    fn a_panic_on_the_main_thread_restores_first() {
        assert_eq!(verdict(true, true, false), Verdict::RestoreAndPrint);
        assert_eq!(verdict(true, true, true), Verdict::RestoreAndPrint);
    }

    #[test]
    fn a_panic_on_a_viewer_thread_is_kept_and_any_other_prints() {
        assert_eq!(verdict(true, false, true), Verdict::Keep);
        assert_eq!(verdict(true, false, false), Verdict::Print);
    }

    #[expect(
        clippy::panic,
        reason = "the hook is tested with a real panic, which runs it"
    )]
    fn boom(text: &'static str) {
        panic!("{text}");
    }

    /// Panics on a new viewer thread, catches it there and takes the text: what the guard
    /// of a worker thread sees.
    fn caught_on_a_viewer_thread(text: &'static str) -> Result<Option<String>, String> {
        thread::spawn(move || {
            mark_viewer_thread();
            let caught = catch_unwind(AssertUnwindSafe(|| boom(text)));
            assert!(caught.is_err());
            take_other_panic()
        })
        .join()
        .map_err(|_| "the thread panicked outside its guard".to_owned())
    }

    struct ScreenUp<'a>(
        #[expect(dead_code, reason = "held for the test")] std::sync::MutexGuard<'a, ()>,
    );

    fn screen_up() -> ScreenUp<'static> {
        let lock = HOOK_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        install_hook();
        ACTIVE.store(true, Ordering::SeqCst);
        ScreenUp(lock)
    }

    impl Drop for ScreenUp<'_> {
        fn drop(&mut self) {
            ACTIVE.store(false, Ordering::SeqCst);
        }
    }

    /// A real panic on a viewer thread, with the screen up: the hook keeps the text for that
    /// thread and prints nothing.
    #[test]
    fn the_hook_keeps_the_panic_of_a_viewer_thread_for_that_thread() -> Result<(), String> {
        let _up = screen_up();

        let text = caught_on_a_viewer_thread("first cause")?;

        let text = text.ok_or("the hook kept no text for the thread")?;
        assert!(text.contains("first cause"), "{text}");
        assert_eq!(take_other_panic(), None, "taken once");
        Ok(())
    }

    #[test]
    fn a_text_that_nobody_took_is_not_the_cause_of_the_next_panic() -> Result<(), String> {
        let _up = screen_up();
        // The first thread panics, uncaught, and nobody takes its text.
        let first = thread::spawn(|| {
            mark_viewer_thread();
            boom("old cause");
        })
        .join();
        assert!(first.is_err());

        let second = caught_on_a_viewer_thread("new cause")?;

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
        let _up = screen_up();
        let first = thread::spawn(|| {
            mark_viewer_thread();
            boom("cause of the first");
        });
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

        assert_eq!(second, None);
        Ok(())
    }

    /// With the screen up, a panic on a thread that is not the viewer's is not swallowed:
    /// nothing is kept for it.
    #[test]
    fn a_panic_on_another_thread_is_not_kept_while_the_screen_is_up() -> Result<(), String> {
        let _up = screen_up();

        let kept = thread::spawn(|| {
            let caught = catch_unwind(AssertUnwindSafe(|| boom("some other test")));
            assert!(caught.is_err());
            take_other_panic()
        })
        .join()
        .map_err(|_| "the thread panicked outside its guard")?;

        assert_eq!(kept, None);
        Ok(())
    }
}
