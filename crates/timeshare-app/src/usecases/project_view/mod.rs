//! The read model of the fullscreen viewer: one project, grouped by checkout.
//!
//! The viewer reads it every 500 ms, so it is read-only, takes no lock, reaps nothing,
//! computes no fingerprint, and keeps its git and config answers in a [`WorktreeCache`].
//! One bad session, checkout or dev run never fails the whole view.

mod cache;
mod sessions;

pub use crate::usecases::claims_view::TimeLeft;
pub use cache::WorktreeCache;

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::git::CheckoutInfo;
use crate::ports::session::CallerHint;
use crate::usecases::activity::renew_live_session;
use crate::usecases::claims_view::{Holder, HolderLine, holders, orphan_warning};
use crate::usecases::config_error;
use crate::usecases::dev_run::{ProfileView, profiles};
use crate::usecases::list::{foreign_listener_text, probed_warnings};
use crate::usecases::up_plan::project_of;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_domain::dev_run::DevRunRecord;
use timeshare_domain::event::Event;
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::instance::Instance;
use timeshare_domain::session::{Activity, HolderKind, Liveness, SessionKey};
use timeshare_domain::time::Timestamp;

/// How the caller stands to an instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// The caller started it and still holds it.
    Started,
    /// The caller holds it, and did not start it or the starter is unknown.
    Joined,
    /// The caller has no claim, also when it started the instance and left.
    ViewOnly,
}

/// One holder of an instance and the time it has left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HolderRow {
    pub line: HolderLine,
    pub time_left: Option<TimeLeft>,
}

/// One instance, ready to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceRow {
    pub instance: Instance,
    pub relation: Relation,
    /// The label of the starter: the one stored at the start, else the one of the starter's
    /// session while it exists. The view does not know which one is "you".
    pub started_by: Option<String>,
    /// The caller's own claim first, then the others in stored order.
    pub holders: Vec<HolderRow>,
    pub uptime: Duration,
    /// For an instance with no live holder: the time before it stops.
    pub linger_left: Option<Duration>,
}

/// One session that is live or parked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub key: SessionKey,
    pub label: String,
    pub kind: HolderKind,
    pub liveness: Liveness,
    pub activity: Activity,
    pub time_left: Option<TimeLeft>,
    /// The services of this project the session holds, by name.
    pub holds: Vec<ServiceName>,
    pub is_caller: bool,
}

/// One checkout with what runs and works in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeRow {
    pub root: PathBuf,
    pub branch: Option<String>,
    pub is_primary: bool,
    pub is_here: bool,
    pub instances: Vec<InstanceRow>,
    /// Humans first, then agents by label.
    pub sessions: Vec<SessionRow>,
}

/// Where a dev run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    /// Unfinished, and its starter is gone.
    Dead,
    Ended,
}

/// One dev run of the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRow {
    pub record: DevRunRecord,
    pub state: RunState,
}

/// Everything the viewer shows of one project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectView {
    pub project: ProjectId,
    pub name: String,
    pub here: PathBuf,
    /// The enabled services of the config of the cwd, in name order (the order of the
    /// config's map).
    pub services: Vec<ServiceName>,
    pub profiles: Vec<ProfileView>,
    /// This checkout first, then the others by branch.
    pub worktrees: Vec<WorktreeRow>,
    /// Every dev run of the project, oldest first.
    pub runs: Vec<RunRow>,
    /// The last ten events of the project, newest first.
    pub events: Vec<Event>,
    pub warnings: Vec<String>,
}

/// What the rows of one view share.
struct Ctx<'a> {
    deps: &'a Deps,
    now: Timestamp,
    project: &'a ProjectId,
    /// The name of the project in its config.
    name: &'a str,
    here: &'a Path,
    /// The caller's session key; `None` when the caller cannot be resolved.
    caller: Option<&'a SessionKey>,
}

/// Reads the project of `cwd`. It writes nothing, takes no lock and reaps nothing, and it
/// fails only when the config of `cwd` or the instances or sessions cannot be read.
pub fn project_view(
    deps: &Deps,
    cwd: &Path,
    cache: &mut WorktreeCache,
) -> Result<ProjectView, AppError> {
    let now = deps.clock.now();
    cache.expire(now);
    let loaded = cache
        .config_of(deps, cwd, now)?
        .ok_or_else(|| config_error("no timeshare.toml".into()))?;
    let project = project_of(&loaded);
    let here = loaded.checkout.root.clone();
    let key = deps
        .sessions
        .resolve(&CallerHint::default())
        .ok()
        .map(|c| c.key());
    let cx = Ctx {
        deps,
        now,
        project: &project,
        name: &loaded.config.name,
        here: &here,
        caller: key.as_ref(),
    };

    let live: Vec<Instance> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| !i.state.is_stopped())
        .collect();
    let mut own: Vec<Instance> = live
        .iter()
        .filter(|i| i.key.project == project)
        .cloned()
        .collect();
    own.sort_by(|a, b| {
        (
            &a.key.checkout,
            &a.key.service,
            a.key.ordinal,
            &a.key.variant,
        )
            .cmp(&(
                &b.key.checkout,
                &b.key.service,
                b.key.ordinal,
                &b.key.variant,
            ))
    });
    let mut warnings: Vec<String> = own.iter().filter_map(orphan_warning).collect();
    let rows = own.iter().map(|i| instance_row(&cx, i)).collect();
    let sessions = sessions::session_rows(&cx, cache, &own)?;
    let worktrees = worktree_rows(&cx, cache, rows, sessions);
    warnings.extend(cache.probed_warnings((&project, cwd), now, || {
        probe_texts(deps, &loaded, &project, &live)
    }));
    let runs = runs_of(&cx).unwrap_or_else(|e| {
        warnings.push(format!("could not read the dev runs: {e}"));
        Vec::new()
    });
    let events = cache.recent_events(deps, &project).unwrap_or_else(|e| {
        warnings.push(format!("could not read the events: {e}"));
        cache.kept_events(&project)
    });
    Ok(ProjectView {
        name: loaded.config.name.clone(),
        services: loaded
            .config
            .services
            .values()
            .filter(|s| s.enabled)
            .map(|s| s.name.clone())
            .collect(),
        profiles: profiles(&loaded),
        project,
        here,
        worktrees,
        runs,
        events,
        warnings,
    })
}

/// Renews the session of the human caller when it is live and holds an instance of
/// `project`. It never creates a session and never brings back one that has expired.
/// Returns whether it renewed.
pub fn renew_if_held(deps: &Deps, project: &ProjectId) -> Result<bool, AppError> {
    let Ok(caller) = deps.sessions.resolve(&CallerHint::default()) else {
        return Ok(false);
    };
    if caller.kind != HolderKind::Human {
        return Ok(false);
    }
    let key = caller.key();
    let holds = deps
        .store
        .instances()?
        .iter()
        .any(|i| i.key.project == *project && !i.state.is_stopped() && i.held_by(&key));
    if !holds {
        return Ok(false);
    }
    renew_live_session(deps, &key)
}

fn instance_row(cx: &Ctx<'_>, inst: &Instance) -> InstanceRow {
    let (deps, now) = (cx.deps, cx.now);
    let holders = holders(deps, inst, now);
    let relation = relation_of(cx.caller, inst, &holders);
    let started_by = inst.starter_label.clone().or_else(|| {
        let starter = deps.store.session(inst.starter.as_ref()?).ok()??;
        Some(starter.label)
    });
    let mut rows: Vec<HolderRow> = holders
        .into_iter()
        .map(|h| HolderRow {
            time_left: h.time_left(&deps.settings.liveness, now),
            line: h.into_line(cx.caller),
        })
        .collect();
    // The sort is stable, so the others keep their stored order.
    rows.sort_by_key(|r| !r.line.is_caller);
    InstanceRow {
        relation,
        started_by,
        holders: rows,
        uptime: now.since(inst.started_at),
        linger_left: inst
            .linger_since
            .map(|since| inst.linger.saturating_sub(now.since(since))),
        instance: inst.clone(),
    }
}

/// An expired claim of the caller does not count: a sweep drops it.
fn relation_of(caller: Option<&SessionKey>, inst: &Instance, holders: &[Holder]) -> Relation {
    let Some(key) = caller else {
        return Relation::ViewOnly;
    };
    let holds = holders
        .iter()
        .any(|h| h.claim.session == *key && h.liveness != Liveness::Released);
    match (holds, inst.starter.as_ref() == Some(key)) {
        (false, _) => Relation::ViewOnly,
        (true, true) => Relation::Started,
        (true, false) => Relation::Joined,
    }
}

/// The checkouts of the project: those with an instance or a session, here first, then by
/// branch.
fn worktree_rows(
    cx: &Ctx<'_>,
    cache: &mut WorktreeCache,
    instances: Vec<InstanceRow>,
    sessions: Vec<(PathBuf, SessionRow)>,
) -> Vec<WorktreeRow> {
    type Parts = (Vec<InstanceRow>, Vec<SessionRow>);
    let mut parts: BTreeMap<PathBuf, Parts> = BTreeMap::new();
    for row in instances {
        let root = row.instance.key.checkout.clone();
        parts.entry(root).or_default().0.push(row);
    }
    for (root, row) in sessions {
        parts.entry(root).or_default().1.push(row);
    }
    let mut rows: Vec<WorktreeRow> = parts
        .into_iter()
        .map(|(root, (instances, mut sessions))| {
            sessions.sort_by(|a, b| {
                ((a.kind != HolderKind::Human), &a.label, &a.key).cmp(&(
                    (b.kind != HolderKind::Human),
                    &b.label,
                    &b.key,
                ))
            });
            let is_here = root == cx.here;
            let git = cache.checkout_of(cx.deps, &root, cx.now);
            worktree_row(root, is_here, git.as_ref(), instances, sessions)
        })
        .collect();
    rows.sort_by(|a, b| {
        (!a.is_here, a.branch.is_none(), &a.branch, &a.root).cmp(&(
            !b.is_here,
            b.branch.is_none(),
            &b.branch,
            &b.root,
        ))
    });
    rows
}

/// A checkout row. The branch the instances recorded is only for a checkout that git did
/// not answer for: a detached HEAD is an answer, and it has no branch.
fn worktree_row(
    root: PathBuf,
    is_here: bool,
    checkout: Option<&CheckoutInfo>,
    instances: Vec<InstanceRow>,
    sessions: Vec<SessionRow>,
) -> WorktreeRow {
    let recorded = instances.iter().find_map(|i| i.instance.branch.clone());
    WorktreeRow {
        branch: checkout.map_or(recorded, |c| c.branch.clone()),
        is_primary: checkout.map_or_else(
            || instances.iter().any(|i| i.instance.is_primary),
            |c| c.is_primary,
        ),
        root,
        is_here,
        instances,
        sessions,
    }
}

/// The warnings that probe ports and other projects: same-name projects, then foreign
/// listeners.
fn probe_texts(
    deps: &Deps,
    loaded: &LoadedConfig,
    project: &ProjectId,
    live: &[Instance],
) -> Vec<String> {
    let probed = probed_warnings(deps, &loaded.config, project, live);
    let mut texts = probed.same_name;
    texts.extend(
        probed
            .foreign
            .iter()
            .map(|(port, info)| foreign_listener_text(*port, info)),
    );
    texts
}

fn runs_of(cx: &Ctx<'_>) -> Result<Vec<RunRow>, AppError> {
    let runs = cx.deps.dev_runs.list(cx.project)?;
    Ok(runs
        .into_iter()
        .map(|record| {
            let probe = record.starter.as_ref().map(|s| cx.deps.identity.probe(s));
            let state = if record.end.is_some() {
                RunState::Ended
            } else if record.is_dead(probe, cx.now) {
                RunState::Dead
            } else {
                RunState::Running
            };
            RunRow { record, state }
        })
        .collect())
}
