//! A live area on stderr: a few lines that a thread redraws in place every 100 ms, and erases
//! when the [`Live`] is dropped. The cursor rests at column 0 below the last line, so every line
//! ends in a newline and the next frame moves up and rewrites. Raw mode and a hidden cursor
//! are never used: Ctrl+C leaves the prompt under the last frame.

use super::look::Look;
use super::table::mark;
use super::{Line, Tone};
use crossterm::cursor::MoveUp;
use crossterm::terminal::{Clear, ClearType};
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The time between two frames.
const INTERVAL: Duration = Duration::from_millis(100);
/// How long `wait` waits before the spinner shows.
const WAIT_DELAY: Duration = Duration::from_millis(300);
/// The height of a terminal that does not say.
const DEFAULT_ROWS: usize = 24;

/// What a frame is drawn for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tick {
    /// The number of ticks since the start.
    pub frame: usize,
    #[expect(
        dead_code,
        reason = "the live steps of up and update read it, in the next commit"
    )]
    pub elapsed: Duration,
    /// The columns of the terminal now.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the live steps of up and update read it, in the next commit"
        )
    )]
    pub width: usize,
}

/// A live area. It owns the bottom of stderr until it is dropped: any other write to the
/// terminal while it runs breaks the picture.
pub(crate) struct Live {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
}

/// The stop flag of the thread, which a wait on a condition variable watches, so a drop does
/// not wait for the next tick. A poisoned lock is still a usable flag.
struct Stop {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl Stop {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            wake: Condvar::new(),
        }
    }

    fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    /// Waits up to `time`; true when stopped.
    fn wait(&self, time: Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, time, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

impl Live {
    /// Draws `frame` on stderr every 100 ms once `delay` has passed; before that, nothing is
    /// drawn. With a look that is not rich there is no thread and nothing is ever written.
    pub(crate) fn start(
        look: Look,
        delay: Duration,
        frame: impl Fn(Tick) -> Vec<Line> + Send + 'static,
    ) -> Self {
        Self::start_on(look, delay, frame, Stderr)
    }

    fn start_on(
        look: Look,
        delay: Duration,
        frame: impl Fn(Tick) -> Vec<Line> + Send + 'static,
        surface: impl Surface,
    ) -> Self {
        let stop = Arc::new(Stop::new());
        if !look.rich {
            return Self { stop, thread: None };
        }
        let watch = Arc::clone(&stop);
        let thread = std::thread::spawn(move || draw_loop(look, delay, &frame, surface, &watch));
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            // The thread ends by itself after a panic of its own: nothing to report here.
            drop(thread.join());
        }
    }
}

/// Where a live area is drawn: the bytes go out in one piece, and the size is read again for
/// each frame.
trait Surface: Send + 'static {
    fn put(&mut self, bytes: &str) -> io::Result<()>;
    /// Columns then rows; 0 when unknown.
    fn size(&self) -> (usize, usize);
}

struct Stderr;

impl Surface for Stderr {
    fn put(&mut self, bytes: &str) -> io::Result<()> {
        let mut err = io::stderr().lock();
        err.write_all(bytes.as_bytes())?;
        err.flush()
    }

    fn size(&self) -> (usize, usize) {
        crossterm::terminal::size().map_or((0, 0), |(c, r)| (usize::from(c), usize::from(r)))
    }
}

fn draw_loop(
    look: Look,
    delay: Duration,
    frame: &dyn Fn(Tick) -> Vec<Line>,
    mut surface: impl Surface,
    stop: &Stop,
) {
    let started = Instant::now();
    let mut drawn = 0;
    let mut count = 0;
    loop {
        let elapsed = started.elapsed();
        if elapsed >= delay {
            let (cols, rows) = surface.size();
            let look = Look {
                width: if cols == 0 { look.width } else { cols },
                ..look
            };
            let tick = Tick {
                frame: count,
                elapsed,
                width: look.width,
            };
            // A frame that panics ends the area; the panic hook has said why.
            let Ok(lines) = catch_unwind(AssertUnwindSafe(|| frame(tick))) else {
                break;
            };
            let rows = if rows == 0 { DEFAULT_ROWS } else { rows };
            let painted = paint(drawn, &lines, &look, rows);
            if !painted.bytes.is_empty() && surface.put(&painted.bytes).is_err() {
                return;
            }
            drawn = painted.rows;
        }
        count += 1;
        if stop.wait(INTERVAL) {
            break;
        }
    }
    // A write error here has nowhere to go.
    let erase = paint(drawn, &[], &look, DEFAULT_ROWS).bytes;
    if !erase.is_empty() {
        drop(surface.put(&erase));
    }
}

/// What to write to turn the `prev_rows` rows of the last frame into `lines`, and how many
/// rows that leaves on the screen.
pub(crate) struct Painted {
    pub bytes: String,
    pub rows: usize,
}

/// The frame of `lines` over `prev_rows` rows that were drawn before: up to their first row,
/// each line cleared to its end and ended by a newline, then the rest of the old frame
/// cleared. `look.width` is the width of the terminal and `term_rows` its height; a line is
/// clipped one column short of the width and the area to one row short of the height, so
/// nothing wraps or scrolls. Without lines and rows, the frame is the erase.
pub(crate) fn paint(prev_rows: usize, lines: &[Line], look: &Look, term_rows: usize) -> Painted {
    let inner = Look {
        width: look.width.saturating_sub(1).max(1),
        ..*look
    };
    let shown: Vec<&Line> = lines.iter().take(term_rows.saturating_sub(1)).collect();
    let mut bytes = String::new();
    if prev_rows > 0 {
        let up = u16::try_from(prev_rows).unwrap_or(u16::MAX);
        bytes.push('\r');
        bytes.push_str(&MoveUp(up).to_string());
    }
    for line in &shown {
        bytes.push_str(&line.render(&inner));
        bytes.push_str(&Clear(ClearType::UntilNewLine).to_string());
        bytes.push_str("\r\n");
    }
    if prev_rows > shown.len() {
        bytes.push_str(&Clear(ClearType::FromCursorDown).to_string());
    }
    Painted {
        bytes,
        rows: shown.len(),
    }
}

/// Runs `f`; with a rich `look`, a spinner and `label` show under the cursor once it takes
/// more than 300 ms.
pub(crate) fn wait<T>(look: &Look, label: &str, f: impl FnOnce() -> T) -> T {
    let label = format!(" {label}");
    let _live = Live::start(*look, WAIT_DELAY, move |tick| {
        vec![mark::spinner(tick.frame).text(Tone::Plain, label.as_str())]
    });
    f()
}

#[cfg(test)]
mod tests;
