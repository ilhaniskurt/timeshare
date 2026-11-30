//! The reads of the log pane: one [`LogHistory`] per open instance, the pages the model asks
//! for and the searches. This runs on the worker's view thread, and the search on its own
//! thread, so a long read never holds up the state.

use crate::view::ansi::plain;
use crate::view::history::{Change, LogHistory, LogPos};
use crate::view::log_pane::{
    Anchor, Held, Page, PageRequest, PageResult, SearchRequest, SearchResult,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_domain::ids::InstanceId;

/// A history that nobody asked for this long is closed. It costs a few counters, and a
/// reopened one cannot move the positions of a rotation that it did not see.
const UNUSED_FOR: Duration = Duration::from_mins(10);
/// The most histories that stay open.
const MAX_OPEN: usize = 32;

struct Open {
    history: LogHistory,
    used: Instant,
}

/// The open histories of the viewer.
pub(super) struct Pages {
    deps: Deps,
    open: BTreeMap<InstanceId, Open>,
}

impl Pages {
    pub(super) fn new(deps: Deps) -> Self {
        Self {
            deps,
            open: BTreeMap::new(),
        }
    }

    /// Closes the histories that are unused for [`UNUSED_FOR`], then the oldest ones beyond
    /// [`MAX_OPEN`].
    pub(super) fn prune(&mut self) {
        self.open.retain(|_, o| o.used.elapsed() < UNUSED_FOR);
        while self.open.len() > MAX_OPEN {
            let oldest = self
                .open
                .iter()
                .min_by_key(|(_, o)| o.used)
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => self.open.remove(&id),
                None => break,
            };
        }
    }

    fn history(&mut self, id: &InstanceId) -> Result<&mut LogHistory, AppError> {
        if !self.open.contains_key(id) {
            let history = LogHistory::open(&self.deps, id)?;
            self.open.insert(
                id.clone(),
                Open {
                    history,
                    used: Instant::now(),
                },
            );
        }
        let open = self
            .open
            .get_mut(id)
            .ok_or_else(|| AppError::Internal("the history was not kept".into()))?;
        open.used = Instant::now();
        Ok(&mut open.history)
    }

    /// The answer to one page request. A refresh happens only when the request asks for it.
    pub(super) fn serve(&mut self, request: &PageRequest) -> PageResult {
        PageResult {
            id: request.id,
            page: self.read_page(request),
        }
    }

    fn read_page(&mut self, request: &PageRequest) -> Result<Page, AppError> {
        let history = self.history(&request.instance)?;
        let mut held = request.held.clone();
        let mut rotated = false;
        if request.refresh && history.refresh()? == Change::Rotated {
            rotated = true;
            held = rebased(history, &held);
        }
        let end = history.end();
        let (lines, more_after) = match (request.from, held.top) {
            (Anchor::Top, Some(top)) => {
                let before = history.lines_before(top, request.before)?;
                let mut after = history.lines_from(top, request.after.saturating_add(1))?;
                let more = after.len() > request.after;
                after.truncate(request.after);
                ([before, after].concat(), more)
            }
            (Anchor::End | Anchor::Top, _) => (history.lines_before(end, request.before)?, false),
        };
        // A window that has nothing, in a log that has lines, is the end of the log.
        let (lines, more_after) = if lines.is_empty() && end > history.start() {
            let n = request.before.saturating_add(request.after).max(1);
            (history.lines_before(end, n)?, false)
        } else {
            (lines, more_after)
        };
        let start = history.start();
        Ok(Page {
            more_before: lines.first().is_some_and(|line| line.pos > start),
            lines,
            log_end: end,
            more_after,
            rotated,
            held,
        })
    }
}

fn rebased(history: &LogHistory, held: &Held) -> Held {
    let moved = |pos: Option<LogPos>| pos.map(|p| history.rebase(p));
    Held {
        top: moved(held.top),
        anchor: moved(held.anchor),
        cursor: moved(held.cursor),
        found: moved(held.found),
    }
}

/// The answer to one search. It reads its own history, so it never waits for the pages.
pub(super) fn search(deps: &Deps, request: &SearchRequest) -> SearchResult {
    SearchResult {
        id: request.id,
        instance: request.instance.clone(),
        found: find(deps, request),
    }
}

fn find(deps: &Deps, request: &SearchRequest) -> Result<Option<LogPos>, AppError> {
    let history = LogHistory::open(deps, &request.instance)?;
    if request.inclusive {
        let needle = request.needle.to_lowercase();
        let first = history.lines_from(request.from, 1)?;
        let hit = first.first().is_some_and(|line| {
            line.pos == request.from && plain(&line.bytes).to_lowercase().contains(&needle)
        });
        if hit && !needle.is_empty() {
            return Ok(Some(request.from));
        }
    }
    history.search(&request.needle, request.from, request.dir)
}
