use super::*;
use crate::term::table::mark;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use timeshare_app::testing::TestResult;

const RICH: Look = Look {
    rich: true,
    color: false,
    width: 40,
};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text(s: &str) -> Line {
    Line::new().text(Tone::Plain, s)
}

fn rows_of(parser: &vt100::Parser) -> Vec<String> {
    let contents = parser.screen().contents();
    if contents.is_empty() {
        return Vec::new();
    }
    contents.split('\n').map(str::to_owned).collect()
}

fn terminal(rows: u16, cols: u16) -> vt100::Parser {
    let size = |n: u16| NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN);
    vt100::Parser::new(size(rows), size(cols), 0)
}

fn look(width: usize) -> Look {
    Look { width, ..RICH }
}

#[test]
fn the_first_frame_draws_every_line_and_rests_below_the_last() {
    let mut term = terminal(10, 40);
    let frame = paint(0, &[text("one"), text("two"), text("three")], &look(40), 10);
    term.process(frame.bytes.as_bytes());
    assert_eq!(rows_of(&term), ["one", "two", "three"]);
    assert_eq!(term.screen().cursor_position(), (3, 0));
    assert_eq!(frame.rows, 3);
}

#[test]
fn a_frame_that_grows_rewrites_from_the_first_row() {
    let mut term = terminal(10, 40);
    let first = paint(0, &[text("a"), text("b")], &look(40), 10);
    term.process(first.bytes.as_bytes());
    let second = paint(
        first.rows,
        &[text("a2"), text("b2"), text("c2"), text("d2")],
        &look(40),
        10,
    );
    term.process(second.bytes.as_bytes());
    assert_eq!(rows_of(&term), ["a2", "b2", "c2", "d2"]);
    assert_eq!(term.screen().cursor_position(), (4, 0));
}

#[test]
fn a_frame_that_shrinks_leaves_nothing_of_the_old_rows() {
    let mut term = terminal(10, 40);
    let first = paint(
        0,
        &[text("a"), text("b"), text("c"), text("d")],
        &look(40),
        10,
    );
    term.process(first.bytes.as_bytes());
    let second = paint(first.rows, &[text("x")], &look(40), 10);
    term.process(second.bytes.as_bytes());
    assert_eq!(rows_of(&term), ["x"]);
    assert_eq!(term.screen().cursor_position(), (1, 0));
}

#[test]
fn a_shorter_text_leaves_nothing_of_the_longer_one() {
    let mut term = terminal(10, 40);
    let first = paint(0, &[text("a long first line")], &look(40), 10);
    term.process(first.bytes.as_bytes());
    let second = paint(first.rows, &[text("short")], &look(40), 10);
    term.process(second.bytes.as_bytes());
    assert_eq!(rows_of(&term), ["short"]);
}

#[test]
fn the_erase_removes_the_area_and_keeps_what_was_above() {
    let mut term = terminal(10, 40);
    term.process(b"$ timeshare up\r\n");
    let first = paint(0, &[text("a"), text("b"), text("c")], &look(40), 10);
    term.process(first.bytes.as_bytes());
    let erase = paint(first.rows, &[], &look(40), 10);
    term.process(erase.bytes.as_bytes());
    assert_eq!(rows_of(&term), ["$ timeshare up"]);
    assert_eq!(term.screen().cursor_position(), (1, 0));
    assert_eq!(erase.rows, 0);
}

#[test]
fn nothing_to_draw_over_nothing_is_no_bytes() {
    assert_eq!(paint(0, &[], &look(40), 10).bytes, "");
}

#[test]
fn a_line_is_clipped_one_column_short_of_the_width_and_never_wraps() {
    let mut term = terminal(10, 10);
    let long = text("0123456789abcdef");
    let first = paint(0, &[long.clone(), text("tail")], &look(10), 10);
    term.process(first.bytes.as_bytes());
    let again = paint(first.rows, &[long, text("tail")], &look(10), 10);
    term.process(again.bytes.as_bytes());
    assert_eq!(rows_of(&term), ["01234567…", "tail"]);
    assert!(!(0..10).any(|row| term.screen().row_wrapped(row)));
    assert_eq!(term.screen().cursor_position(), (2, 0));
}

#[test]
fn a_terminal_of_one_column_still_gets_lines_that_do_not_wrap() {
    let mut term = terminal(5, 1);
    let frame = paint(0, &[text("abc"), text("日本")], &look(1), 5);
    term.process(frame.bytes.as_bytes());
    assert!(!(0..5).any(|row| term.screen().row_wrapped(row)));
}

#[test]
fn the_area_is_one_row_shorter_than_the_terminal() {
    let mut term = terminal(5, 20);
    let lines: Vec<Line> = (0..10).map(|n| text(&format!("line {n}"))).collect();
    let first = paint(0, &lines, &look(20), 5);
    term.process(first.bytes.as_bytes());
    let second = paint(first.rows, &lines, &look(20), 5);
    term.process(second.bytes.as_bytes());
    assert_eq!(first.rows, 4);
    assert_eq!(rows_of(&term), ["line 0", "line 1", "line 2", "line 3"]);
    assert_eq!(term.screen().cursor_position(), (4, 0));
}

#[test]
fn a_terminal_of_one_row_has_room_for_no_area() {
    let frame = paint(0, &[text("a")], &look(20), 1);
    assert_eq!(frame.bytes, "");
    assert_eq!(frame.rows, 0);
}

#[test]
fn the_frame_never_hides_the_cursor_or_leaves_the_screen() {
    let frame = paint(2, &[text("a")], &look(20), 10);
    for forbidden in ["\x1b[?25l", "\x1b[?1049", "\x1b[?1000"] {
        assert!(!frame.bytes.contains(forbidden), "{:?}", frame.bytes);
    }
    assert!(frame.bytes.ends_with("\r\n\x1b[J"), "{:?}", frame.bytes);
}

/// A surface that a test can read and change.
#[derive(Clone)]
struct Probe {
    bytes: Arc<Mutex<Vec<u8>>>,
    size: Arc<Mutex<(usize, usize)>>,
    broken: Arc<AtomicBool>,
}

impl Probe {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            bytes: Arc::default(),
            size: Arc::new(Mutex::new((cols, rows))),
            broken: Arc::default(),
        }
    }

    fn written(&self) -> Vec<u8> {
        lock(&self.bytes).clone()
    }

    fn written_text(&self) -> String {
        String::from_utf8_lossy(&self.written()).into_owned()
    }
}

impl Surface for Probe {
    fn put(&mut self, bytes: &str) -> io::Result<()> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        lock(&self.bytes).extend_from_slice(bytes.as_bytes());
        Ok(())
    }

    fn size(&self) -> (usize, usize) {
        *lock(&self.size)
    }
}

fn until(mut done: impl FnMut() -> bool) -> TestResult {
    for _ in 0..1000 {
        if done() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("the condition did not come true in ten seconds".into())
}

#[test]
fn nothing_is_drawn_before_the_delay_has_passed() {
    let probe = Probe::new(40, 10);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let live = Live::start_on(
        RICH,
        Duration::from_secs(3600),
        move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            vec![text("x")]
        },
        probe.clone(),
    );
    std::thread::sleep(Duration::from_millis(250));
    drop(live);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(probe.written_text(), "");
}

#[test]
fn a_frame_shows_after_the_delay_and_the_drop_erases_it() -> TestResult {
    let probe = Probe::new(40, 10);
    let live = Live::start_on(
        RICH,
        Duration::ZERO,
        |t| vec![text(&format!("tick {}", t.frame))],
        probe.clone(),
    );
    until(|| probe.written_text().contains("tick 1"))?;
    let mut term = terminal(10, 40);
    term.process(&probe.written());
    assert_eq!(rows_of(&term).len(), 1);
    assert!(
        rows_of(&term)[0].starts_with("tick "),
        "{:?}",
        rows_of(&term)
    );
    drop(live);
    let mut term = terminal(10, 40);
    term.process(&probe.written());
    assert!(rows_of(&term).is_empty(), "{:?}", rows_of(&term));
    assert_eq!(term.screen().cursor_position(), (0, 0));
    Ok(())
}

#[test]
fn a_drop_before_anything_was_drawn_writes_nothing() {
    let probe = Probe::new(40, 10);
    drop(Live::start_on(
        RICH,
        Duration::from_secs(60),
        |_| vec![text("x")],
        probe.clone(),
    ));
    assert_eq!(probe.written_text(), "");
}

#[test]
fn a_look_that_is_not_rich_starts_no_thread_and_writes_nothing() {
    let probe = Probe::new(40, 10);
    let live = Live::start_on(
        Look::PLAIN,
        Duration::ZERO,
        |_| vec![text("x")],
        probe.clone(),
    );
    assert!(live.thread.is_none());
    std::thread::sleep(Duration::from_millis(150));
    drop(live);
    assert_eq!(probe.written_text(), "");
}

#[test]
fn the_size_is_read_again_for_each_frame() -> TestResult {
    let probe = Probe::new(20, 10);
    let live = Live::start_on(
        RICH,
        Duration::ZERO,
        |t| vec![text(&format!("w={}", t.width))],
        probe.clone(),
    );
    until(|| probe.written_text().contains("w=20"))?;
    *lock(&probe.size) = (30, 10);
    until(|| probe.written_text().contains("w=30"))?;
    drop(live);
    Ok(())
}

#[test]
fn an_unknown_size_falls_back_to_the_width_of_the_look() -> TestResult {
    let probe = Probe::new(0, 0);
    let live = Live::start_on(
        look(33),
        Duration::ZERO,
        |t| vec![text(&format!("w={}", t.width))],
        probe.clone(),
    );
    until(|| probe.written_text().contains("w=33"))?;
    drop(live);
    Ok(())
}

#[test]
fn a_write_error_ends_the_thread_without_a_sound() -> TestResult {
    let probe = Probe::new(40, 10);
    probe.broken.store(true, Ordering::SeqCst);
    let live = Live::start_on(RICH, Duration::ZERO, |_| vec![text("x")], probe.clone());
    until(|| live.thread.as_ref().is_some_and(JoinHandle::is_finished))?;
    drop(live);
    assert_eq!(probe.written_text(), "");
    Ok(())
}

#[test]
fn a_frame_that_panics_ends_the_area_and_the_drop_does_not_panic() -> TestResult {
    let probe = Probe::new(40, 10);
    let first = Arc::new(AtomicBool::new(true));
    let live = Live::start_on(
        RICH,
        Duration::ZERO,
        move |_| {
            if first.swap(false, Ordering::SeqCst) {
                vec![text("drawn")]
            } else {
                std::panic::resume_unwind(Box::new("a frame that fails"))
            }
        },
        probe.clone(),
    );
    until(|| live.thread.as_ref().is_some_and(JoinHandle::is_finished))?;
    drop(live);
    let mut term = terminal(10, 40);
    term.process(&probe.written());
    assert!(
        rows_of(&term).is_empty(),
        "the erase ran: {:?}",
        rows_of(&term)
    );
    Ok(())
}

#[test]
fn a_stop_wakes_a_wait_at_once() -> TestResult {
    let stop = Arc::new(Stop::new());
    let waiting = Arc::clone(&stop);
    let waiter = std::thread::spawn(move || waiting.wait(Duration::from_secs(3600)));
    std::thread::sleep(Duration::from_millis(20));
    stop.stop();
    until(|| waiter.is_finished())?;
    assert!(waiter.join().map_err(|_| "the waiter panicked")?);
    Ok(())
}

#[test]
fn a_poisoned_lock_is_still_a_stop_flag() {
    let stop = Arc::new(Stop::new());
    let poisoner = Arc::clone(&stop);
    let result = std::thread::spawn(move || {
        let _held = lock(&poisoner.stopped);
        std::panic::resume_unwind(Box::new("poisoned on purpose"))
    })
    .join();
    assert!(result.is_err());
    assert!(stop.stopped.is_poisoned());
    assert!(!stop.wait(Duration::from_millis(1)));
    stop.stop();
    assert!(stop.wait(Duration::from_millis(1)));
}

#[test]
fn wait_gives_back_what_the_work_gives_with_or_without_a_terminal() {
    assert_eq!(wait(&Look::PLAIN, "Working", || 7), 7);
    assert_eq!(wait(&RICH, "Working", || "quick"), "quick");
}

#[test]
fn the_spinner_line_of_wait_is_the_spinner_and_the_label() {
    let line = mark::spinner(3).text(Tone::Plain, " Working");
    assert_eq!(line.render(&RICH), "⠸ Working");
}
