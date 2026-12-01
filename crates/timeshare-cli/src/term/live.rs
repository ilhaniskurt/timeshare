//! A live area on stderr: a few lines that a thread redraws in place every 100 ms, and erases
//! when the [`Live`] is dropped. The cursor rests at column 0 below the last line, so every line
//! ends in a newline and the next frame moves up and rewrites. Raw mode and a hidden cursor
//! are never used: Ctrl+C leaves the prompt under the last frame.

use super::look::{Look, window_size};
use super::table::mark;
use super::{Line, Tone};
use crossterm::cursor::MoveUp;
use crossterm::terminal::{Clear, ClearType};
use std::cell::Cell;
use std::io::{self, Write};
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The time between two frames.
const INTERVAL: Duration = Duration::from_millis(100);
/// How long `wait` waits before the spinner shows.
const WAIT_DELAY: Duration = Duration::from_millis(300);
/// The height of a terminal that does not say.
const DEFAULT_ROWS: usize = 24;

thread_local! {
    /// The live areas that the thread has started and not yet dropped.
    static ACTIVE: Cell<usize> = const { Cell::new(0) };
}

/// Whether a live area of this thread is drawn. A write to the terminal by this thread while
/// one is drawn breaks the picture; `output` asserts it in debug builds.
pub(crate) fn drawing() -> bool {
    ACTIVE.with(|n| n.get() > 0)
}

/// What a frame is drawn for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tick {
    /// The number of ticks since the start.
    pub frame: usize,
    pub elapsed: Duration,
    /// The columns of the terminal now.
    pub width: usize,
    /// The rows of the terminal now.
    pub rows: usize,
}

/// A live area. It owns the bottom of stderr from its start until it is dropped: no other
/// write to the terminal may happen on the thread that started it (debug builds assert this
/// for everything written through `output`). It stays on its own thread, so that the check
/// knows when the area ends.
pub(crate) struct Live {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
    on_one_thread: PhantomData<Rc<()>>,
}

/// How the area ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// The rows are erased.
    Erase,
    /// The picture stays: something else has written below it (a panic message).
    Leave,
}

/// The end of the thread, which a wait on a condition variable watches, so a drop does not
/// wait for the next tick. A poisoned lock is still a usable flag.
struct Stop {
    ended: Mutex<Option<End>>,
    wake: Condvar,
}

impl Stop {
    fn new() -> Self {
        Self {
            ended: Mutex::new(None),
            wake: Condvar::new(),
        }
    }

    fn stop(&self, end: End) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(end);
        self.wake.notify_all();
    }

    /// Waits up to `time`; the end when there is one.
    fn wait(&self, time: Duration) -> Option<End> {
        let guard = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, time, |ended| ended.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

impl Live {
    /// Draws `frame` on stderr every 100 ms once `delay` has passed; before that, nothing is
    /// drawn. With a look that is not rich, or when no thread can start, there is no area and
    /// nothing is ever written.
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
        let watch = Arc::clone(&stop);
        let thread = look
            .rich
            .then(|| {
                std::thread::Builder::new()
                    .name("live".into())
                    .spawn(move || draw_loop(look, delay, &frame, surface, &watch))
                    .ok()
            })
            .flatten();
        if thread.is_some() {
            ACTIVE.with(|n| n.set(n.get() + 1));
        }
        Self {
            stop,
            thread,
            on_one_thread: PhantomData,
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // The panic message is on the screen below the area and must stay whole.
        let end = if std::thread::panicking() {
            End::Leave
        } else {
            End::Erase
        };
        self.stop.stop(end);
        if let Some(thread) = self.thread.take() {
            ACTIVE.with(|n| n.set(n.get().saturating_sub(1)));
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
        window_size(&io::stderr()).unwrap_or((0, 0))
    }
}

/// The look with the size that the surface has now.
fn sized(look: Look, surface: &impl Surface) -> (Look, usize) {
    let (cols, rows) = surface.size();
    let look = Look {
        width: if cols == 0 { look.width } else { cols },
        ..look
    };
    (look, if rows == 0 { DEFAULT_ROWS } else { rows })
}

fn draw_loop(
    look: Look,
    delay: Duration,
    frame: &dyn Fn(Tick) -> Vec<Line>,
    mut surface: impl Surface,
    stop: &Stop,
) {
    let started = Instant::now();
    let mut drawn: Vec<usize> = Vec::new();
    let mut count = 0;
    loop {
        let elapsed = started.elapsed();
        if elapsed >= delay {
            let (look, rows) = sized(look, &surface);
            let tick = Tick {
                frame: count,
                elapsed,
                width: look.width,
                rows,
            };
            // A frame that panics ends the area where it is: the panic hook has written
            // below it, and the message must stay whole.
            let Ok(lines) = catch_unwind(AssertUnwindSafe(|| frame(tick))) else {
                return;
            };
            let painted = paint(&drawn, &lines, &look, rows);
            if !painted.bytes.is_empty() && surface.put(&painted.bytes).is_err() {
                // The stream is probably gone; this is the best that can be done for a
                // terminal that is still there.
                drop(surface.put(&format!("\x1b[0m{}", erase(&drawn, &look))));
                return;
            }
            drawn = painted.widths;
        }
        count += 1;
        match stop.wait(INTERVAL) {
            None => {}
            Some(End::Leave) => return,
            Some(End::Erase) => break,
        }
    }
    let (look, _) = sized(look, &surface);
    let bytes = erase(&drawn, &look);
    if !bytes.is_empty() {
        // A write error here has nowhere to go.
        drop(surface.put(&bytes));
    }
}

fn erase(drawn: &[usize], look: &Look) -> String {
    paint(drawn, &[], look, DEFAULT_ROWS).bytes
}

/// What to write to turn the rows of the last frame into `lines`, and the width of each row
/// that this leaves on the screen.
pub(crate) struct Painted {
    pub bytes: String,
    pub widths: Vec<usize>,
}

/// The rows that the last frame takes now that the terminal is `width` columns wide: a
/// terminal that is narrower than before has wrapped the longer rows.
fn rows_up(prev: &[usize], width: usize) -> usize {
    prev.iter().map(|w| w.div_ceil(width.max(1)).max(1)).sum()
}

/// The frame of `lines` over the rows of the last one, whose widths are `prev`: up to their
/// first row, each line cleared to its end and ended by a newline, then the rest of the old
/// frame cleared. `look.width` is the width of the terminal and `term_rows` its height; a
/// line is clipped one column short of the width and the area to one row short of the height,
/// so nothing wraps or scrolls. Without lines, the frame is the erase.
pub(crate) fn paint(prev: &[usize], lines: &[Line], look: &Look, term_rows: usize) -> Painted {
    let inner = Look {
        width: look.width.saturating_sub(1).max(1),
        ..*look
    };
    let mut bytes = String::new();
    let up = rows_up(prev, look.width);
    if up > 0 {
        bytes.push('\r');
        bytes.push_str(&MoveUp(u16::try_from(up).unwrap_or(u16::MAX)).to_string());
    }
    let mut widths = Vec::new();
    for line in lines.iter().take(term_rows.saturating_sub(1)) {
        let (text, width) = line.render_measured(&inner);
        bytes.push_str(&text);
        bytes.push_str(&Clear(ClearType::UntilNewLine).to_string());
        bytes.push_str("\r\n");
        widths.push(width);
    }
    if up > widths.len() {
        bytes.push_str(&Clear(ClearType::FromCursorDown).to_string());
    }
    Painted { bytes, widths }
}

/// `groups` of lines in at most `max` rows. A group is kept or dropped whole: while they do not
/// fit, the group of the lowest rank goes first (the first of them), and a dim `+N more` row
/// at the end says how many rows went. The groups of the highest rank are never dropped, only
/// cut at `max` rows if they must be.
pub(crate) fn fit_rows(groups: Vec<(u8, Vec<Line>)>, max: usize) -> Vec<Line> {
    let total = |g: &[(u8, Vec<Line>)]| g.iter().map(|(_, l)| l.len()).sum::<usize>();
    let all = total(&groups);
    if all <= max {
        return groups.into_iter().flat_map(|(_, l)| l).collect();
    }
    let top = groups.iter().map(|(rank, _)| *rank).max().unwrap_or(0);
    let mut kept: Vec<Option<(u8, Vec<Line>)>> = groups.into_iter().map(Some).collect();
    // One row is for the `+N more` line.
    let room = max.saturating_sub(1);
    let mut left = all;
    while left > room {
        let lowest = kept
            .iter()
            .enumerate()
            .filter_map(|(at, g)| g.as_ref().map(|(rank, _)| (*rank, at)))
            .filter(|(rank, _)| *rank < top)
            .min();
        let Some((_, at)) = lowest else { break };
        if let Some((_, lines)) = kept[at].take() {
            left -= lines.len();
        }
    }
    let mut out: Vec<Line> = kept.into_iter().flatten().flat_map(|(_, l)| l).collect();
    out.truncate(room);
    let hidden = all.saturating_sub(out.len());
    if max > 0 && hidden > 0 {
        out.push(Line::new().text(Tone::Dim, format!("  +{hidden} more")));
    }
    out
}

/// Runs `f`; with a rich `look`, a spinner and `label` show under the cursor once it takes
/// more than 300 ms.
pub(crate) fn wait<T>(look: &Look, label: &str, f: impl FnOnce() -> T) -> T {
    wait_on(look, label, f, Stderr)
}

fn wait_on<T>(look: &Look, label: &str, f: impl FnOnce() -> T, surface: impl Surface) -> T {
    let label = format!(" {label}");
    let _live = Live::start_on(
        *look,
        WAIT_DELAY,
        move |tick| vec![mark::spinner(tick.frame).text(Tone::Plain, label.as_str())],
        surface,
    );
    f()
}

#[cfg(test)]
mod tests;
