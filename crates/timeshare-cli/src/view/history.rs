//! Reads the history of one log on demand: the rotated copy and then the current file, as
//! one stream of bytes. A call reads in 64 KiB chunks and keeps nothing between calls, so
//! memory does not depend on the size of the log.
//!
//! Positions are byte offsets in that stream at the last refresh. Lines end at `\n`, `\r\n`
//! or `\r`. A line over [`MAX_LINE`] bytes is cut into pieces and each piece is a
//! [`HistoryLine`] with its own position.
//!
//! The pieces of a line that starts at `L` are cut near `L + k * CUT_STEP` for k = 1, 2, ...
//! each cut moved back to the start of a UTF-8 character when the bytes are valid UTF-8.
//! Each piece is at most `MAX_LINE` bytes. A cut depends on `L` and on 4 bytes only, so
//! reading forward and backward gives the same pieces. A position inside a line is found
//! by a scan back to the line start: the cost of a call at a piece start is the length of
//! its line.
//!
//! A `\n` right after a `\r` ends no line. The position between them (the end of a log
//! that ends in `\r`) still works: the next line starts after the `\n`.

use crate::view::ansi::plain;
use std::ops::ControlFlow;
use std::sync::Arc;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::logs::{LogPart, LogSink};
use timeshare_app::ports::store::StoreError;
use timeshare_domain::ids::InstanceId;

/// The most bytes in one [`HistoryLine`].
pub const MAX_LINE: usize = 16 * 1024;
/// The distance between two cuts of a long line. A cut moves back at most 3 bytes.
const CUT_STEP: u64 = MAX_LINE as u64 - 3;
const CHUNK: usize = 64 * 1024;

/// A byte position in the rotated copy followed by the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogPos(pub u64);

/// One line, or one piece of a long line, without its line end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryLine {
    pub pos: LogPos,
    pub bytes: Vec<u8>,
}

/// What a refresh found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Same,
    Grew,
    /// Positions held from before must go through [`LogHistory::rebase`].
    Rotated,
}

/// The direction of a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Back,
    Forward,
}

/// The history of one log, as of the last refresh. It reads through the log port, so it
/// can move to a worker thread.
pub struct LogHistory {
    logs: Arc<dyn LogSink>,
    id: InstanceId,
    rotated: u64,
    current: u64,
    /// The length of the rotated copy before the last rotation.
    shift: u64,
}

fn to_usize(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn is_line_end(b: u8) -> bool {
    matches!(b, b'\n' | b'\r')
}

fn is_continuation(b: u8) -> bool {
    b & 0xc0 == 0x80
}

/// How far a cut at the last byte of `window` moves back to reach the start of a UTF-8
/// character. 0 when the bytes are not valid UTF-8.
fn boundary_back(window: &[u8]) -> usize {
    let Some(last) = window.len().checked_sub(1) else {
        return 0;
    };
    (0..=last.min(3))
        .find(|back| !is_continuation(window[last - back]))
        .unwrap_or(0)
}

impl LogHistory {
    pub fn open(deps: &Deps, id: &InstanceId) -> Result<Self, AppError> {
        let mut history = Self {
            logs: Arc::clone(&deps.logs),
            id: id.clone(),
            rotated: 0,
            current: 0,
            shift: 0,
        };
        (history.rotated, history.current) = history.sizes()?;
        Ok(history)
    }

    /// The sizes of the two parts. A rotation between the reads shows as a changed rotated
    /// size, and the reads repeat.
    fn sizes(&self) -> Result<(u64, u64), AppError> {
        let mut rotated = self.logs.part_len(&self.id, LogPart::Rotated)?;
        for _ in 0..3 {
            let current = self.logs.part_len(&self.id, LogPart::Current)?;
            let again = self.logs.part_len(&self.id, LogPart::Rotated)?;
            if again == rotated {
                return Ok((rotated, current));
            }
            rotated = again;
        }
        Ok((rotated, self.logs.part_len(&self.id, LogPart::Current)?))
    }

    /// Looks at the sizes of the log again. A rotation is a shorter current file or a
    /// rotated copy of another size.
    pub fn refresh(&mut self) -> Result<Change, AppError> {
        let (rotated, current) = self.sizes()?;
        let change = if rotated != self.rotated || current < self.current {
            self.shift = self.rotated;
            Change::Rotated
        } else if current > self.current {
            Change::Grew
        } else {
            Change::Same
        };
        (self.rotated, self.current) = (rotated, current);
        Ok(change)
    }

    /// Moves a position that was held before the last [`Change::Rotated`] to the new
    /// numbering: the old current file is now the rotated copy, and what was in the old
    /// rotated copy is gone, so those positions go to [`Self::start`].
    pub fn rebase(&self, pos: LogPos) -> LogPos {
        LogPos(pos.0.saturating_sub(self.shift).min(self.end().0))
    }

    pub fn start(&self) -> LogPos {
        LogPos(0)
    }

    pub fn end(&self) -> LogPos {
        LogPos(self.total())
    }

    fn total(&self) -> u64 {
        self.rotated + self.current
    }

    /// Up to `n` lines from `from`, which is `start`, `end`, or the position of a line
    /// that this history returned. The last line may have no line end yet.
    pub fn lines_from(&self, from: LogPos, n: usize) -> Result<Vec<HistoryLine>, AppError> {
        let mut lines = Vec::new();
        if n == 0 {
            return Ok(lines);
        }
        self.scan_forward(from.0, |pos, bytes| {
            lines.push(HistoryLine {
                pos: LogPos(pos),
                bytes: bytes.to_vec(),
            });
            flow(lines.len() < n)
        })?;
        Ok(lines)
    }

    /// The `n` lines before `before`, in the order of the log. `before` is `end` or the
    /// position of a line that this history returned.
    pub fn lines_before(&self, before: LogPos, n: usize) -> Result<Vec<HistoryLine>, AppError> {
        let mut lines = Vec::new();
        if n == 0 {
            return Ok(lines);
        }
        self.scan_backward(before.0, |pos, bytes| {
            lines.push(HistoryLine {
                pos: LogPos(pos),
                bytes,
            });
            flow(lines.len() < n)
        })?;
        lines.reverse();
        Ok(lines)
    }

    /// The position of the first line after `from` (or before it, for [`Dir::Back`]) whose
    /// text has `needle`. The compare ignores case and the colors. A match that crosses a
    /// line, or the cut of a line over [`MAX_LINE`], is not found.
    pub fn search(&self, needle: &str, from: LogPos, dir: Dir) -> Result<Option<LogPos>, AppError> {
        if needle.is_empty() {
            return Ok(None);
        }
        let needle = needle.to_lowercase();
        let hit = |bytes: &[u8]| plain(bytes).to_lowercase().contains(&needle);
        let mut found = None;
        match dir {
            Dir::Forward => self.scan_forward(from.0, |pos, bytes| {
                let hit = pos > from.0 && hit(bytes);
                found = hit.then_some(pos);
                flow(!hit)
            })?,
            Dir::Back => self.scan_backward(from.0, |pos, bytes| {
                let hit = pos < from.0 && hit(&bytes);
                found = hit.then_some(pos);
                flow(!hit)
            })?,
        }
        Ok(found.map(LogPos))
    }

    /// Up to `max` bytes from `start`, over both parts, and not past the last refresh.
    /// Fewer only at the end.
    fn read_range(&self, start: u64, max: usize) -> Result<Vec<u8>, AppError> {
        let mut out = Vec::new();
        let mut pos = start;
        while out.len() < max && pos < self.total() {
            let (part, offset, left) = if pos < self.rotated {
                (LogPart::Rotated, pos, self.rotated - pos)
            } else {
                (LogPart::Current, pos - self.rotated, self.total() - pos)
            };
            let want = (max - out.len()).min(to_usize(left));
            let bytes = self.logs.read_part(&self.id, part, offset, want)?;
            if bytes.is_empty() {
                break;
            }
            pos += bytes.len() as u64;
            out.extend(bytes);
        }
        Ok(out)
    }

    /// Like `read_range`, but the log must still have the bytes: a log that shrank since
    /// the refresh is an error, and the next refresh sees it.
    fn read_exact_range(&self, start: u64, len: usize) -> Result<Vec<u8>, AppError> {
        let bytes = self.read_range(start, len)?;
        if bytes.len() == len {
            return Ok(bytes);
        }
        Err(StoreError::Io("the log changed while it was read".into()).into())
    }

    /// Calls `visit` with the position and bytes of each line from `from` while it
    /// returns `Continue`.
    fn scan_forward(
        &self,
        from: u64,
        mut visit: impl FnMut(u64, &[u8]) -> ControlFlow<()>,
    ) -> Result<(), AppError> {
        if from >= self.total() {
            return Ok(());
        }
        let mut splitter = Splitter::new(from, &self.anchor(from)?);
        let mut pos = from;
        loop {
            let chunk = self.read_range(pos, CHUNK)?;
            if chunk.is_empty() {
                break;
            }
            pos += chunk.len() as u64;
            if splitter.feed(&chunk, &mut visit).is_break() {
                return Ok(());
            }
        }
        splitter.finish(&mut visit);
        Ok(())
    }

    /// Where the line of `from` starts and how many of its cuts lie before `from`.
    fn anchor(&self, from: u64) -> Result<Anchor, AppError> {
        let start_of = |line_start, skip_lf| Anchor {
            line_start,
            cut: 1,
            skip_lf,
        };
        if from == 0 {
            return Ok(start_of(0, false));
        }
        let prev = self.read_exact_range(from - 1, 1)?[0];
        if is_line_end(prev) {
            return Ok(start_of(from, prev == b'\r'));
        }
        let line_start = Back::new(self).line_start(from)?;
        Ok(Anchor {
            line_start,
            cut: (from - line_start + 3) / CUT_STEP + 1,
            skip_lf: false,
        })
    }

    /// Calls `visit` with the position and bytes of each line before `from`, nearest first,
    /// while it returns `Continue`.
    fn scan_backward(
        &self,
        from: u64,
        mut visit: impl FnMut(u64, Vec<u8>) -> ControlFlow<()>,
    ) -> Result<(), AppError> {
        let mut back = Back::new(self);
        let before = from.min(self.total());
        if before == 0 {
            return Ok(());
        }
        let mut end = back.content_end(before)?;
        loop {
            let start = back.line_start(end)?;
            if self.pieces_back(start, end, &mut visit)?.is_break() || start == 0 {
                return Ok(());
            }
            end = back.content_end(start)?;
        }
    }

    /// The pieces of the line `start..end`, last first.
    fn pieces_back(
        &self,
        start: u64,
        end: u64,
        visit: &mut impl FnMut(u64, Vec<u8>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, AppError> {
        let last = end.saturating_sub(start + 1) / CUT_STEP;
        let mut piece_end = end;
        for cut in (0..=last).rev() {
            let piece_start = if cut == 0 {
                start
            } else {
                let at = start + cut * CUT_STEP;
                at - boundary_back(&self.read_exact_range(at - 3, 4)?) as u64
            };
            let bytes = self.read_exact_range(piece_start, to_usize(piece_end - piece_start))?;
            if visit(piece_start, bytes).is_break() {
                return Ok(ControlFlow::Break(()));
            }
            piece_end = piece_start;
        }
        Ok(ControlFlow::Continue(()))
    }
}

fn flow(go_on: bool) -> ControlFlow<()> {
    if go_on {
        ControlFlow::Continue(())
    } else {
        ControlFlow::Break(())
    }
}

/// Reads bytes behind a position, with a window that moves back.
struct Back<'a> {
    history: &'a LogHistory,
    lo: u64,
    window: Vec<u8>,
}

impl<'a> Back<'a> {
    fn new(history: &'a LogHistory) -> Self {
        Self {
            history,
            lo: 0,
            window: Vec::new(),
        }
    }

    /// Makes the window hold the byte at `i`, with the bytes before it.
    fn fill(&mut self, i: u64) -> Result<(), AppError> {
        if i >= self.lo && i - self.lo < self.window.len() as u64 {
            return Ok(());
        }
        let lo = (i + 1).saturating_sub(CHUNK as u64);
        self.window = self.history.read_exact_range(lo, to_usize(i + 1 - lo))?;
        self.lo = lo;
        Ok(())
    }

    fn byte(&mut self, i: u64) -> Result<u8, AppError> {
        self.fill(i)?;
        Ok(self.window[to_usize(i - self.lo)])
    }

    /// The start of the line whose text ends at `end`: after the last line end before it.
    fn line_start(&mut self, end: u64) -> Result<u64, AppError> {
        let mut hi = end;
        while hi > 0 {
            self.fill(hi - 1)?;
            let seen = &self.window[..to_usize(hi - self.lo)];
            if let Some(i) = seen.iter().rposition(|b| is_line_end(*b)) {
                return Ok(self.lo + i as u64 + 1);
            }
            hi = self.lo;
        }
        Ok(0)
    }

    /// Where the text of the line before `at` ends: `at` itself inside a line, else the
    /// start of the line end that stands before `at`.
    fn content_end(&mut self, at: u64) -> Result<u64, AppError> {
        match self.byte(at - 1)? {
            b'\n' if at >= 2 && self.byte(at - 2)? == b'\r' => Ok(at - 2),
            b'\r' | b'\n' => Ok(at - 1),
            _ => Ok(at),
        }
    }
}

struct Anchor {
    line_start: u64,
    /// The index of the next cut of the line.
    cut: u64,
    /// The position follows a `\r`: a `\n` there is part of that line end.
    skip_lf: bool,
}

/// Cuts a stream of chunks into lines and pieces.
struct Splitter {
    line_start: u64,
    piece_start: u64,
    cut: u64,
    /// The bytes of the line from `piece_start`.
    line: Vec<u8>,
    skip_lf: bool,
    /// The position of the next byte.
    pos: u64,
}

impl Splitter {
    fn new(from: u64, anchor: &Anchor) -> Self {
        Self {
            line_start: anchor.line_start,
            piece_start: from,
            cut: anchor.cut,
            line: Vec::new(),
            skip_lf: anchor.skip_lf,
            pos: from,
        }
    }

    fn start_line(&mut self) {
        self.line_start = self.pos;
        self.piece_start = self.pos;
        self.cut = 1;
        self.line.clear();
    }

    fn feed(
        &mut self,
        mut rest: &[u8],
        visit: &mut impl FnMut(u64, &[u8]) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        while !rest.is_empty() {
            if std::mem::take(&mut self.skip_lf) && rest[0] == b'\n' {
                self.pos += 1;
                self.start_line();
                rest = &rest[1..];
                continue;
            }
            let end = rest.iter().position(|b| is_line_end(*b));
            let text = &rest[..end.unwrap_or(rest.len())];
            self.line.extend_from_slice(text);
            self.pos += text.len() as u64;
            self.cut_pieces(visit)?;
            let Some(end) = end else {
                break;
            };
            self.pos += 1;
            visit(self.piece_start, &self.line)?;
            self.start_line();
            self.skip_lf = rest[end] == b'\r';
            rest = &rest[end + 1..];
        }
        ControlFlow::Continue(())
    }

    /// Emits every piece of the line whose end is known: the cut is inside the bytes.
    fn cut_pieces(
        &mut self,
        visit: &mut impl FnMut(u64, &[u8]) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        loop {
            let at = to_usize(self.line_start + self.cut * CUT_STEP - self.piece_start);
            if at >= self.line.len() {
                return ControlFlow::Continue(());
            }
            let back = boundary_back(&self.line[at.saturating_sub(3)..=at]);
            let size = (at - back).max(1);
            visit(self.piece_start, &self.line[..size])?;
            self.line.drain(..size);
            self.piece_start += size as u64;
            self.cut += 1;
        }
    }

    /// The end of the stream: a last line without a line end is a line too. Nothing is
    /// left to stop, so the answer of `visit` does not matter.
    fn finish(&self, visit: &mut impl FnMut(u64, &[u8]) -> ControlFlow<()>) {
        if !self.line.is_empty() {
            visit(self.piece_start, &self.line).is_break();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::ops::Range;
    use std::sync::Arc;
    use timeshare_app::testing::{TestResult, World, expect_err};
    use timeshare_domain::ids::InstanceId;
    use timeshare_infra::FileLogSink;

    fn id() -> InstanceId {
        InstanceId("app.web.00000000.0".into())
    }

    /// A log with `rotated` as the rotated copy and `current` as the log.
    fn fixture(rotated: &str, current: &str) -> TestResult<(World, LogHistory)> {
        let world = World::new();
        if !rotated.is_empty() {
            world.logs().append_partial(&id(), rotated);
            world.logs().rotate(&id());
        }
        world.logs().append_partial(&id(), current);
        let history = LogHistory::open(&world.deps(), &id())?;
        Ok((world, history))
    }

    fn all(history: &LogHistory) -> TestResult<Vec<HistoryLine>> {
        Ok(history.lines_from(history.start(), usize::MAX)?)
    }

    fn texts(lines: &[HistoryLine]) -> Vec<String> {
        lines
            .iter()
            .map(|l| String::from_utf8_lossy(&l.bytes).into_owned())
            .collect()
    }

    fn none() -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn lines_span_the_rotated_and_the_current_file() -> TestResult {
        let (_world, history) = fixture("one\ntwo\n", "three\nfour\n")?;
        let lines = all(&history)?;
        assert_eq!(texts(&lines), ["one", "two", "three", "four"]);
        let positions: Vec<u64> = lines.iter().map(|l| l.pos.0).collect();
        assert_eq!(positions, [0, 4, 8, 14]);
        assert_eq!(history.end(), LogPos(19));
        assert_eq!(texts(&history.lines_from(LogPos(8), 1)?), ["three"]);
        assert_eq!(texts(&history.lines_before(LogPos(8), 2)?), ["one", "two"]);
        assert_eq!(texts(&history.lines_before(LogPos(8), 1)?), ["two"]);
        assert_eq!(texts(&history.lines_before(history.end(), 9)?).len(), 4);
        Ok(())
    }

    #[test]
    fn a_line_can_span_the_rotation() -> TestResult {
        let (_world, history) = fixture("one\ntw", "o\nthree")?;
        assert_eq!(texts(&all(&history)?), ["one", "two", "three"]);
        assert_eq!(
            texts(&history.lines_before(history.end(), 2)?),
            ["two", "three"]
        );
        Ok(())
    }

    #[test]
    fn the_ends_of_the_history_are_empty() -> TestResult {
        let (_world, history) = fixture("a\n", "b\n")?;
        assert_eq!(texts(&history.lines_before(history.start(), 5)?), none());
        assert_eq!(texts(&history.lines_from(history.end(), 5)?), none());
        assert_eq!(texts(&history.lines_from(history.start(), 0)?), none());
        assert_eq!(texts(&history.lines_before(history.end(), 0)?), none());
        let (_world, empty) = fixture("", "")?;
        assert_eq!((empty.start(), empty.end()), (LogPos(0), LogPos(0)));
        assert_eq!(texts(&all(&empty)?), none());
        assert_eq!(texts(&empty.lines_before(empty.end(), 3)?), none());
        Ok(())
    }

    #[test]
    fn carriage_return_ends_a_line() -> TestResult {
        let (_world, history) = fixture("", "a\rb\r\nc\r\r\nd\n\ne")?;
        assert_eq!(texts(&all(&history)?), ["a", "b", "c", "", "d", "", "e"]);
        let back = history.lines_before(history.end(), 100)?;
        assert_eq!(texts(&back), ["a", "b", "c", "", "d", "", "e"]);
        Ok(())
    }

    #[test]
    fn a_line_of_escape_codes_still_is_a_line() -> TestResult {
        let (_world, history) = fixture("", "\x1b[2J\nx\n")?;
        assert_eq!(texts(&all(&history)?), ["\x1b[2J", "x"]);
        Ok(())
    }

    #[test]
    fn a_carriage_return_at_the_end_does_not_make_an_extra_line_later() -> TestResult {
        let (world, mut history) = fixture("", "a\r")?;
        assert_eq!(texts(&all(&history)?), ["a"]);
        let held = history.end();
        assert_eq!(held, LogPos(2));
        world.logs().append_partial(&id(), "\nb");
        assert_eq!(history.refresh()?, Change::Grew);
        let lines = all(&history)?;
        assert_eq!(texts(&lines), ["a", "b"]);
        assert_eq!(lines[1].pos, LogPos(3));
        // The position held before the newline arrived still works.
        assert_eq!(texts(&history.lines_from(held, 5)?), ["b"]);
        assert_eq!(texts(&history.lines_before(held, 5)?), ["a"]);
        assert_eq!(texts(&history.lines_before(LogPos(3), 5)?), ["a"]);
        Ok(())
    }

    #[test]
    fn partial_last_line_is_returned() -> TestResult {
        let (world, mut history) = fixture("", "one\ntw")?;
        let lines = all(&history)?;
        assert_eq!(texts(&lines), ["one", "tw"]);
        assert_eq!(lines[1].pos, LogPos(4));
        world.logs().append_partial(&id(), "o\nthree\n");
        assert_eq!(history.refresh()?, Change::Grew);
        let grown = all(&history)?;
        assert_eq!(texts(&grown), ["one", "two", "three"]);
        assert_eq!(grown[1].pos, LogPos(4));
        Ok(())
    }

    #[test]
    fn the_snapshot_ends_where_the_refresh_ended() -> TestResult {
        let (world, history) = fixture("", "one\ntw")?;
        world.logs().append_partial(&id(), "o\nmore\n");
        assert_eq!(texts(&all(&history)?), ["one", "tw"]);
        Ok(())
    }

    #[test]
    fn refresh_tells_same_grew_and_rotated() -> TestResult {
        let (world, mut history) = fixture("", "one\n")?;
        assert_eq!(history.refresh()?, Change::Same);
        world.logs().append(&id(), "two");
        assert_eq!(history.refresh()?, Change::Grew);
        world.logs().rotate(&id());
        assert_eq!(history.refresh()?, Change::Rotated);
        assert_eq!(history.refresh()?, Change::Same);
        Ok(())
    }

    #[test]
    fn rotation_is_seen_when_the_log_grew_past_its_old_size() -> TestResult {
        let (world, mut history) = fixture("", "a\n")?;
        world.logs().rotate(&id());
        world.logs().append(&id(), "bbbbbbbbbbbb");
        assert_eq!(history.refresh()?, Change::Rotated);
        assert_eq!(texts(&all(&history)?), ["a", "bbbbbbbbbbbb"]);
        Ok(())
    }

    #[test]
    fn rotation_while_scrolled_keeps_the_line() -> TestResult {
        let (world, mut history) = fixture("", "one\ntwo\nthree\n")?;
        let held = all(&history)?[1].pos;
        world.logs().rotate(&id());
        world.logs().append(&id(), "four");
        assert_eq!(history.refresh()?, Change::Rotated);
        let moved = history.rebase(held);
        assert_eq!(texts(&history.lines_from(moved, 2)?), ["two", "three"]);
        assert_eq!(
            texts(&history.lines_from(history.rebase(LogPos(0)), 1)?),
            ["one"]
        );

        // With a rotated part before the rotation, the line moves by its length.
        let (world, mut history) = fixture("r1\nr2\n", "a\nb\n")?;
        let held = all(&history)?[3].pos;
        world.logs().rotate(&id());
        assert_eq!(history.refresh()?, Change::Rotated);
        assert_eq!(history.rebase(held), LogPos(2));
        assert_eq!(texts(&history.lines_from(history.rebase(held), 1)?), ["b"]);
        Ok(())
    }

    #[test]
    fn rotation_is_seen_when_only_the_current_file_shrank() -> TestResult {
        // The rotated copy has the same size before and after.
        let (world, mut history) = fixture("ab\n", "cd\n")?;
        world.logs().rotate(&id());
        assert_eq!(history.refresh()?, Change::Rotated);
        assert_eq!(history.rebase(LogPos(3)), history.start());
        assert_eq!(texts(&all(&history)?), ["cd"]);
        Ok(())
    }

    #[test]
    fn second_rotation_moves_to_the_start() -> TestResult {
        let (world, mut history) = fixture("r1\n", "a\nb\n")?;
        let held = all(&history)?[1].pos;
        world.logs().rotate(&id());
        assert_eq!(history.refresh()?, Change::Rotated);
        let first = history.rebase(held);
        assert_eq!(texts(&history.lines_from(first, 1)?), ["a"]);
        // A position in the part that the rotation deletes goes to the start.
        assert_eq!(history.rebase(LogPos(0)), history.start());

        world.logs().append(&id(), "c");
        world.logs().rotate(&id());
        assert_eq!(history.refresh()?, Change::Rotated);
        let second = history.rebase(first);
        assert_eq!(second, history.start());
        assert_eq!(texts(&history.lines_from(second, 1)?), ["c"]);
        Ok(())
    }

    #[test]
    fn one_giant_line_is_cut_into_pieces() -> TestResult {
        const SIZE: usize = 5 * 1024 * 1024;
        for unit in ["x", "\u{e9}"] {
            let (_world, history) = fixture("", &unit.repeat(SIZE / unit.len()))?;
            let lines = all(&history)?;
            assert!(lines.iter().all(|l| l.bytes.len() <= MAX_LINE));
            assert!(lines.iter().all(|l| std::str::from_utf8(&l.bytes).is_ok()));
            assert_eq!(lines.iter().map(|l| l.bytes.len()).sum::<usize>(), SIZE);
            assert!(
                lines
                    .windows(2)
                    .all(|w| w[0].pos.0 + w[0].bytes.len() as u64 == w[1].pos.0)
            );
            let tail = history.lines_before(history.end(), 5)?;
            assert_eq!(tail, lines[lines.len() - 5..]);
            let middle = &lines[100..105];
            assert_eq!(history.lines_from(middle[0].pos, 5)?, middle);
            assert_eq!(history.lines_before(middle[4].pos, 4)?, middle[..4]);
        }
        Ok(())
    }

    fn search_log() -> TestResult<(World, LogHistory)> {
        fixture(
            "",
            "alpha\n\x1b[31mBe\x1b[0mTa\nGAMMA \u{c9}t\u{e9}\nbeta again\n",
        )
    }

    #[test]
    fn search_is_case_insensitive_and_ignores_colors() -> TestResult {
        let (_world, history) = search_log()?;
        let lines = all(&history)?;
        let (second, third, fourth) = (lines[1].pos, lines[2].pos, lines[3].pos);
        assert_eq!(
            history.search("beta", history.start(), Dir::Forward)?,
            Some(second)
        );
        assert_eq!(history.search("BETA", second, Dir::Forward)?, Some(fourth));
        assert_eq!(history.search("beta", fourth, Dir::Forward)?, None);
        assert_eq!(
            history.search("beta", history.end(), Dir::Back)?,
            Some(fourth)
        );
        assert_eq!(history.search("beta", fourth, Dir::Back)?, Some(second));
        assert_eq!(history.search("beta", second, Dir::Back)?, None);
        assert_eq!(
            history.search("\u{e9}T\u{c9}", history.start(), Dir::Forward)?,
            Some(third)
        );
        assert_eq!(
            history.search("gamma", history.start(), Dir::Forward)?,
            Some(third)
        );
        assert_eq!(history.search("", history.start(), Dir::Forward)?, None);
        assert_eq!(
            history.search("nowhere", history.start(), Dir::Forward)?,
            None
        );
        // The match is in the text, not in the escape codes.
        assert_eq!(history.search("31m", history.start(), Dir::Forward)?, None);
        Ok(())
    }

    #[test]
    fn search_finds_a_match_across_a_chunk_edge() -> TestResult {
        // 655 lines of 100 bytes, then a line that starts 36 bytes before the 64 KiB edge.
        let filler = format!("{}\n", "x".repeat(99)).repeat(655);
        let line = format!("{}needle\n", "y".repeat(33));
        let (_world, history) = fixture("", &format!("{filler}{line}tail\n"))?;
        let pos = LogPos(65_500);
        assert_eq!(
            history.search("needle", history.start(), Dir::Forward)?,
            Some(pos)
        );
        assert_eq!(
            history.search("needle", history.end(), Dir::Back)?,
            Some(pos)
        );
        assert_eq!(
            history.search("yneedle", LogPos(1), Dir::Forward)?,
            Some(pos)
        );

        // A backward scan reads windows from the end: here the first one starts inside "needle".
        let more = format!(
            "{}{}\n",
            format!("{}\n", "z".repeat(99)).repeat(655),
            "k".repeat(30)
        );
        let (_world, history) = fixture("", &format!("{filler}{line}{more}"))?;
        assert_eq!(history.end(), LogPos(65_500 + 40 + 65_500 + 31));
        assert_eq!(
            history.search("needle", history.end(), Dir::Back)?,
            Some(pos)
        );
        assert_eq!(
            history.search("needle", history.start(), Dir::Forward)?,
            Some(pos)
        );
        let back = history.lines_before(history.end(), 700)?;
        assert_eq!(back.len(), 700);
        assert_eq!(back[43].pos, pos);
        assert_eq!(back[699].bytes, "k".repeat(30).into_bytes());
        Ok(())
    }

    #[test]
    fn search_works_over_a_log_in_two_files() -> TestResult {
        let (_world, history) = fixture("one\nneedle\n", "two\nneedle too\n")?;
        let lines = all(&history)?;
        assert_eq!(
            history.search("needle", history.start(), Dir::Forward)?,
            Some(lines[1].pos)
        );
        assert_eq!(
            history.search("needle", lines[1].pos, Dir::Forward)?,
            Some(lines[3].pos)
        );
        assert_eq!(
            history.search("needle", lines[3].pos, Dir::Back)?,
            Some(lines[1].pos)
        );
        Ok(())
    }

    #[test]
    fn search_over_a_large_log_on_disk() -> TestResult {
        const LINES: usize = 200_000;
        let dir = tempfile::tempdir()?;
        let sink = FileLogSink::new(dir.path().to_path_buf());
        let line = format!("{}\n", "x".repeat(79));
        let mut text = line.repeat(LINES);
        text.push_str("the NEEDLE line\n");
        text.push_str(&line);
        std::fs::create_dir_all(dir.path().join("logs"))?;
        std::fs::write(dir.path().join("logs/a.log"), &text)?;
        let mut deps = World::new().deps();
        deps.logs = Arc::new(sink);
        let history = LogHistory::open(&deps, &InstanceId("a".into()))?;
        let found = history.search("needle", history.start(), Dir::Forward)?;
        assert_eq!(found, Some(LogPos(80 * LINES as u64)));
        assert_eq!(history.search("needle", history.end(), Dir::Back)?, found);
        assert_eq!(
            history.search("absent", history.start(), Dir::Forward)?,
            None
        );
        assert_eq!(history.search("absent", history.end(), Dir::Back)?, None);
        Ok(())
    }

    #[test]
    fn a_log_that_shrinks_after_a_refresh_is_an_error_not_a_panic() -> TestResult {
        let dir = tempfile::tempdir()?;
        let mut deps = World::new().deps();
        deps.logs = Arc::new(FileLogSink::new(dir.path().to_path_buf()));
        let path = dir.path().join("logs/a.log");
        std::fs::create_dir_all(dir.path().join("logs"))?;
        std::fs::write(&path, "line\n".repeat(1000))?;
        let history = LogHistory::open(&deps, &InstanceId("a".into()))?;
        std::fs::write(&path, "line\n")?;
        let _ = expect_err(history.lines_before(history.end(), 3))?;
        assert_eq!(history.lines_from(history.start(), 10)?.len(), 1);
        Ok(())
    }

    #[test]
    fn the_history_can_move_to_a_worker_thread() -> TestResult {
        let (_world, history) = fixture("a\n", "b\n")?;
        let lines = std::thread::spawn(move || history.lines_from(LogPos(0), 9)).join();
        assert_eq!(lines.map_err(|_| "the worker panicked")??.len(), 2);
        Ok(())
    }

    /// The lines of `text` by the rule: `\n`, `\r\n` and `\r` end a line; no empty last line.
    fn reference(text: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\n' => lines.push(std::mem::take(&mut cur)),
                '\r' => {
                    chars.next_if_eq(&'\n');
                    lines.push(std::mem::take(&mut cur));
                }
                c => cur.push(c),
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    /// Joins the pieces of one line again: a piece that ends where the next starts.
    fn merged(lines: &[HistoryLine]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut prev_end = None;
        for line in lines {
            let text = String::from_utf8_lossy(&line.bytes);
            match (out.last_mut(), prev_end) {
                (Some(last), Some(end)) if end == line.pos.0 => last.push_str(&text),
                _ => out.push(text.into_owned()),
            }
            prev_end = Some(line.pos.0 + line.bytes.len() as u64);
        }
        out
    }

    fn log_text() -> impl Strategy<Value = String> {
        let length = prop_oneof![9 => 0usize..40, 1 => MAX_LINE - 6..MAX_LINE * 2 + 40];
        let line = (
            length,
            prop::sample::select(vec!["a", "\u{e9}", "\u{4e16}", "\u{1f600}"]),
            prop::sample::select(vec!["\n", "\r", "\r\n"]),
        )
            .prop_map(|(n, unit, end)| format!("{}{end}", unit.repeat(n)));
        (
            prop::collection::vec(line, 0..8),
            prop::option::of("[a-z\u{e9}]{0,30}"),
        )
            .prop_map(|(lines, last)| lines.concat() + &last.unwrap_or_default())
    }

    fn fail(e: impl std::fmt::Debug) -> TestCaseError {
        TestCaseError::fail(format!("{e:?}"))
    }

    /// `text` cut at a character, chosen by `split`.
    fn halves(text: &str, split: usize) -> (&str, &str) {
        let at = split % (text.chars().count() + 1);
        let cut = text
            .char_indices()
            .map(|(i, _)| i)
            .nth(at)
            .unwrap_or(text.len());
        text.split_at(cut)
    }

    fn check_paging(history: &LogHistory, text: &str, step: usize) -> TestResult {
        let lines = all(history)?;
        assert_eq!(merged(&lines), reference(text));
        for line in &lines {
            assert!(line.bytes.len() <= MAX_LINE);
            assert!(std::str::from_utf8(&line.bytes).is_ok());
        }
        assert!(lines.windows(2).all(|w| w[0].pos < w[1].pos));

        let mut chain = Vec::new();
        let mut pos = history.end();
        while pos > history.start() {
            let page = history.lines_before(pos, step)?;
            assert!(!page.is_empty() && page.len() <= step);
            pos = page[0].pos;
            chain.splice(0..0, page);
        }
        assert_eq!(chain, lines);

        for (i, line) in lines.iter().enumerate() {
            let from: Range<usize> = i..(i + step).min(lines.len());
            assert_eq!(history.lines_from(line.pos, step)?, lines[from]);
            let before = history.lines_before(line.pos, step)?;
            assert_eq!(before, lines[i.saturating_sub(step)..i]);
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn paging_back_and_forth_gives_the_same_lines(text in log_text(), step in 1usize..6) {
            let (_world, history) = fixture("", &text).map_err(fail)?;
            check_paging(&history, &text, step).map_err(fail)?;
        }

        #[test]
        fn the_same_text_in_two_files_gives_the_same_lines(
            text in log_text(),
            split in 0usize..2000,
        ) {
            let (rotated, current) = halves(&text, split);
            let (_world, history) = fixture(rotated, current).map_err(fail)?;
            check_paging(&history, &text, 3).map_err(fail)?;
        }

        #[test]
        fn a_growing_log_keeps_the_positions_of_its_lines(text in log_text(), split in 0usize..2000) {
            let (head, tail) = halves(&text, split);
            let (world, mut history) = fixture("", head).map_err(fail)?;
            let before = all(&history).map_err(fail)?;
            world.logs().append_partial(&id(), tail);
            history.refresh().map_err(fail)?;
            let after = all(&history).map_err(fail)?;
            prop_assert_eq!(merged(&after), reference(&text));
            prop_assert!(after.len() >= before.len());
            for (i, line) in before.iter().enumerate() {
                prop_assert_eq!(line.pos, after[i].pos);
                if i + 1 < before.len() {
                    prop_assert_eq!(&line.bytes, &after[i].bytes);
                }
            }
        }
    }
}
