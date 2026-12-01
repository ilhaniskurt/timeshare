//! The process edge of the viewer: the terminal, the input thread, the signals and the
//! `current_thread` runtime that selects over input, the worker's answers, the ticks and a
//! stop signal. The model decides everything else; this loop only carries messages in and
//! effects out, and draws after a message that can have changed the screen.

use crate::output::say;
use crate::signals::StopSignals;
use crate::view::model::{Effect, HitMap, Model, Msg};
use crate::view::screen::Screen;
use crate::view::ui;
use crate::view::worker::{Inbox, Mailbox, Worker, spawn};
use crossterm::clipboard::CopyToClipboard;
use crossterm::event::{self, Event, KeyEventKind};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::mem::ManuallyDrop;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use timeshare_app::deps::Deps;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{MissedTickBehavior, interval};

/// The time between two ticks of the model.
const TICK: Duration = Duration::from_millis(100);
/// How long the input thread waits for a key before it looks at its stop flag, in
/// milliseconds.
const INPUT_POLL_MS: u8 = 50;
/// How long a quit waits for a launch that was asked for and is not written yet.
const SETTLE: Duration = Duration::from_secs(2);
/// The most messages that one pass takes before it draws.
const BATCH: usize = 256;

type Term<W> = Terminal<CrosstermBackend<W>>;

/// What the viewer ended with: the text for the normal screen, or why it failed.
pub(crate) type Ended = Result<Option<String>, String>;

/// Runs the viewer until the model quits or a stop signal comes. The terminal is back to
/// normal when this returns. Nothing waits for the input thread.
pub(crate) fn run(deps: Deps, cwd: PathBuf) -> Ended {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the event loop: {e}"))?;
    runtime.block_on(event_loop(deps, cwd))
}

/// Wraps `terminal` so that it is never dropped, and draws the first frame. `Terminal::drop`
/// shows the cursor and `eprintln!`s a failure, which panics when the terminal is the thing
/// that went away; `Screen` shows the cursor. So this holds on every way out, also when the
/// first frame fails.
fn first_frame<W: io::Write>(
    terminal: Term<W>,
    model: &mut Model,
) -> Result<ManuallyDrop<Term<W>>, String> {
    let mut terminal = ManuallyDrop::new(terminal);
    draw(&mut terminal, model)?;
    Ok(terminal)
}

/// Draws the model and hands the tab bar of the frame back to it.
fn draw<W: io::Write>(terminal: &mut Term<W>, model: &mut Model) -> Result<(), String> {
    let mut hits = HitMap::default();
    terminal
        .draw(|frame| hits = ui::draw(frame, model))
        .map_err(|e| format!("cannot draw the screen: {e}"))?;
    model.set_hit_map(hits);
    Ok(())
}

async fn event_loop(deps: Deps, cwd: PathBuf) -> Ended {
    // The signals first: from here on none of them kills the process with the screen up.
    let mut stop = StopSignals::new().map_err(|e| format!("cannot watch the signals: {e}"))?;
    let screen = Screen::enter().map_err(|e| format!("cannot use the terminal: {e}"))?;
    let (columns, rows) =
        crossterm::terminal::size().map_err(|e| format!("cannot read the size: {e}"))?;
    let terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|e| format!("cannot use the terminal: {e}"))?;
    let clock = Arc::clone(&deps.clock);
    let mut model = Model::new((columns, rows), clock.now());
    let mut terminal = first_frame(terminal, &mut model)?;
    crash_for_the_test("1");
    crash_a_stranger_for_the_test();

    let (sender, mut inbox) = tokio::sync::mpsc::unbounded_channel();
    let mailbox = Mailbox::new(sender);
    let worker = Worker::start(deps, cwd, mailbox.clone());
    let reading = Arc::new(AtomicBool::new(true));
    start_input(&mailbox, &reading);
    let mut ticks = interval(TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut seen = Seen::default();
    for effect in model.update(Msg::Resize(columns, rows)) {
        carry_out(effect, &worker)?;
    }
    let ended = loop {
        let first = tokio::select! {
            got = inbox.recv() => got.unwrap_or_else(|| Inbox::Msg(Box::new(Msg::Stop))),
            _ = ticks.tick() => Inbox::Msg(Box::new(Msg::Tick(clock.now()))),
            () = stop.recv() => Inbox::Msg(Box::new(Msg::Stop)),
        };
        match pass(first, &mut inbox, &mut model, &worker, &mut seen) {
            Ok(Pass::Quit) => break Ok(model.farewell().map(str::to_owned)),
            Ok(Pass::Redraw) => {
                if let Err(reason) = draw(&mut terminal, &mut model) {
                    break Err(reason);
                }
            }
            Ok(Pass::Same) => {}
            Err(reason) => break Err(reason),
        }
    };
    // The terminal first, whatever else is still going. The input thread is not joined: it
    // can be inside crossterm, which reads until it has a whole event.
    reading.store(false, Ordering::SeqCst);
    drop(screen);
    worker.settle_launches(SETTLE);
    ended
}

/// What one pass over the messages did.
enum Pass {
    Quit,
    Redraw,
    Same,
}

/// Feeds `first` and what else is waiting (up to [`BATCH`]) to the model and carries out
/// the effects.
fn pass(
    first: Inbox,
    inbox: &mut UnboundedReceiver<Inbox>,
    model: &mut Model,
    worker: &Worker,
    seen: &mut Seen,
) -> Result<Pass, String> {
    let (mut quit, mut changed) = (false, false);
    let mut next = Some(first);
    for _ in 0..BATCH {
        let Some(item) = next.take() else { break };
        match item {
            Inbox::Failed(reason) => return Err(reason),
            Inbox::Msg(msg) => {
                changed |= seen.changes_the_screen(&msg);
                for effect in model.update(*msg) {
                    quit |= carry_out(effect, worker)?;
                }
            }
        }
        next = inbox.try_recv().ok();
    }
    Ok(match (quit, changed) {
        (true, _) => Pass::Quit,
        (false, true) => Pass::Redraw,
        (false, false) => Pass::Same,
    })
}

/// Does what the edge does of `effect`; the worker does the rest. True for `Quit`.
fn carry_out(effect: Effect, worker: &Worker) -> Result<bool, String> {
    match effect {
        Effect::Quit => return Ok(true),
        Effect::Copy(text) => {
            crossterm::execute!(io::stdout(), CopyToClipboard::to_clipboard_from(text))
                .map_err(|e| format!("cannot write to the terminal: {e}"))?;
        }
        other @ (Effect::Refresh
        | Effect::Page(_)
        | Effect::Search(_)
        | Effect::BeginRun(_)
        | Effect::Restart(_)
        | Effect::Join(_)
        | Effect::Renew
        | Effect::LeaveAndQuit
        | Effect::LeaveStopAndQuit) => worker.run(other),
    }
    Ok(false)
}

/// Which messages can change the screen. A tick does only when the clock reads another
/// second: times on the screen are in whole seconds, and a status line goes by them.
#[derive(Default)]
struct Seen {
    second: u64,
}

impl Seen {
    fn changes_the_screen(&mut self, msg: &Msg) -> bool {
        let Msg::Tick(now) = msg else { return true };
        let second = now.0 / 1000;
        let changed = second != self.second;
        self.second = second;
        changed
    }
}

/// The key events and the mouse and resize events of the terminal, as messages. A key
/// release is not a key (terminals that report it send both), and a paste is not typed.
fn msg_of(event: &Event) -> Option<Msg> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(Msg::Key(*key)),
        Event::Mouse(mouse) => Some(Msg::Mouse(*mouse)),
        Event::Resize(columns, rows) => Some(Msg::Resize(*columns, *rows)),
        Event::Key(_) | Event::FocusGained | Event::FocusLost | Event::Paste(_) => None,
    }
}

/// Starts the thread that reads the terminal; it ends when `reading` is false, or when the
/// terminal hangs up, which it reports. It is never joined.
fn start_input(mailbox: &Mailbox, reading: &Arc<AtomicBool>) {
    let (out, flag) = (mailbox.clone(), Arc::clone(reading));
    spawn(mailbox, "view-input", move || read_events(&out, &flag));
}

/// Reads the terminal. crossterm waits inside `read` for the rest of an event, so it is
/// asked only when it has one: `poll` with no wait. Between the events this thread waits on
/// the terminal itself, which also shows a hang-up (a closed window), which crossterm would
/// answer by reading again and again.
fn read_events(mailbox: &Mailbox, reading: &AtomicBool) {
    crash_for_the_test("input");
    while reading.load(Ordering::SeqCst) {
        match event::poll(Duration::ZERO) {
            Ok(true) => match event::read() {
                Ok(event) => {
                    if let Some(msg) = msg_of(&event) {
                        mailbox.msg(msg);
                    }
                }
                Err(e) => return mailbox.failed(format!("cannot read the keyboard: {e}")),
            },
            Ok(false) => {
                if let Some(why) = wait_for_the_terminal() {
                    return mailbox.failed(why);
                }
            }
            Err(e) => return mailbox.failed(format!("cannot read the keyboard: {e}")),
        }
    }
}

/// Waits up to [`INPUT_POLL_MS`] for bytes on the terminal. `Some(why)` when it hung up or
/// cannot be watched.
fn wait_for_the_terminal() -> Option<String> {
    let stdin = io::stdin();
    let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    let gone = PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL;
    match poll(&mut fds, PollTimeout::from(INPUT_POLL_MS)) {
        Ok(_) => {
            let seen = fds[0].revents().unwrap_or(PollFlags::POLLNVAL);
            seen.intersects(gone)
                .then(|| "the terminal was closed".to_owned())
        }
        Err(Errno::EINTR) => None,
        Err(e) => Some(format!("cannot watch the terminal: {e}")),
    }
}

/// With `TIMESHARE_TEST_VIEW_PANIC=thread`, starts a thread of no viewer module that panics
/// (as a thread of a library does): the viewer goes on and the text comes after the restore.
#[expect(
    clippy::panic,
    reason = "the pty test of the deferred panic text needs a panic on a thread that the viewer did not start"
)]
fn crash_a_stranger_for_the_test() {
    if cfg!(debug_assertions)
        && std::env::var_os("TIMESHARE_TEST_VIEW_PANIC").is_some_and(|v| v == "thread")
    {
        let started = thread::Builder::new()
            .name("stranger".into())
            .spawn(|| panic!("TIMESHARE_TEST_VIEW_PANIC is thread"));
        if let Err(e) = started {
            say(&format!("timeshare: the test thread did not start: {e}\n"));
        }
    }
}

/// With `TIMESHARE_TEST_VIEW_PANIC` set to `place` in a debug build, panics there: `1` on the
/// main thread after the first frame, `input` on the input thread. A test sees the terminal
/// restored before the message.
#[expect(
    clippy::panic,
    reason = "the pty tests of the panic hook need a panic on a thread of the viewer"
)]
fn crash_for_the_test(place: &str) {
    if cfg!(debug_assertions)
        && std::env::var_os("TIMESHARE_TEST_VIEW_PANIC").is_some_and(|v| v == place)
    {
        panic!("TIMESHARE_TEST_VIEW_PANIC is {place}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseEvent, MouseEventKind,
    };
    use ratatui::Viewport;
    use ratatui::layout::Rect;
    use timeshare_app::testing::{TestResult, expect_err};
    use timeshare_domain::time::Timestamp;

    fn key(kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char('q'),
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        })
    }

    #[test]
    fn a_key_press_and_a_repeat_are_keys_and_a_release_is_not() {
        assert!(matches!(
            msg_of(&key(KeyEventKind::Press)),
            Some(Msg::Key(_))
        ));
        assert!(matches!(
            msg_of(&key(KeyEventKind::Repeat)),
            Some(Msg::Key(_))
        ));
        assert!(msg_of(&key(KeyEventKind::Release)).is_none());
    }

    #[test]
    fn mouse_and_resize_pass_and_paste_and_focus_do_not() -> TestResult {
        let mouse = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 2,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(msg_of(&mouse), Some(Msg::Mouse(_))));
        let Some(Msg::Resize(w, h)) = msg_of(&Event::Resize(100, 30)) else {
            return Err("a resize is a resize".into());
        };
        assert_eq!((w, h), (100, 30));
        assert!(msg_of(&Event::Paste("rm -rf".into())).is_none());
        assert!(msg_of(&Event::FocusGained).is_none());
        assert!(msg_of(&Event::FocusLost).is_none());
        Ok(())
    }

    #[test]
    fn a_tick_changes_the_screen_once_a_second_and_other_messages_always() {
        let mut seen = Seen::default();
        assert!(seen.changes_the_screen(&Msg::Tick(Timestamp(5_000))));
        assert!(!seen.changes_the_screen(&Msg::Tick(Timestamp(5_100))));
        assert!(!seen.changes_the_screen(&Msg::Tick(Timestamp(5_900))));
        assert!(seen.changes_the_screen(&Msg::Tick(Timestamp(6_000))));
        assert!(seen.changes_the_screen(&Msg::Resize(80, 24)));
        assert!(seen.changes_the_screen(&Msg::Stop));
    }

    /// A writer that fails: the terminal that went away under the viewer.
    struct Gone;

    impl io::Write for Gone {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the terminal is gone",
            ))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the terminal is gone",
            ))
        }
    }

    #[test]
    fn a_screen_that_cannot_be_written_is_an_error_with_a_reason() -> TestResult {
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(Gone),
            ratatui::TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 40, 10)),
            },
        )?;
        let mut model = Model::new((40, 10), Timestamp(0));

        let reason = expect_err(draw(&mut terminal, &mut model))?;

        assert!(reason.starts_with("cannot draw the screen"), "{reason}");
        assert!(reason.contains("the terminal is gone"), "{reason}");
        Ok(())
    }

    /// A writer that keeps what it was given.
    #[derive(Clone, Default)]
    struct Kept(Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for Kept {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|e| io::Error::other(e.to_string()))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A writer that keeps what it is given and, once `broken` is set, cannot flush.
    #[derive(Clone, Debug, Default)]
    struct Keeps {
        bytes: Arc<std::sync::Mutex<Vec<u8>>>,
        broken: Arc<AtomicBool>,
    }

    impl io::Write for Keeps {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes
                .lock()
                .map_err(|e| io::Error::other(e.to_string()))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.broken.load(Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the terminal is gone",
                ));
            }
            Ok(())
        }
    }

    #[test]
    fn a_first_frame_that_fails_leaves_the_terminal_undropped() -> TestResult {
        let kept = Keeps::default();
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(kept.clone()),
            ratatui::TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 40, 10)),
            },
        )?;
        // The cursor is hidden while the terminal still works; then it goes away.
        terminal.hide_cursor()?;
        kept.broken.store(true, Ordering::SeqCst);
        let mut model = Model::new((40, 10), Timestamp(0));

        let reason = expect_err(first_frame(terminal, &mut model))?;

        assert!(reason.starts_with("cannot draw the screen"), "{reason}");
        let written = kept.bytes.lock().map_err(|e| e.to_string())?.clone();
        let text = String::from_utf8_lossy(&written);
        assert!(
            text.contains("\x1b[?25l"),
            "the cursor was hidden: {text:?}"
        );
        // `Terminal::drop` would have shown it again, and panicked on the way.
        assert!(
            !text.contains("\x1b[?25h"),
            "the terminal was dropped: {text:?}"
        );
        Ok(())
    }

    #[test]
    fn a_screen_that_can_be_written_is_written() -> TestResult {
        let kept = Kept::default();
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(kept.clone()),
            ratatui::TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 40, 10)),
            },
        )?;
        let mut model = Model::new((40, 10), Timestamp(0));

        draw(&mut terminal, &mut model)?;

        let written = kept.0.lock().map_err(|e| e.to_string())?.clone();
        assert!(String::from_utf8_lossy(&written).contains("Home"));
        Ok(())
    }
}
