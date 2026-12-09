//! `events`: what happened to the instances the caller holds.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::ports::store::StoreError;
use crate::usecases::TAG;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use timeshare_domain::event::{Event, EventKind};
use timeshare_domain::ids::{InstanceId, ProjectId, VariantName};
use timeshare_domain::instance::{Instance, ReadinessOutcome, StopReason};
use timeshare_domain::session::SessionKey;
use timeshare_domain::time::Timestamp;

/// How many events `events` returns without `unseen`.
const RECENT: usize = 50;
/// The most events one `unseen` call returns; the rest come on the next call.
const UNSEEN_BATCH: usize = 200;
/// The most event lines `events_context` shows.
const CONTEXT_LINES: usize = 20;

/// Events on the instances the caller holds, from other sessions and from supervisors.
///
/// Without `unseen`: the last 50, and no cursor moves. With `unseen`: up to 200 events
/// after each claim's cursor, and the cursors advance to the last event returned, under
/// the lock of each project. A run that finds nothing takes no lock and writes nothing,
/// because the hook calls this after every tool call.
pub fn events(deps: &Deps, hint: &CallerHint, unseen: bool) -> Result<Vec<Event>, AppError> {
    let caller = deps.sessions.resolve(hint)?;
    let key = caller.key();
    let held: Vec<Instance> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| i.held_by(&key))
        .collect();
    if held.is_empty() {
        return Ok(Vec::new());
    }
    if unseen {
        return unseen_events(deps, &key, &held);
    }
    let ids: BTreeSet<&InstanceId> = held.iter().map(|i| &i.id).collect();
    scan(deps, 0, Keep::Last(RECENT), &|e| {
        ids.contains(&e.instance) && !is_own(e, &key)
    })
}

/// Which matching events `scan` keeps.
#[derive(Clone, Copy)]
enum Keep {
    First(usize),
    Last(usize),
}

/// The events after `after` that pass `pred`, bounded by `keep`. The whole matching list
/// is never built in memory.
fn scan(
    deps: &Deps,
    after: u64,
    keep: Keep,
    pred: &dyn Fn(&Event) -> bool,
) -> Result<Vec<Event>, AppError> {
    let mut kept = VecDeque::new();
    deps.events.visit_after(after, &mut |e| {
        if !pred(e) {
            return;
        }
        match keep {
            Keep::First(n) if kept.len() >= n => {}
            Keep::Last(n) if kept.len() >= n => {
                kept.pop_front();
                kept.push_back(e.clone());
            }
            Keep::First(_) | Keep::Last(_) => kept.push_back(e.clone()),
        }
    })?;
    Ok(kept.into())
}

fn is_own(e: &Event, key: &SessionKey) -> bool {
    e.actor.as_ref().is_some_and(|(actor, _)| actor == key)
}

fn cursor_of(inst: &Instance, key: &SessionKey) -> u64 {
    inst.holders
        .iter()
        .filter(|c| c.session == *key)
        .map(|c| c.event_cursor)
        .max()
        .unwrap_or(0)
}

fn cursors_of(instances: &[Instance], key: &SessionKey) -> BTreeMap<InstanceId, u64> {
    instances
        .iter()
        .map(|i| (i.id.clone(), cursor_of(i, key)))
        .collect()
}

/// Whether `e` is on one of the instances in `cursors` and after that instance's cursor.
fn is_unseen(e: &Event, cursors: &BTreeMap<InstanceId, u64>) -> bool {
    cursors.get(&e.instance).is_some_and(|c| e.seq > *c)
}

fn unseen_events(deps: &Deps, key: &SessionKey, held: &[Instance]) -> Result<Vec<Event>, AppError> {
    // Nothing is newer than the oldest cursor: nothing to read, no lock.
    let oldest = held.iter().map(|i| cursor_of(i, key)).min().unwrap_or(0);
    if deps.events.last_seq()? <= oldest {
        return Ok(Vec::new());
    }
    let projects: BTreeSet<&ProjectId> = held.iter().map(|i| &i.key.project).collect();
    let mut out = Vec::new();
    for project in projects {
        let in_project: Vec<Instance> = held
            .iter()
            .filter(|i| i.key.project == *project)
            .cloned()
            .collect();
        // Events of other instances do not move cursors: look first, without the lock.
        let cursors = cursors_of(&in_project, key);
        let oldest = cursors.values().copied().min().unwrap_or(0);
        if scan(deps, oldest, Keep::First(1), &|e| is_unseen(e, &cursors))?.is_empty() {
            continue;
        }
        out.extend(read_project(deps, key, project)?);
    }
    out.sort_by_key(|e| e.seq);
    Ok(out)
}

/// Reads the unseen events of the caller's instances in `project` and moves their
/// cursors, under the project lock.
fn read_project(
    deps: &Deps,
    key: &SessionKey,
    project: &ProjectId,
) -> Result<Vec<Event>, AppError> {
    let _lock = deps.lock.project(project)?;
    let mut mine: Vec<Instance> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| i.key.project == *project && i.held_by(key))
        .collect();
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    let cursors = cursors_of(&mine, key);
    let oldest = cursors.values().copied().min().unwrap_or(0);
    let read = scan(deps, oldest, Keep::First(UNSEEN_BATCH), &|e| {
        is_unseen(e, &cursors)
    })?;
    let Some(last) = read.last().map(|e| e.seq) else {
        return Ok(Vec::new());
    };
    for inst in &mut mine {
        let mut changed = false;
        for claim in inst.holders.iter_mut().filter(|c| c.session == *key) {
            if claim.event_cursor < last {
                claim.event_cursor = last;
                changed = true;
            }
        }
        if !changed {
            continue;
        }
        // The record of an older timeshare takes no write: its cursor stays where it was.
        match deps.store.put_instance(inst) {
            Err(StoreError::Schema { found, ours }) if found < ours => {}
            written => written?,
        }
    }
    Ok(read.into_iter().filter(|e| !is_own(e, key)).collect())
}

/// [`events_context`] with the URL and the variant of each instance in the store. An unreadable
/// store gives the text without them.
pub fn events_text(deps: &Deps, evs: &[Event]) -> Option<String> {
    let instances = deps.store.instances().unwrap_or_default();
    let urls = instances
        .iter()
        .map(|i| (i.id.clone(), i.url.clone()))
        .collect();
    let variants = instances
        .into_iter()
        .filter_map(|i| Some((i.id, i.key.variant?)))
        .collect();
    events_context(evs, &urls, &variants)
}

/// The hook text for `evs`: one line per event, `None` when there are none. When there
/// are more than 20, it shows the 20 most recent after a line that counts the earlier
/// ones. `urls` gives the URL and `variants` the variant of each instance that is known.
pub fn events_context(
    evs: &[Event],
    urls: &BTreeMap<InstanceId, String>,
    variants: &BTreeMap<InstanceId, VariantName>,
) -> Option<String> {
    if evs.is_empty() {
        return None;
    }
    let skipped = evs.len().saturating_sub(CONTEXT_LINES);
    let mut lines = Vec::new();
    if skipped > 0 {
        lines.push(format!("{TAG} … {skipped} earlier (timeshare events)"));
    }
    lines.extend(
        evs[skipped..]
            .iter()
            .map(|e| event_line(e, urls.get(&e.instance), variants.get(&e.instance))),
    );
    Some(lines.join("\n"))
}

fn event_line(e: &Event, url: Option<&String>, variant: Option<&VariantName>) -> String {
    let svc = &e.service.0;
    let who = e.actor.as_ref().map_or("a session", |(_, label)| label);
    let head = match url {
        Some(url) => format!("{TAG} {svc} ({url})"),
        None => format!("{TAG} {svc}"),
    };
    let text = match &e.kind {
        EventKind::Crashed { code } => {
            let exit = code.map_or(String::new(), |c| format!(" (exit {c})"));
            return match variant {
                Some(v) => format!(
                    "{TAG} {svc} (variant {0}) crashed{exit}. Log tail: timeshare logs {svc} --variant {0} -n 50",
                    v.0
                ),
                None => format!("{TAG} {svc} crashed{exit}. Log tail: timeshare logs {svc} -n 50"),
            };
        }
        EventKind::Started => "started.".to_owned(),
        EventKind::Ready { outcome } => match outcome {
            ReadinessOutcome::Answered => "ready (answered).".to_owned(),
            ReadinessOutcome::Listening => "listening but not answering.".to_owned(),
            ReadinessOutcome::TimedOut => "did not become ready (timed out).".to_owned(),
            ReadinessOutcome::Exited { .. } => "exited before it was ready.".to_owned(),
        },
        EventKind::Restarted { note } => {
            let by = match (&e.actor, note) {
                (Some((_, label)), Some(note)) => format!(" by {label} (\"{note}\")"),
                (Some((_, label)), None) => format!(" by {label}"),
                (None, _) => String::new(),
            };
            format!("restarted{by}. Wait for \"ready\" before treating failed requests as bugs.")
        }
        EventKind::Stopped { reason } => format!("stopped ({}).", reason_text(*reason)),
        EventKind::CapabilityGranted { cap } => format!("capability {} granted.", cap.0),
        EventKind::CapabilityTaken { cap, to } => {
            format!("capability {} taken by {}.", cap.0, to.0)
        }
        EventKind::CapabilitySlotFreed { cap } => format!("capability {} slot freed.", cap.0),
        EventKind::HolderJoined => format!("{who} joined."),
        EventKind::HolderLeft => format!("{who} left."),
        EventKind::NoteChanged { note: Some(note) } => format!("{who} note: \"{note}\"."),
        EventKind::NoteChanged { note: None } => format!("{who} cleared their note."),
        EventKind::Lingering { until } => {
            format!("no holders; lingering until {}.", clock_text(*until))
        }
    };
    format!("{head}: {text}")
}

/// The words for why an instance stopped.
pub fn reason_text(reason: StopReason) -> &'static str {
    match reason {
        StopReason::LingerEnded => "linger ended",
        StopReason::Requested => "requested",
        StopReason::Evicted => "evicted",
        StopReason::CapabilityEvicted => "capability evicted",
        StopReason::Forced => "forced",
        StopReason::Swept => "swept",
    }
}

/// The time of day in UTC, as `HH:MM UTC`.
pub(crate) fn clock_text(at: Timestamp) -> String {
    let minutes = at.0 / 60_000 % (24 * 60);
    format!("{:02}:{:02} UTC", minutes / 60, minutes % 60)
}
