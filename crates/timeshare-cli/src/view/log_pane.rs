//! The log pane of one instance: the lines that are loaded, where the view is, the search
//! and the selection. It is pure. The worker reads the log (one `LogHistory` per open
//! instance) and answers the requests that it makes.
//!
//! Worker contract:
//! - A [`PageRequest`] is answered by one [`PageResult`] with the same `id`. The worker
//!   calls `LogHistory::refresh` first when `refresh` is set, and only then. Requests of one
//!   instance are answered in the order they came.
//! - [`Anchor::End`] asks for the last `before` lines. [`Anchor::Top`] asks for up to
//!   `before` lines before `held.top` and up to `after` lines from `held.top` on.
//! - When the refresh says `Rotated`, the worker moves every position of `held` through
//!   `LogHistory::rebase`, reads the page at the moved `held.top`, and answers
//!   `rotated: true` with the moved `held`. Without a rotation `held` comes back as it was.
//! - A [`SearchRequest`] is answered by one [`SearchResult`]. The search starts at `from`
//!   (the line at `from` counts only when `inclusive`) and goes in `dir`; the worker does
//!   not wrap, the model asks again.
//!
//! Scrolling moves by rows. A wrapped line can show only in part, so the top of the view is
//! the position of a line and a row offset in it. The model keeps raw lines and wraps with
//! [`wrap`], the function that the renderer uses too.

use crate::view::ansi::{Piece, plain, styled};
use crate::view::history::{Dir, HistoryLine, LogPos};
use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::Span;
use std::collections::BTreeMap;
use timeshare_app::error::AppError;
use timeshare_domain::ids::InstanceId;

/// The most lines that one copy has.
pub(crate) const MAX_COPY: usize = 5000;

/// Where a page starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Anchor {
    End,
    /// `Held::top`.
    Top,
}

/// The positions that the model keeps outside the loaded lines. A refresh that rotates the
/// log moves them, so they travel with the request and come back with the result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) top: Option<LogPos>,
    pub(crate) anchor: Option<LogPos>,
    pub(crate) cursor: Option<LogPos>,
    pub(crate) found: Option<LogPos>,
}

impl Held {
    /// The position in `back` that stands where `pos` stands in `self`.
    fn translate(&self, back: &Self, pos: LogPos) -> Option<LogPos> {
        [
            (self.top, back.top),
            (self.anchor, back.anchor),
            (self.cursor, back.cursor),
            (self.found, back.found),
        ]
        .into_iter()
        .find(|(from, _)| *from == Some(pos))
        .and_then(|(_, to)| to)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PageRequest {
    pub(crate) id: u64,
    pub(crate) instance: InstanceId,
    /// Only the tick of the selected tab sets it.
    pub(crate) refresh: bool,
    pub(crate) from: Anchor,
    pub(crate) before: usize,
    pub(crate) after: usize,
    pub(crate) held: Held,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Page {
    /// In log order, from the first line that was read.
    pub(crate) lines: Vec<HistoryLine>,
    pub(crate) log_end: LogPos,
    pub(crate) more_before: bool,
    /// There may be lines after the last one: it is false only when the read reached the end.
    pub(crate) more_after: bool,
    /// The refresh rotated the log.
    pub(crate) rotated: bool,
    pub(crate) held: Held,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PageResult {
    pub(crate) id: u64,
    pub(crate) page: Result<Page, AppError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchRequest {
    pub(crate) id: u64,
    pub(crate) instance: InstanceId,
    pub(crate) needle: String,
    pub(crate) from: LogPos,
    pub(crate) dir: Dir,
    /// The line at `from` counts too.
    pub(crate) inclusive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchResult {
    pub(crate) id: u64,
    pub(crate) instance: InstanceId,
    pub(crate) found: Result<Option<LogPos>, AppError>,
}

/// A line with what the pane computed of it for the width it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadedLine {
    pub(crate) line: HistoryLine,
    pub(crate) pieces: Vec<Piece>,
    pub(crate) rows: usize,
}

impl LoadedLine {
    fn new(line: HistoryLine, width: u16) -> Self {
        let pieces = styled(&line.bytes);
        let rows = wrap_rows(&pieces, width);
        Self { line, pieces, rows }
    }
}

/// What the renderer draws: `lines` from the first visible one, and the rows to skip at the
/// top of the first. It draws rows until the pane is full.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Visible<'a> {
    pub(crate) lines: &'a [LoadedLine],
    pub(crate) skip: usize,
}

/// What an answer to a page request changes outside the pane.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PageOutcome {
    /// The need that waited while the request was in flight.
    pub(crate) next: Option<PageRequest>,
    pub(crate) status: Option<String>,
    pub(crate) rotated: bool,
}

/// What an answer to a search changes outside the pane.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FoundOutcome {
    /// The search that goes on after a wrap.
    pub(crate) request: Option<SearchRequest>,
    pub(crate) status: Option<String>,
    /// The view moved to a match.
    pub(crate) jumped: bool,
}

#[derive(Clone, Copy, Debug)]
struct Top {
    pos: LogPos,
    row: usize,
}

#[derive(Debug)]
struct InFlight {
    id: u64,
    sent: Held,
}

#[derive(Debug)]
struct Pending {
    id: u64,
    dir: Dir,
    wrapped: bool,
}

#[derive(Debug, Default)]
struct Search {
    needle: Option<String>,
    found: Option<LogPos>,
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Selection {
    anchor: LogPos,
    cursor: LogPos,
    /// The selected lines, kept as they were when they were taken in.
    text: BTreeMap<LogPos, Vec<u8>>,
}

#[derive(Debug)]
pub(crate) struct LogPane {
    instance: InstanceId,
    width: u16,
    height: u16,
    lines: Vec<LoadedLine>,
    more_before: bool,
    more_after: bool,
    log_end: LogPos,
    follow: bool,
    /// Where the view is while `follow` is off.
    top: Option<Top>,
    next_id: u64,
    in_flight: Option<InFlight>,
    /// A need that came while a request was in flight; the flag is whether any of them
    /// wanted a refresh.
    queued: Option<bool>,
    /// Rows that were scrolled before the page of a jump arrived.
    pending_rows: i64,
    search: Search,
    selection: Option<Selection>,
}

impl LogPane {
    pub(crate) fn new(instance: InstanceId) -> Self {
        Self {
            instance,
            width: 80,
            height: 24,
            lines: Vec::new(),
            more_before: false,
            more_after: false,
            log_end: LogPos(0),
            follow: true,
            top: None,
            next_id: 0,
            in_flight: None,
            queued: None,
            pending_rows: 0,
            search: Search::default(),
            selection: None,
        }
    }

    pub(crate) fn set_size(&mut self, width: u16, height: u16) {
        self.height = height.max(1);
        if width != self.width {
            self.width = width;
            for l in &mut self.lines {
                l.rows = wrap_rows(&l.pieces, width);
            }
        }
    }

    pub(crate) fn follow(&self) -> bool {
        self.follow
    }

    #[cfg(test)]
    pub(crate) fn lines(&self) -> &[LoadedLine] {
        &self.lines
    }

    pub(crate) fn needle(&self) -> Option<&str> {
        self.search.needle.as_deref()
    }

    /// The line of the last match.
    pub(crate) fn matched(&self) -> Option<LogPos> {
        self.search.found
    }

    /// The position of the top line while the view does not follow.
    pub(crate) fn top_pos(&self) -> Option<LogPos> {
        self.top.filter(|_| !self.follow).map(|t| t.pos)
    }

    pub(crate) fn visible(&self, height: u16) -> Visible<'_> {
        let (index, skip) = self.top_cell(usize::from(height));
        Visible {
            lines: self.lines.get(index..).unwrap_or_default(),
            skip,
        }
    }

    /// Follows the end again, or stops where the view is.
    pub(crate) fn set_follow(&mut self, on: bool) {
        if on {
            self.follow = true;
            self.top = None;
            self.pending_rows = 0;
        } else if self.follow {
            let (index, row) = self.follow_top(self.rows_high());
            if let Some(line) = self.lines.get(index) {
                self.top = Some(Top {
                    pos: line.line.pos,
                    row,
                });
                self.follow = false;
            }
        }
    }

    /// Goes to the start of the log; the lines come with the next page.
    pub(crate) fn jump_to_start(&mut self) {
        self.follow = false;
        self.pending_rows = 0;
        self.top = Some(Top {
            pos: LogPos(0),
            row: 0,
        });
    }

    /// Moves the view by `rows` (up when negative). Up stops follow. Down stops at the last
    /// row, and a view that gets there follows again, unless a selection is going on. The
    /// view stays inside the lines that are loaded; the next page loads more around it.
    /// While the page of a jump (search, Home) is on its way the rows wait for it, so that
    /// the jump is not lost.
    pub(crate) fn scroll(&mut self, rows: i64) {
        if rows < 0 {
            self.set_follow(false);
        } else if self.follow {
            return;
        }
        if !self.top_loaded() {
            self.pending_rows = self.pending_rows.saturating_add(rows);
            return;
        }
        if self.lines.is_empty() {
            return;
        }
        let height = self.rows_high();
        let limit = (!self.more_after).then(|| self.follow_top(height));
        let mut cell = self.top_cell(height);
        for _ in 0..rows.unsigned_abs() {
            let moved = if rows < 0 {
                self.step_up(cell)
            } else {
                self.step_down(cell)
                    .filter(|c| limit.is_none_or(|m| *c <= m))
            };
            let Some(next) = moved else { break };
            cell = next;
        }
        if rows > 0 && !self.selecting() && limit.is_some_and(|m| cell >= m) {
            self.set_follow(true);
            return;
        }
        self.top = self.lines.get(cell.0).map(|l| Top {
            pos: l.line.pos,
            row: cell.1,
        });
    }

    /// The top line is among the lines that are loaded (or the view follows the end).
    fn top_loaded(&self) -> bool {
        match self.top.filter(|_| !self.follow) {
            Some(top) => self
                .lines
                .binary_search_by_key(&top.pos, |l| l.line.pos)
                .is_ok(),
            None => true,
        }
    }

    /// A page of lines for the view as it is now. When a request is in flight, the need is
    /// kept (the newest replaces an older one, and a refresh need stays) and goes out when
    /// the answer comes.
    pub(crate) fn want_page(&mut self, refresh: bool) -> Option<PageRequest> {
        if self.in_flight.is_some() {
            self.queued = Some(self.queued.unwrap_or(false) || refresh);
            return None;
        }
        Some(self.build_request(refresh))
    }

    fn build_request(&mut self, refresh: bool) -> PageRequest {
        self.next_id += 1;
        let height = self.rows_high();
        let top = self.top_pos();
        let held = Held {
            top,
            anchor: self.selection.as_ref().map(|s| s.anchor),
            cursor: self.selection.as_ref().map(|s| s.cursor),
            found: self.search.found,
        };
        let (from, before, after) = if top.is_some() {
            (Anchor::Top, 2 * height, 3 * height)
        } else {
            (Anchor::End, 3 * height, 0)
        };
        self.in_flight = Some(InFlight {
            id: self.next_id,
            sent: held.clone(),
        });
        PageRequest {
            id: self.next_id,
            instance: self.instance.clone(),
            refresh,
            from,
            before,
            after,
            held,
        }
    }

    /// Takes the answer to the request in flight. An answer to any other request is
    /// ignored.
    pub(crate) fn apply_page(&mut self, result: PageResult) -> PageOutcome {
        let mut outcome = PageOutcome::default();
        let Some(flight) = self.in_flight.take_if(|f| f.id == result.id) else {
            return outcome;
        };
        let for_this_top = flight.sent.top.is_some() && flight.sent.top == self.top_pos();
        match result.page {
            Err(e) => outcome.status = Some(format!("could not read the log: {e}")),
            Ok(page) => {
                outcome.rotated = page.rotated;
                if page.rotated {
                    outcome.status = self.rebase(&flight.sent, &page.held, page.log_end);
                }
                self.lines = page
                    .lines
                    .into_iter()
                    .map(|l| LoadedLine::new(l, self.width))
                    .collect();
                self.more_before = page.more_before;
                self.more_after = page.more_after;
                self.log_end = page.log_end;
                if for_this_top {
                    self.settle_jump();
                }
            }
        }
        outcome.next = self
            .queued
            .take()
            .map(|refresh| self.build_request(refresh));
        outcome
    }

    /// The page that answers a request for the current top has come. The rows that waited
    /// for it apply when it has the top line. When it has not (the log is empty, shorter, or
    /// the top is past its end after a rotation) the top moves into the page and the rows
    /// are dropped, so that no further request is needed.
    fn settle_jump(&mut self) {
        let waiting = std::mem::take(&mut self.pending_rows);
        let Some(top) = self.top.filter(|_| !self.follow) else {
            return;
        };
        if self.top_loaded() {
            if waiting != 0 {
                self.scroll(waiting);
                self.queued.get_or_insert(false);
            }
        } else if self.lines.is_empty() {
            self.follow = true;
            self.top = None;
        } else {
            let at = self.lines.partition_point(|l| l.line.pos < top.pos);
            let line = &self.lines[at.min(self.lines.len() - 1)];
            self.top = Some(Top {
                pos: line.line.pos,
                row: 0,
            });
        }
    }

    /// The log rotated. The positions that the request carried come back moved. A top that
    /// the view moved after the request left is moved by the same shift (a view that was at
    /// the end then follows the end). The selection ends, for its lines have old numbers.
    /// The answer says what the user lost.
    fn rebase(&mut self, sent: &Held, back: &Held, log_end: LogPos) -> Option<String> {
        let shift = [
            (sent.top, back.top),
            (sent.anchor, back.anchor),
            (sent.cursor, back.cursor),
            (sent.found, back.found),
        ]
        .into_iter()
        .find_map(|(from, to)| Some(i128::from(to?.0) - i128::from(from?.0)));
        let moved = |pos: LogPos| {
            sent.translate(back, pos).or_else(|| {
                let at = (i128::from(pos.0) + shift?).clamp(0, i128::from(log_end.0));
                Some(LogPos(u64::try_from(at).ok()?))
            })
        };
        if let Some(top) = self.top {
            match moved(top.pos).filter(|_| sent.top.is_some()) {
                Some(pos) => self.top = Some(Top { pos, ..top }),
                None => self.set_follow(true),
            }
        }
        self.search.found = self.search.found.and_then(moved);
        let mut lost = Vec::new();
        if self.selection.take().is_some() {
            lost.push("the selection ended");
        }
        if self.search.pending.take().is_some() {
            lost.push("the search was cancelled");
        }
        (!lost.is_empty()).then(|| format!("the log rotated: {}", lost.join(" and ")))
    }

    /// The first search of a needle: from the top line, which counts when it goes forward.
    pub(crate) fn start_search(&mut self, needle: &str, dir: Dir) -> SearchRequest {
        self.search.needle = Some(needle.to_owned());
        self.search.found = None;
        let from = self.top_line_pos();
        self.issue_search(dir, false, from, dir == Dir::Forward)
    }

    /// The next match after the last one, or the first search again. `None` without a
    /// needle.
    pub(crate) fn repeat_search(&mut self, dir: Dir) -> Option<SearchRequest> {
        self.search.needle.as_ref()?;
        if let Some(found) = self.search.found {
            return Some(self.issue_search(dir, false, found, false));
        }
        let from = self.top_line_pos();
        Some(self.issue_search(dir, false, from, dir == Dir::Forward))
    }

    fn issue_search(
        &mut self,
        dir: Dir,
        wrapped: bool,
        from: LogPos,
        inclusive: bool,
    ) -> SearchRequest {
        self.next_id += 1;
        self.search.pending = Some(Pending {
            id: self.next_id,
            dir,
            wrapped,
        });
        SearchRequest {
            id: self.next_id,
            instance: self.instance.clone(),
            needle: self.search.needle.clone().unwrap_or_default(),
            from,
            dir,
            inclusive,
        }
    }

    /// Takes the answer to the search that is pending. A search that found nothing goes on
    /// once from the other end of the log.
    pub(crate) fn apply_found(&mut self, result: SearchResult) -> FoundOutcome {
        let mut outcome = FoundOutcome::default();
        let Some(pending) = self.search.pending.take_if(|p| p.id == result.id) else {
            return outcome;
        };
        match result.found {
            Err(e) => outcome.status = Some(format!("search failed: {e}")),
            Ok(Some(pos)) => {
                self.search.found = Some(pos);
                self.follow = false;
                self.pending_rows = 0;
                self.top = Some(Top { pos, row: 0 });
                outcome.jumped = true;
                outcome.status = pending.wrapped.then(|| "search wrapped".to_owned());
            }
            Ok(None) if !pending.wrapped => {
                let (from, inclusive) = match pending.dir {
                    Dir::Forward => (LogPos(0), true),
                    Dir::Back => (self.log_end, false),
                };
                outcome.request = Some(self.issue_search(pending.dir, true, from, inclusive));
            }
            Ok(None) => {
                self.search.found = None;
                let needle = self.search.needle.as_deref().unwrap_or_default();
                outcome.status = Some(format!("not found: {needle}"));
            }
        }
        outcome
    }

    pub(crate) fn selecting(&self) -> bool {
        self.selection.is_some()
    }

    /// The first and the last selected line, in log order.
    pub(crate) fn selection(&self) -> Option<(LogPos, LogPos)> {
        let s = self.selection.as_ref()?;
        Some((s.anchor.min(s.cursor), s.anchor.max(s.cursor)))
    }

    pub(crate) fn end_selection(&mut self) {
        self.selection = None;
    }

    /// Starts a selection at the top visible line and stops follow, so that the lines stay.
    /// `false` when no line is loaded.
    pub(crate) fn begin_selection(&mut self) -> bool {
        if !self.top_loaded() {
            return false;
        }
        let (index, _) = self.top_cell(self.rows_high());
        let Some(line) = self.lines.get(index) else {
            return false;
        };
        let pos = line.line.pos;
        let text = BTreeMap::from([(pos, line.line.bytes.clone())]);
        self.set_follow(false);
        self.selection = Some(Selection {
            anchor: pos,
            cursor: pos,
            text,
        });
        true
    }

    /// Moves the cursor of the selection by one line, and scrolls to keep it in view. It
    /// answers with a status when the selection is at its limit.
    pub(crate) fn extend_selection(&mut self, down: bool) -> Option<String> {
        let cursor = self.selection.as_ref()?.cursor;
        let Ok(index) = self.lines.binary_search_by_key(&cursor, |l| l.line.pos) else {
            // The cursor is not loaded: show it first, and the next arrow moves it. Scrolls
            // that waited for an earlier jump are for that jump.
            self.follow = false;
            self.pending_rows = 0;
            self.top = Some(Top {
                pos: cursor,
                row: 0,
            });
            return None;
        };
        let sel = self.selection.as_mut()?;
        let next = if down {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        let line = self.lines.get(next)?;
        let pos = line.line.pos;
        let away = if down {
            sel.cursor >= sel.anchor
        } else {
            sel.cursor <= sel.anchor
        };
        if away {
            if sel.text.len() >= MAX_COPY {
                return Some(format!("the selection is limited to {MAX_COPY} lines"));
            }
            sel.text.insert(pos, line.line.bytes.clone());
        } else {
            sel.text.remove(&sel.cursor);
        }
        sel.cursor = pos;
        self.reveal(next);
        None
    }

    /// The plain text of the selected lines, one per line, and how many there are.
    pub(crate) fn copy_text(&self) -> Option<(String, usize)> {
        let s = self.selection.as_ref()?;
        let lines: Vec<String> = s.text.values().map(|b| plain(b)).collect();
        Some((lines.join("\n"), lines.len()))
    }

    fn rows_high(&self) -> usize {
        usize::from(self.height)
    }

    /// The position of the first visible line; the start of the log when nothing is loaded.
    fn top_line_pos(&self) -> LogPos {
        if let Some(top) = self.top.filter(|_| !self.follow) {
            return top.pos;
        }
        let (index, _) = self.top_cell(self.rows_high());
        self.lines.get(index).map_or(LogPos(0), |l| l.line.pos)
    }

    /// The line and the row of it that are at the top of the pane.
    fn top_cell(&self, height: usize) -> (usize, usize) {
        let Some(top) = self.top.filter(|_| !self.follow) else {
            return self.follow_top(height);
        };
        let Some(last) = self.lines.len().checked_sub(1) else {
            return (0, 0);
        };
        let index = self.lines.partition_point(|l| l.line.pos < top.pos);
        if index > last || self.lines[index].line.pos != top.pos {
            return (index.min(last), 0);
        }
        (index, top.row.min(self.lines[index].rows.saturating_sub(1)))
    }

    /// The top of a pane that shows the last `height` rows.
    fn follow_top(&self, height: usize) -> (usize, usize) {
        let mut rows = 0;
        for (index, l) in self.lines.iter().enumerate().rev() {
            rows += l.rows;
            if rows >= height {
                return (index, rows - height);
            }
        }
        (0, 0)
    }

    fn step_up(&self, (index, row): (usize, usize)) -> Option<(usize, usize)> {
        if row > 0 {
            return Some((index, row - 1));
        }
        let previous = self.lines.get(index.checked_sub(1)?)?;
        Some((index - 1, previous.rows.saturating_sub(1)))
    }

    fn step_down(&self, (index, row): (usize, usize)) -> Option<(usize, usize)> {
        if row + 1 < self.lines.get(index)?.rows {
            return Some((index, row + 1));
        }
        (index + 1 < self.lines.len()).then_some((index + 1, 0))
    }

    /// Scrolls until line `index` is inside the pane.
    fn reveal(&mut self, index: usize) {
        let (top, row) = self.top_cell(self.rows_high());
        if index < top {
            self.pending_rows = 0;
            self.top = self.lines.get(index).map(|l| Top {
                pos: l.line.pos,
                row: 0,
            });
            return;
        }
        let shown: usize = self.lines[top..=index].iter().map(|l| l.rows).sum();
        let over = (shown - row).saturating_sub(self.rows_high());
        if over > 0 {
            self.scroll(i64::try_from(over).unwrap_or(i64::MAX));
        }
    }
}

/// The rows of `pieces` cut at `width` columns. A cluster of characters that does not fit
/// goes to the next row whole, and one wider than the pane still gets a row. A line with no
/// text is one empty row. The clusters and their widths are the ones ratatui draws, so no
/// character is cut in two or lost at the edge.
pub(crate) fn wrap(pieces: &[Piece], width: u16) -> Vec<Vec<Piece>> {
    wrap_hanging(pieces, width, width)
}

/// [`wrap`] with `first` columns in the first row and `next` in the others.
pub(crate) fn wrap_hanging(pieces: &[Piece], first: u16, next: u16) -> Vec<Vec<Piece>> {
    let mut width = usize::from(first).max(1);
    let mut rows: Vec<Vec<Piece>> = vec![Vec::new()];
    let mut column = 0;
    for piece in pieces {
        for cluster in Span::raw(piece.text.as_str()).styled_graphemes(Style::default()) {
            let w = usize::from(cluster.symbol.cell_width());
            if w == 0 {
                continue;
            }
            if column > 0 && column + w > width {
                rows.push(Vec::new());
                column = 0;
                width = usize::from(next).max(1);
            }
            if let Some(row) = rows.last_mut() {
                push_str(row, cluster.symbol, piece.style);
            }
            column += w;
        }
    }
    rows
}

/// The number of rows that [`wrap`] gives.
pub(crate) fn wrap_rows(pieces: &[Piece], width: u16) -> usize {
    wrap(pieces, width).len()
}

fn push_str(row: &mut Vec<Piece>, text: &str, style: Style) {
    match row.last_mut() {
        Some(last) if last.style == style => last.text.push_str(text),
        _ => row.push(Piece {
            text: text.to_owned(),
            style,
        }),
    }
}

#[cfg(test)]
mod tests;
