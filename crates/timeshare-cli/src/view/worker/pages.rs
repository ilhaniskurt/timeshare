//! The reads of the log pane: one [`LogHistory`] per open instance, the pages the model asks
//! for and the searches. The pages run on the worker's page thread and the searches on the
//! search thread, so a long read holds up neither the state nor the other.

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
        self.prune_at(Instant::now());
    }

    fn prune_at(&mut self, now: Instant) {
        self.open
            .retain(|_, o| now.saturating_duration_since(o.used) < UNUSED_FOR);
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

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::{TestResult, World};

    fn instance(n: usize) -> InstanceId {
        InstanceId(format!("demo.web.{n}.0"))
    }

    fn pages_with(world: &World, count: usize) -> TestResult<Pages> {
        let mut pages = Pages::new(world.deps());
        for n in 0..count {
            pages.history(&instance(n))?;
        }
        Ok(pages)
    }

    #[test]
    fn a_history_that_nobody_asked_for_in_ten_minutes_is_closed() -> TestResult {
        let world = World::new();
        let mut pages = pages_with(&world, 3)?;

        pages.prune_at(Instant::now() + UNUSED_FOR.saturating_sub(Duration::from_secs(5)));
        assert_eq!(pages.open.len(), 3, "not yet");

        pages.prune_at(Instant::now() + UNUSED_FOR + Duration::from_secs(5));
        assert_eq!(pages.open.len(), 0);
        Ok(())
    }

    #[test]
    fn at_most_the_limit_of_histories_stay_open_and_the_newest_stay() -> TestResult {
        let world = World::new();
        let mut pages = pages_with(&world, MAX_OPEN + 8)?;

        pages.prune();

        assert_eq!(pages.open.len(), MAX_OPEN);
        let newest = instance(MAX_OPEN + 7);
        assert!(pages.open.contains_key(&newest), "the newest one stays");
        assert!(
            !pages.open.contains_key(&instance(0)),
            "the oldest one goes"
        );
        Ok(())
    }

    #[test]
    fn a_history_that_is_used_again_is_not_the_oldest() -> TestResult {
        let world = World::new();
        let mut pages = pages_with(&world, MAX_OPEN + 1)?;
        pages.history(&instance(0))?;

        pages.prune();

        assert!(pages.open.contains_key(&instance(0)));
        assert!(!pages.open.contains_key(&instance(1)));
        Ok(())
    }
}
