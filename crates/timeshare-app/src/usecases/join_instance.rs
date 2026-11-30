//! `join_instance`: the viewer's `j`. A human claims exactly one running instance.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::usecases::caller::{load_project, touch_session};
use crate::usecases::claims_view::busy_unsettled;
use crate::usecases::dev::human_caller;
use crate::usecases::scene::Scene;
use crate::usecases::up_exec::{Exec, join};
use crate::usecases::up_observer::{Silent, UpOptions};
use crate::usecases::up_plan::{CallerSide, compare_running, input_spec};
use std::path::Path;
use timeshare_domain::fingerprint::CONFIG_GROUP;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::instance::{Instance, InstanceState};

/// Claims the instance `id` for the human caller and nothing else: no start, no dependency,
/// no change of the session's work dir or of any capability. Only a human may call it
/// (`AgentSession`, checked before anything is read).
///
/// The instance must be in the project of `viewer_cwd`; a stopped, missing or foreign one
/// is `NotFound`. Starting, Ready and Restarting join. Crashed and Stopping are `Busy`, as
/// is an instance whose supervisor died and is not settled yet.
///
/// A difference to the checkout of `viewer_cwd` never refuses the join. It is computed
/// before the project lock is taken, as `up --shared` computes it, and stored in
/// `Claim::mismatch`. A service that the config of `viewer_cwd` does not list differs in
/// the group `config`. As in `up`, a fingerprint that cannot be computed is the error.
/// A claim that exists stays as it is.
pub fn join_instance(deps: &Deps, viewer_cwd: &Path, id: &InstanceId) -> Result<(), AppError> {
    let caller = human_caller(deps, "up")?;
    let (loaded, project) = load_project(deps, viewer_cwd)?;
    let mismatch = mismatch_of(deps, &loaded, &project, id)?;
    let lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let scene = Scene::load(deps, &loaded, &caller, now)?;
    let inst = scene
        .instances
        .iter()
        .find(|i| i.id == *id)
        .ok_or_else(|| not_found(id))?;
    if scene.unsettled.contains(id) {
        let pending = scene.pending.contains(id);
        return Err(busy_unsettled(inst, &loaded.checkout.root, pending));
    }
    joinable(inst)?;
    let ex = Exec {
        deps,
        loaded: &loaded,
        project,
        key: caller.key(),
        label: caller.label.clone(),
        note: None,
        options: &UpOptions {
            observer: &Silent,
            wait_on_join: false,
        },
    };
    join(&ex, id, mismatch)?;
    drop(lock);
    Ok(())
}

fn not_found(id: &InstanceId) -> AppError {
    AppError::NotFound(format!("instance '{}'", id.0))
}

fn joinable(inst: &Instance) -> Result<(), AppError> {
    match inst.state {
        InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting => Ok(()),
        state @ (InstanceState::Stopping { .. }
        | InstanceState::Stopped { .. }
        | InstanceState::Crashed) => Err(AppError::Busy(format!(
            "{} is {}; only a running instance can be joined",
            inst.id.0,
            state.as_str()
        ))),
    }
}

/// The groups in which the instance differs from the checkout of the viewer, read without
/// the project lock. The slow part of the join stays outside the lock; the instance is read
/// again under it.
fn mismatch_of(
    deps: &Deps,
    loaded: &LoadedConfig,
    project: &ProjectId,
    id: &InstanceId,
) -> Result<Option<Vec<String>>, AppError> {
    let inst = deps
        .store
        .instance(id)?
        .filter(|i| i.key.project == *project && !i.state.is_stopped())
        .ok_or_else(|| not_found(id))?;
    joinable(&inst)?;
    let Some(svc) = loaded.config.services.get(&inst.key.service) else {
        return Ok(Some(vec![CONFIG_GROUP.to_owned()]));
    };
    let root = &loaded.checkout.root;
    let spec = input_spec(deps, svc, &loaded.config.root)?;
    let caller_fp = deps.fingerprinter.fingerprint(root, &spec)?;
    let caller = CallerSide {
        root,
        print: &caller_fp,
        spec: &spec,
        launch_hash: &svc.launch_hash(),
    };
    let (comparison, _) = compare_running(deps, &inst, &caller)?;
    Ok(comparison.differing().map(<[String]>::to_vec))
}
