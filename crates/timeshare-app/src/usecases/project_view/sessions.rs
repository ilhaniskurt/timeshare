//! The sessions of a project and the checkout each one shows under.

use super::{Ctx, SessionRow};
use crate::error::AppError;
use crate::usecases::claims_view::{session_liveness, time_left};
use crate::usecases::project_view::cache::WorktreeCache;
use std::path::PathBuf;
use timeshare_domain::ids::ServiceName;
use timeshare_domain::instance::Instance;
use timeshare_domain::session::{HolderKind, Liveness, Session};

/// The live or parked sessions that belong to the project, each with the root of the
/// checkout it shows under. `instances` are the project's, in checkout order.
///
/// A human session shows under the checkout of the viewer. An agent shows under the
/// checkout it works in when that is a checkout of this project, else under the first
/// instance it holds, else nowhere.
pub(super) fn session_rows(
    cx: &Ctx<'_>,
    cache: &mut WorktreeCache,
    instances: &[Instance],
) -> Result<Vec<(PathBuf, SessionRow)>, AppError> {
    let mut rows = Vec::new();
    for session in cx.deps.store.sessions()? {
        let liveness = session_liveness(cx.deps, &session, cx.now);
        if liveness == Liveness::Released {
            continue;
        }
        let held: Vec<&Instance> = instances
            .iter()
            .filter(|i| i.held_by(&session.key))
            .collect();
        if let Some(root) = placed_at(cx, cache, &session, &held) {
            rows.push((root, row_of(cx, &session, liveness, &held)));
        }
    }
    Ok(rows)
}

fn placed_at(
    cx: &Ctx<'_>,
    cache: &mut WorktreeCache,
    session: &Session,
    held: &[&Instance],
) -> Option<PathBuf> {
    if session.kind == HolderKind::Human {
        return Some(cx.here.to_path_buf());
    }
    let works_here = session.working_dir().and_then(|dir| {
        let root = cache.root_of(cx.deps, dir, cx.now)?;
        let project = cache.project_of_root(cx.deps, &root, cx.now)?;
        (project == *cx.project).then_some(root)
    });
    works_here.or_else(|| held.first().map(|i| i.key.checkout.clone()))
}

fn row_of(cx: &Ctx<'_>, s: &Session, liveness: Liveness, held: &[&Instance]) -> SessionRow {
    let mut holds: Vec<ServiceName> = held.iter().map(|i| i.key.service.clone()).collect();
    holds.sort();
    holds.dedup();
    SessionRow {
        key: s.key.clone(),
        label: s.label.clone(),
        kind: s.kind,
        liveness,
        activity: s.activity,
        time_left: time_left(&cx.deps.settings.liveness, s, liveness, cx.now),
        holds,
        is_caller: cx.caller == Some(&s.key),
    }
}
