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
pub(crate) const MAX_LINE: usize = 16 * 1024;
/// The distance between two cuts of a long line. A cut moves back at most 3 bytes.
const CUT_STEP: u64 = MAX_LINE as u64 - 3;
const CHUNK: usize = 64 * 1024;
/// Refreshes in a row that see the same size of a rotated copy that differs from the
/// snapshot, with a current file that did not shrink, before the copy counts as failed or
/// replaced. A real copy of 20 MB takes about 50 ms and its truncate follows at once.
const STALL_REFRESHES: u32 = 10;
/// Refreshes in all that a rotation may be under way. A copy that fails and retries changes
/// its size on every refresh and would never stand still.
const GIVE_UP_REFRESHES: u32 = 50;

/// A byte position in the rotated copy followed by the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LogPos(pub u64);

/// One line, or one piece of a long line, without its line end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryLine {
    pub(crate) pos: LogPos,
    pub(crate) bytes: Vec<u8>,
}

/// What a refresh found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Same,
    Grew,
    /// Positions held from before must go through [`LogHistory::rebase`].
    Rotated,
}

/// The direction of a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dir {
    Back,
    Forward,
}

/// The history of one log, as of the last refresh. It reads through the log port, so it
/// can move to a worker thread.
pub(crate) struct LogHistory {
    logs: Arc<dyn LogSink>,
    id: InstanceId,
    rotated: u64,
    current: u64,
    /// The length of the rotated copy before the last change of it.
    shift: u64,
    /// Where the old current file starts in the new numbering: 0 after a rotation (the
    /// rotated copy is the old current file), the new rotated size after a copy that
    /// failed or was replaced.
    base: u64,
    under_way: Option<UnderWay>,
}

/// What the refreshes saw of a rotated copy that has another size than the snapshot's while
/// the current file did not shrink.
#[derive(Clone, Copy)]
struct UnderWay {
    size: u64,
    /// The refreshes in a row that saw `size`.
    same: u32,
    /// The refreshes in all.
    total: u32,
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

/// How far a cut at the last byte of `window` (4 bytes) moves back to reach the start of a
/// UTF-8 character. 0 when the bytes are not valid UTF-8.
fn boundary_back(window: &[u8]) -> usize {
    (0..=3)
        .find(|back| !is_continuation(window[3 - back]))
        .unwrap_or(0)
}

impl LogHistory {
    pub(crate) fn open(deps: &Deps, id: &InstanceId) -> Result<Self, AppError> {
        let mut history = Self {
            logs: Arc::clone(&deps.logs),
            id: id.clone(),
            rotated: 0,
            current: 0,
            shift: 0,
            base: 0,
            under_way: None,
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

    /// Looks at the sizes of the log again. A rotation (`rotate_if_large` copies the log to
    /// the rotated copy, and then truncates the log) shows as a shorter current file. While
    /// the rotated copy has another size and the current file did not shrink, a rotation is
    /// under way, and the refresh keeps the snapshot and answers [`Change::Same`]. It ends
    /// when:
    /// - the current file shrinks: a rotation;
    /// - the size of the copy stood still over two refreshes and is as large as the old
    ///   current file: a rotation, and the log grew past its old size after the truncate;
    /// - `STALL_REFRESHES` refreshes in a row saw the same size, or `GIVE_UP_REFRESHES`
    ///   refreshes in all: the copy failed or was replaced, or both files are new. That is
    ///   no rotation, but the snapshot is taken again, and `Rotated` tells to rebase.
    ///
    /// A rotation that leaves the rotated copy at its size, with a current file that grew
    /// past its old size before the refresh, is not seen. While a rotation is under way,
    /// reads over the old boundary can fail or end early; that ends with the state.
    pub(crate) fn refresh(&mut self) -> Result<Change, AppError> {
        let (rotated, current) = self.sizes()?;
        if current < self.current {
            return Ok(self.take(rotated, current, 0));
        }
        if rotated != self.rotated {
            return Ok(self.copy_under_way(rotated, current));
        }
        self.under_way = None;
        let change = if current > self.current {
            Change::Grew
        } else {
            Change::Same
        };
        self.current = current;
        Ok(change)
    }

    fn copy_under_way(&mut self, rotated: u64, current: u64) -> Change {
        let seen = self.under_way.take();
        let same = seen.filter(|w| w.size == rotated).map_or(1, |w| w.same + 1);
        let total = seen.map_or(1, |w| w.total + 1);
        if same >= 2 && rotated >= self.current {
            return self.take(rotated, current, 0);
        }
        if same >= STALL_REFRESHES || total >= GIVE_UP_REFRESHES {
            return self.take(rotated, current, rotated);
        }
        self.under_way = Some(UnderWay {
            size: rotated,
            same,
            total,
        });
        Change::Same
    }

    /// Takes the new sizes. `base` is where the old current file starts in the new numbering.
    fn take(&mut self, rotated: u64, current: u64, base: u64) -> Change {
        self.shift = self.rotated;
        self.base = base;
        (self.rotated, self.current) = (rotated, current);
        self.under_way = None;
        Change::Rotated
    }

    /// Moves a position that was held before the last [`Change::Rotated`] to the new
    /// numbering. A position in the old current file keeps its line: after a rotation that
    /// file is the rotated copy, and after a copy that failed or was replaced it follows
    /// the new copy. A position in the old rotated copy is gone with it and goes to
    /// [`Self::start`].
    pub(crate) fn rebase(&self, pos: LogPos) -> LogPos {
        let moved = if pos.0 < self.shift {
            0
        } else {
            pos.0 - self.shift + self.base
        };
        LogPos(moved.min(self.end().0))
    }

    #[expect(
        clippy::unused_self,
        reason = "the start is always 0; the method stands beside `end` so that callers read both off the history"
    )]
    pub(crate) fn start(&self) -> LogPos {
        LogPos(0)
    }

    pub(crate) fn end(&self) -> LogPos {
        LogPos(self.total())
    }

    fn total(&self) -> u64 {
        self.rotated + self.current
    }

    /// Up to `n` lines from `from`, which is `start`, `end`, or the position of a line
    /// that this history returned. The last line may have no line end yet.
    pub(crate) fn lines_from(&self, from: LogPos, n: usize) -> Result<Vec<HistoryLine>, AppError> {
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
    pub(crate) fn lines_before(
        &self,
        before: LogPos,
        n: usize,
    ) -> Result<Vec<HistoryLine>, AppError> {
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
    pub(crate) fn search(
        &self,
        needle: &str,
        from: LogPos,
        dir: Dir,
    ) -> Result<Option<LogPos>, AppError> {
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
            if Self::pieces_back(&mut back, start, end, &mut visit)?.is_break() || start == 0 {
                return Ok(());
            }
            end = back.content_end(start)?;
        }
    }

    /// The pieces of the line `start..end`, last first.
    fn pieces_back(
        back: &mut Back<'_>,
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
                back.cover(at - 3, piece_end)?;
                at - boundary_back(&back.bytes(at - 3, 4)?) as u64
            };
            back.cover(piece_start, piece_end)?;
            let bytes = back.bytes(piece_start, to_usize(piece_end - piece_start))?;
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
        self.load(i + 1)
    }

    /// Loads the window that ends at `end`.
    fn load(&mut self, end: u64) -> Result<(), AppError> {
        let lo = end.saturating_sub(CHUNK as u64);
        self.window = self.history.read_exact_range(lo, to_usize(end - lo))?;
        self.lo = lo;
        Ok(())
    }

    /// Makes the window hold `from..to` when it does not yet; the window then ends at `to`.
    fn cover(&mut self, from: u64, to: u64) -> Result<(), AppError> {
        if from >= self.lo && to <= self.lo + self.window.len() as u64 {
            return Ok(());
        }
        self.load(to)
    }

    /// The bytes `start..start + len`: from the window when they are in it, else from the log.
    fn bytes(&self, start: u64, len: usize) -> Result<Vec<u8>, AppError> {
        let from = start.checked_sub(self.lo).map(to_usize);
        match from.and_then(|from| self.window.get(from..from + len)) {
            Some(bytes) => Ok(bytes.to_vec()),
            None => self.history.read_exact_range(start, len),
        }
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
            // A cut is at least CUT_STEP - 3 bytes after the start of its piece.
            let size = at - boundary_back(&self.line[at - 3..=at]);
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
mod tests;
