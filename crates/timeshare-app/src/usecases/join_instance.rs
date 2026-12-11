//! `join_instance`: the viewer's `j`. A human claims exactly one running instance.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::CallerIdentity;
use crate::usecases::caller::{load_project, project_instance, touch_session};
use crate::usecases::claims_view::busy_unsettled;
use crate::usecases::dev::human_caller;
use crate::usecases::launch::service_in;
use crate::usecases::scene::Scene;
use crate::usecases::up_exec::{Exec, join};
use crate::usecases::up_observer::{Silent, UpOptions};
use crate::usecases::up_plan::{CallerSide, compare_running, input_spec};
use std::collections::BTreeMap;
use std::path::Path;
use timeshare_domain::fingerprint::{CONFIG_GROUP, Fingerprint, ReloadMode};
use timeshare_domain::ids::{Generation, InstanceId, ProjectId};
use timeshare_domain::instance::{Instance, InstanceState};

/// How often the comparison is made again when the instance is replaced while it runs.
const ATTEMPTS: usize = 3;

/// Claims the instance `id` for the human caller and nothing else: no start, no dependency,
/// no change of the session's work dir or of any capability. Only a human may call it
/// (`AgentSession`, checked before anything is read).
///
/// The instance must be in the project of `viewer_cwd`; a stopped, missing or foreign one
/// is `NotFound`. Starting, Ready and Restarting join. Crashed and Stopping are `Busy`, as
/// is an instance whose supervisor died and is not settled yet. The state is decided under
/// the project lock, after the dead supervisors are reaped.
///
/// A difference to the checkout of `viewer_cwd` never refuses the join. It is computed
/// before the project lock is taken, as `up --shared` computes it, and stored in
/// `Claim::mismatch`. A service that the config of `viewer_cwd` does not list differs in
/// the group `config`. As in `up`, a fingerprint that cannot be computed is the error.
/// An instance id outlives a stop, so under the lock the run is compared with the run that
/// was compared: when it was replaced meanwhile, the comparison is made again, at most
/// [`ATTEMPTS`] times, then the join is `Busy`. A claim that exists stays as it is.
pub fn join_instance(deps: &Deps, viewer_cwd: &Path, id: &InstanceId) -> Result<(), AppError> {
    let caller = human_caller(deps, "up", None)?;
    let (loaded, project) = load_project(deps, viewer_cwd)?;
    for _ in 0..ATTEMPTS {
        let compared = compare(deps, &loaded, &project, id)?;
        let _lock = deps.lock.project(&project)?;
        if join_locked(deps, &loaded, &project, &caller, &compared)? {
            return Ok(());
        }
    }
    Err(AppError::Busy(format!(
        "{} keeps being replaced; run the command again in a few seconds",
        id.0
    )))
}

/// The state of a run that its comparison depended on. A stop and a start under the same
/// id change it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    generation: Generation,
    reload: ReloadMode,
    started_with: Fingerprint,
    config_hash: Option<String>,
}

impl Run {
    fn of(inst: &Instance) -> Self {
        Self {
            generation: inst.generation.clone(),
            reload: inst.reload,
            started_with: inst.fingerprint_at_start.clone(),
            config_hash: inst.config_hash.clone(),
        }
    }
}

/// The groups in which a run differed from the viewer's checkout.
struct Compared {
    id: InstanceId,
    run: Run,
    mismatch: Option<Vec<String>>,
}

/// Joins under the project lock. Returns false, with no claim written, when the run is not
/// the one that `compared` describes. The caller's session is touched first.
fn join_locked(
    deps: &Deps,
    loaded: &LoadedConfig,
    project: &ProjectId,
    caller: &CallerIdentity,
    compared: &Compared,
) -> Result<bool, AppError> {
    let id = &compared.id;
    let now = deps.clock.now();
    touch_session(deps, caller, now)?;
    let scene = Scene::load(deps, loaded, caller, now)?;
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
    if Run::of(inst) != compared.run {
        return Ok(false);
    }
    let ex = Exec {
        deps,
        loaded,
        project: project.clone(),
        key: caller.key(),
        label: caller.label.clone(),
        kind: caller.kind,
        note: None,
        options: &UpOptions {
            observer: &Silent,
            wait_on_join: false,
        },
        orders: &BTreeMap::new(),
    };
    join(&ex, id, compared.mismatch.clone())?;
    Ok(true)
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

/// Compares the instance with the checkout of the viewer, without the project lock: the
/// slow part of the join stays outside it. The state is not checked here; the locked check
/// decides, after dead supervisors are reaped.
fn compare(
    deps: &Deps,
    loaded: &LoadedConfig,
    project: &ProjectId,
    id: &InstanceId,
) -> Result<Compared, AppError> {
    let inst = project_instance(deps, project, id)?;
    let run = Run::of(&inst);
    let compared = |mismatch| Compared {
        id: id.clone(),
        run: run.clone(),
        mismatch,
    };
    let Some(svc) = loaded.config.services.get(&inst.key.service) else {
        return Ok(compared(Some(vec![CONFIG_GROUP.to_owned()])));
    };
    // The variant of the instance, as the viewer's config has it. A config without it
    // would not launch the instance as it runs.
    let Ok((applied, _)) = service_in(
        &loaded.config,
        svc,
        inst.key.variant.as_ref(),
        inst.variant_origin.is_adhoc(),
    ) else {
        return Ok(compared(Some(vec![CONFIG_GROUP.to_owned()])));
    };
    let root = &loaded.checkout.root;
    let spec = input_spec(deps, svc, &loaded.config.root)?;
    let caller_fp = deps.fingerprinter.fingerprint(root, &spec)?;
    let caller = CallerSide {
        root,
        print: &caller_fp,
        spec: &spec,
        launch_hash: &applied.launch_hash(),
    };
    let (comparison, _) = compare_running(deps, &inst, &caller)?;
    Ok(compared(comparison.differing().map(<[String]>::to_vec)))
}
