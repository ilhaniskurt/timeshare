//! `up`: join or start the services a caller asks for, all or nothing.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::usecases::caller::load_project;
use crate::usecases::claims_view::HolderLine;
use crate::usecases::take::Take;
use crate::usecases::up_exec::execute_plan;
use crate::usecases::up_observer::{Silent, UpOptions};
use crate::usecases::up_plan::{UpCtx, plan_up};
use std::collections::BTreeMap;
use std::path::PathBuf;
use timeshare_domain::ids::{CapabilityName, InstanceId, ServiceName, VariantName};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::resolution::Mode;

/// What the caller asked `up` for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpRequest {
    pub cwd: PathBuf,
    /// Empty means every enabled service.
    pub services: Vec<ServiceName>,
    pub mode: Mode,
    pub shared_deps: bool,
    pub take: Take,
    pub note: Option<String>,
    /// Start and join the services in this variant of the config; `None` is the default.
    pub variant: Option<VariantName>,
    /// `--env` pairs for the services the caller names (not their dependencies). They need a
    /// variant. Kept in the state directory, so they are not for secrets.
    pub env: BTreeMap<String, String>,
    /// `--start-order` values for this call: they replace `start_order` of the config.
    pub start_order: BTreeMap<ServiceName, u16>,
    /// Do not wait for, or hold for, the dependencies of the named services.
    pub no_deps: bool,
    pub hint: CallerHint,
}

/// What `up` did for one service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpAction {
    Joined,
    JoinedDespiteMismatch {
        groups: Vec<String>,
    },
    Started,
    RestartedCrashed,
    /// Restarted in place by `restart`.
    Restarted,
    /// Joined, and relaunched to give it the dependencies it ran without. `despite` holds
    /// the groups that differed, when the join was one despite a mismatch.
    Reconnected {
        despite: Option<Vec<String>>,
    },
}

/// The outcome for one service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceReport {
    pub service: ServiceName,
    pub instance: InstanceId,
    pub url: String,
    pub port: u16,
    pub action: UpAction,
    /// The variant the instance runs in; `None` for a default instance.
    pub variant: Option<VariantName>,
    pub readiness: Option<ReadinessOutcome>,
    pub holders: Vec<HolderLine>,
    pub capabilities: BTreeMap<CapabilityName, bool>,
    pub stale: Option<Vec<String>>,
    pub warnings: Vec<String>,
    /// The services of the blockers the instance was held for at the first poll that saw
    /// the hold; empty when it was never held.
    pub waited_for: Vec<ServiceName>,
    /// The dependencies the instance runs without (`Instance.missing_deps`).
    pub without: Vec<ServiceName>,
}

/// The outcome of `up`, dependencies first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpReport {
    pub services: Vec<ServiceReport>,
}

/// Like [`up_with`], with nobody watching and no wait for a joined instance.
pub fn up(deps: &Deps, req: &UpRequest) -> Result<UpReport, AppError> {
    let options = UpOptions {
        observer: &Silent,
        wait_on_join: false,
    };
    up_with(deps, req, &options)
}

/// Resolves every service and plans all starts, then starts the layers in order and
/// waits for each layer to be ready before the next one starts. The observer in
/// `options` sees each step. It can cancel before each layer is committed, the first
/// included, and during the readiness wait. With `wait_on_join`, a joined instance that
/// is still starting is waited for like a started one.
pub fn up_with(
    deps: &Deps,
    req: &UpRequest,
    options: &UpOptions<'_>,
) -> Result<UpReport, AppError> {
    let caller = deps.sessions.resolve(&req.hint)?;
    let (loaded, project) = load_project(deps, &req.cwd)?;
    // One lock acquisition covers the plan and the first layer.
    let guard = deps.lock.project(&project)?;
    let cx = UpCtx {
        deps,
        req,
        loaded: &loaded,
        caller: &caller,
        options,
    };
    let plan = plan_up(&cx, deps.clock.now(), &guard)?;
    execute_plan(&cx, plan, guard)
}
