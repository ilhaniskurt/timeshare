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

/// How long the answer "no config of this project here" stays valid. It is the answer for
/// every session in another repo, and a session rarely moves into this project.
const NOT_HERE_TTL: Duration = Duration::from_secs(60);

/// How many events the view shows.
pub(super) const RECENT_EVENTS: usize = 10;

/// An answer, when it was found and how long it is good.
struct Cached<T> {
    at: Timestamp,
    ttl: Duration,
    value: T,
}

impl<T> Cached<T> {
    fn fresh_at(&self, now: Timestamp) -> bool {
        fresh(self.at, self.ttl, now)
    }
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
    /// The config of the cwd of the viewer.
    configs: BTreeMap<PathBuf, Cached<ConfigAnswer>>,
    /// Per directory: the project of its config and the root of its checkout.
    places: BTreeMap<PathBuf, Cached<Option<Place>>>,
    checkouts: BTreeMap<PathBuf, Cached<Option<CheckoutInfo>>>,
    probed: Option<Cached<(ProbeKey, Vec<String>)>>,
    events: Option<EventTail>,
}

/// The project a directory belongs to and the root of its checkout.
type Place = (ProjectId, PathBuf);

/// What the probing warnings depend on: the project and the config of the cwd.
type ProbeKey = (ProjectId, PathBuf);

/// Whether an answer found at `at` is still good at `now`. A clock that stepped back
/// makes every answer stale.
fn fresh(at: Timestamp, ttl: Duration, now: Timestamp) -> bool {
    at <= now && now.since(at) < ttl
}

fn kept<'a, V>(map: &'a BTreeMap<PathBuf, Cached<V>>, key: &Path, now: Timestamp) -> Option<&'a V> {
    map.get(key).filter(|c| c.fresh_at(now)).map(|c| &c.value)
}

fn put<V>(map: &mut BTreeMap<PathBuf, Cached<V>>, key: PathBuf, now: Timestamp, value: V) {
    put_for(map, key, now, TTL, value);
}

fn put_for<V>(
    map: &mut BTreeMap<PathBuf, Cached<V>>,
    key: PathBuf,
    now: Timestamp,
    ttl: Duration,
    value: V,
) {
    map.insert(
        key,
        Cached {
            at: now,
            ttl,
            value,
        },
    );
}

impl WorktreeCache {
    /// Forgets what is five seconds old. The next ask for it goes to git or config.
    pub(super) fn expire(&mut self, now: Timestamp) {
        self.configs.retain(|_, c| c.fresh_at(now));
        self.places.retain(|_, c| c.fresh_at(now));
        self.checkouts.retain(|_, c| c.fresh_at(now));
        if self.probed.as_ref().is_some_and(|p| !p.fresh_at(now)) {
            self.probed = None;
        }
    }

    /// The config of `cwd`. Loading it asks git for the checkout, which is slow.
    pub(super) fn config_of(&mut self, deps: &Deps, cwd: &Path, now: Timestamp) -> ConfigAnswer {
        if let Some(answer) = kept(&self.configs, cwd, now) {
            return answer.clone();
        }
        let answer = deps.config.load(cwd, &deps.runtimes);
        self.remember(cwd, answer.as_ref().ok().and_then(Option::as_ref), now);
        put(&mut self.configs, cwd.to_path_buf(), now, answer.clone());
        answer
    }

    /// The project and the checkout root of the config that covers `dir`; `None` when none
    /// loads. The config can sit anywhere in the checkout, so each directory is asked.
    ///
    /// A config that is not named `project_name` is not this project's, whatever repo it is
    /// in: the cheap load (no git) tells, and only a config of that name gets the full load
    /// that decides by repo. The answer "not this project" is kept longer than the others.
    pub(super) fn place_of(
        &mut self,
        deps: &Deps,
        dir: &Path,
        project_name: &str,
        now: Timestamp,
    ) -> Option<Place> {
        if let Some(place) = kept(&self.places, dir, now) {
            return place.clone();
        }
        let named_so = deps
            .config
            .load_for_guard(dir, &deps.runtimes)
            .ok()
            .flatten()
            .is_some_and(|loaded| loaded.config.name == project_name);
        if !named_so {
            put_for(&mut self.places, dir.to_path_buf(), now, NOT_HERE_TTL, None);
            return None;
        }
        let loaded = deps.config.load(dir, &deps.runtimes).ok().flatten();
        self.remember(dir, loaded.as_ref(), now)
    }

    /// Keeps what a config load of `dir` told. The checkout it found is git's answer for
    /// that root, so the root costs no second call.
    fn remember(
        &mut self,
        dir: &Path,
        loaded: Option<&LoadedConfig>,
        now: Timestamp,
    ) -> Option<Place> {
        let place = loaded.map(|l| (project_of(l), l.checkout.root.clone()));
        put(&mut self.places, dir.to_path_buf(), now, place.clone());
        if let Some(l) = loaded
            && kept(&self.checkouts, &l.checkout.root, now).is_none()
        {
            let found = Some(l.checkout.clone());
            put(&mut self.checkouts, l.checkout.root.clone(), now, found);
        }
        place
    }

    /// What git says about the checkout at `root`; `None` when it fails or names another
    /// root.
    pub(super) fn checkout_of(
        &mut self,
        deps: &Deps,
        root: &Path,
        now: Timestamp,
    ) -> Option<CheckoutInfo> {
        if let Some(found) = kept(&self.checkouts, root, now) {
            return found.clone();
        }
        let found = deps.git.checkout(root).ok().filter(|c| c.root == root);
        put(&mut self.checkouts, root.to_path_buf(), now, found.clone());
        found
    }

    /// The warnings that probe ports and other projects, for `project` as the config of
    /// `cwd` sees it.
    pub(super) fn probed_warnings(
        &mut self,
        key: (&ProjectId, &Path),
        now: Timestamp,
        find: impl FnOnce() -> Vec<String>,
    ) -> Vec<String> {
        let key: ProbeKey = (key.0.clone(), key.1.to_path_buf());
        if let Some(kept) = &self.probed
            && kept.fresh_at(now)
            && kept.value.0 == key
        {
            return kept.value.1.clone();
        }
        let warnings = find();
        self.probed = Some(Cached {
            at: now,
            ttl: TTL,
            value: (key, warnings.clone()),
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
            tail.read_new(deps, project, last_seq)?;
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
    /// Adds the events of `project` after `self.seq`; on an error `self` is as it was. The
    /// log has then been read up to `last_seq`, which the seqs of the events need not reach.
    fn read_new(
        &mut self,
        deps: &Deps,
        project: &ProjectId,
        last_seq: u64,
    ) -> Result<(), StoreError> {
        let mut seq = self.seq;
        let mut last = self.last.clone();
        deps.events.visit_after(seq, &mut |e| {
            seq = seq.max(e.seq);
            if e.project == *project {
                push_bounded(&mut last, e);
            }
        })?;
        self.seq = seq.max(last_seq);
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
