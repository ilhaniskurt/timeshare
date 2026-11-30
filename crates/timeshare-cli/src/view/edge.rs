//! The process edge of the viewer: the terminal, the input thread, the signals and the
//! `current_thread` runtime that selects over input, the worker's answers, the ticks and a
//! stop signal. The model decides everything else; this loop only carries messages in and
//! effects out, and draws after a message that can have changed the screen.

use crate::signals::StopSignals;
use crate::view::model::{Effect, HitMap, Model, Msg};
use crate::view::screen::Screen;
use crate::view::ui;
use crate::view::worker::{Inbox, Mailbox, Worker};
use crossterm::clipboard::CopyToClipboard;
use crossterm::event::{self, Event, KeyEventKind};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use timeshare_app::deps::Deps;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{MissedTickBehavior, interval};

/// The time between two ticks of the model.
const TICK: Duration = Duration::from_millis(100);
/// How long the input thread waits for a key before it looks at its stop flag.
const INPUT_POLL: Duration = Duration::from_millis(50);
/// The most messages that one pass takes before it draws.
const BATCH: usize = 256;

type Term<W> = Terminal<CrosstermBackend<W>>;

/// What the viewer ended with: the text for the normal screen, or why it failed.
pub(crate) type Ended = Result<Option<String>, String>;

/// Runs the viewer until the model quits or a stop signal comes. The terminal is back to
/// normal when this returns.
pub(crate) fn run(deps: Deps, cwd: PathBuf) -> Ended {
    let screen = Screen::enter().map_err(|e| format!("cannot use the terminal: {e}"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the event loop: {e}"))?;
    let ended = runtime.block_on(event_loop(deps, cwd));
    drop(runtime);
    drop(screen);
    ended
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
    let mut stop = StopSignals::new().map_err(|e| format!("cannot watch the signals: {e}"))?;
    let (columns, rows) =
        crossterm::terminal::size().map_err(|e| format!("cannot read the size: {e}"))?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|e| format!("cannot use the terminal: {e}"))?;
    let clock = Arc::clone(&deps.clock);
    let mut model = Model::new((columns, rows), clock.now());
    draw(&mut terminal, &mut model)?;
    crash_for_the_test();

    let (sender, mut inbox) = tokio::sync::mpsc::unbounded_channel();
    let mailbox = Mailbox::new(sender);
    let worker = Worker::start(deps, cwd, mailbox.clone());
    let input = Input::start(&mailbox);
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
    input.stop();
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
        | Effect::LeaveAndQuit) => worker.run(other),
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

/// The thread that reads the terminal.
struct Input {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Input {
    fn start(mailbox: &Mailbox) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let spawned = thread::Builder::new().name("view-input".into()).spawn({
            let mailbox = mailbox.clone();
            move || read_events(&mailbox, &flag)
        });
        let thread = match spawned {
            Ok(thread) => Some(thread),
            Err(e) => {
                mailbox.failed(format!("cannot start the input thread: {e}"));
                None
            }
        };
        Self { stop, thread }
    }

    /// Ends the thread; it looks at its flag every [`INPUT_POLL`].
    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            // The panic hook has told the user already.
        }
    }
}

fn read_events(mailbox: &Mailbox, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        let event = match event::poll(INPUT_POLL) {
            Ok(false) => continue,
            Ok(true) => event::read(),
            Err(e) => Err(e),
        };
        match event {
            Ok(event) => {
                if let Some(msg) = msg_of(&event) {
                    mailbox.msg(msg);
                }
            }
            Err(e) => {
                mailbox.failed(format!("cannot read the keyboard: {e}"));
                return;
            }
        }
    }
}

/// With `TIMESHARE_TEST_VIEW_PANIC=1` in a debug build, panics after the first frame, so
/// that a test sees the terminal restored before the message.
#[expect(
    clippy::panic,
    reason = "the pty test of the panic hook needs a panic on the main thread of the viewer"
)]
fn crash_for_the_test() {
    if cfg!(debug_assertions)
        && std::env::var_os("TIMESHARE_TEST_VIEW_PANIC").is_some_and(|v| v == "1")
    {
        panic!("TIMESHARE_TEST_VIEW_PANIC is set");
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
