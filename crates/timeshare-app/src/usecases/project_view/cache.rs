//! What the viewer remembers between two reads, so that the 500 ms poll stays cheap.

use crate::deps::Deps;
use crate::ports::config::{ConfigError, LoadedConfig};
use crate::ports::git::CheckoutInfo;
use crate::ports::store::StoreError;
use crate::usecases::up_plan::project_of;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_domain::event::Event;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::time::Timestamp;

/// How long git, config and probe answers stay valid.
const TTL: Duration = Duration::from_secs(5);

/// How many events the view shows.
pub(super) const RECENT_EVENTS: usize = 10;

/// An answer and when it was found.
struct Cached<T> {
    at: Timestamp,
    value: T,
}

type ConfigAnswer = Result<Option<LoadedConfig>, ConfigError>;

/// The last events of one project, and the highest seq the log had when they were read.
#[derive(Clone)]
struct EventTail {
    project: ProjectId,
    seq: u64,
    /// Oldest first.
    last: VecDeque<Event>,
}

/// The answers of git and config, kept for five seconds, and the tail of the event log.
/// A failed answer is kept too, so that a deleted checkout costs one call and not one for
/// every poll.
#[derive(Default)]
pub struct WorktreeCache {
    configs: BTreeMap<PathBuf, Cached<ConfigAnswer>>,
    projects: BTreeMap<PathBuf, Cached<Option<ProjectId>>>,
    roots: BTreeMap<PathBuf, Cached<Option<PathBuf>>>,
    checkouts: BTreeMap<PathBuf, Cached<Option<CheckoutInfo>>>,
    probed: Option<Cached<(ProjectId, Vec<String>)>>,
    events: Option<EventTail>,
}

/// The answer kept in `map` for `key`, or the one `find` gives, which is then kept.
fn keep<K: Ord + Clone, V: Clone>(
    map: &mut BTreeMap<K, Cached<V>>,
    key: &K,
    now: Timestamp,
    find: impl FnOnce() -> V,
) -> V {
    if let Some(kept) = map.get(key) {
        return kept.value.clone();
    }
    let value = find();
    map.insert(
        key.clone(),
        Cached {
            at: now,
            value: value.clone(),
        },
    );
    value
}

fn drop_old<K: Ord, V>(map: &mut BTreeMap<K, Cached<V>>, now: Timestamp) {
    map.retain(|_, kept| now.since(kept.at) < TTL);
}

impl WorktreeCache {
    /// Forgets what is five seconds old. The next ask for it goes to git or config.
    pub(super) fn expire(&mut self, now: Timestamp) {
        drop_old(&mut self.configs, now);
        drop_old(&mut self.projects, now);
        drop_old(&mut self.roots, now);
        drop_old(&mut self.checkouts, now);
        if self.probed.as_ref().is_some_and(|p| now.since(p.at) >= TTL) {
            self.probed = None;
        }
    }

    /// The config of `cwd`. Loading it asks git for the checkout, which is slow.
    pub(super) fn config_of(&mut self, deps: &Deps, cwd: &Path, now: Timestamp) -> ConfigAnswer {
        let answer = keep(&mut self.configs, &cwd.to_path_buf(), now, || {
            deps.config.load(cwd, &deps.runtimes)
        });
        if let Ok(Some(loaded)) = &answer {
            // The root of this checkout needs no second load.
            self.projects
                .entry(loaded.checkout.root.clone())
                .or_insert_with(|| Cached {
                    at: now,
                    value: Some(project_of(loaded)),
                });
        }
        answer
    }

    /// The root of the checkout `dir` is in; `None` when git cannot tell.
    pub(super) fn root_of(&mut self, deps: &Deps, dir: &Path, now: Timestamp) -> Option<PathBuf> {
        keep(&mut self.roots, &dir.to_path_buf(), now, || {
            deps.git.root(dir).ok().flatten()
        })
    }

    /// The project of the checkout at `root`; `None` when its config does not load.
    pub(super) fn project_of_root(
        &mut self,
        deps: &Deps,
        root: &Path,
        now: Timestamp,
    ) -> Option<ProjectId> {
        keep(&mut self.projects, &root.to_path_buf(), now, || {
            let loaded = deps.config.load(root, &deps.runtimes).ok().flatten();
            loaded.as_ref().map(project_of)
        })
    }

    /// What git says about the checkout at `root`; `None` when it fails.
    pub(super) fn checkout_of(
        &mut self,
        deps: &Deps,
        root: &Path,
        now: Timestamp,
    ) -> Option<CheckoutInfo> {
        keep(&mut self.checkouts, &root.to_path_buf(), now, || {
            deps.git.checkout(root).ok()
        })
    }

    /// The warnings that probe ports and other projects, for `project`.
    pub(super) fn probed_warnings(
        &mut self,
        project: &ProjectId,
        now: Timestamp,
        find: impl FnOnce() -> Vec<String>,
    ) -> Vec<String> {
        if let Some(kept) = &self.probed
            && kept.value.0 == *project
        {
            return kept.value.1.clone();
        }
        let warnings = find();
        self.probed = Some(Cached {
            at: now,
            value: (project.clone(), warnings.clone()),
        });
        warnings
    }

    /// The last ten events of `project`, newest first. The log is read only when it grew,
    /// and then only from the seq that the last read ended at.
    pub(super) fn recent_events(
        &mut self,
        deps: &Deps,
        project: &ProjectId,
    ) -> Result<Vec<Event>, StoreError> {
        let last_seq = deps.events.last_seq()?;
        let kept = self
            .events
            .as_ref()
            .filter(|t| t.project == *project && t.seq <= last_seq);
        let grew = kept.is_none_or(|t| last_seq > t.seq);
        let mut tail = kept.map_or_else(
            || EventTail {
                project: project.clone(),
                seq: 0,
                last: VecDeque::new(),
            },
            Clone::clone,
        );
        if grew {
            tail.read_new(deps, project)?;
        }
        let newest_first = tail.last.iter().rev().cloned().collect();
        self.events = Some(tail);
        Ok(newest_first)
    }

    /// The events of the last good read of `project`, newest first.
    pub(super) fn kept_events(&self, project: &ProjectId) -> Vec<Event> {
        self.events
            .iter()
            .filter(|t| t.project == *project)
            .flat_map(|t| t.last.iter().rev().cloned())
            .collect()
    }
}

impl EventTail {
    /// Adds the events of `project` after `self.seq`; on an error `self` is as it was.
    fn read_new(&mut self, deps: &Deps, project: &ProjectId) -> Result<(), StoreError> {
        let mut seq = self.seq;
        let mut last = self.last.clone();
        deps.events.visit_after(seq, &mut |e| {
            seq = seq.max(e.seq);
            if e.project == *project {
                push_bounded(&mut last, e);
            }
        })?;
        self.seq = seq;
        self.last = last;
        Ok(())
    }
}

/// Appends `e` and keeps the newest [`RECENT_EVENTS`], so a long log is never held.
fn push_bounded(last: &mut VecDeque<Event>, e: &Event) {
    if last.len() == RECENT_EVENTS {
        last.pop_front();
    }
    last.push_back(e.clone());
}
