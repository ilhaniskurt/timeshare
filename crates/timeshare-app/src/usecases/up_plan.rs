//! Planning for `up`: resolution, capacity and capability grants, before any change.

use crate::config::{ProjectConfig, ServiceConfig};
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::fingerprint::InputSpec;
use crate::ports::lock::LockGuard;
use crate::ports::session::CallerIdentity;
use crate::usecases::caller::{parse_note, project_instances, update_session};
use crate::usecases::claims_view::{Holder, waiting_for_group};
use crate::usecases::config_error;
use crate::usecases::launch::{env_file_pairs, runtime_of, service_in};
use crate::usecases::scene::Scene;
use crate::usecases::take::Take;
use crate::usecases::up::UpRequest;
use crate::usecases::up_observer::UpOptions;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use timeshare_domain::capability::{
    CapabilityDecl, GrantView, HolderView, TakePlan, TakeRefusal, TakeRequest, auto_grant,
    plan_take,
};
use timeshare_domain::capacity::{CapacityScope, CapacityView, plan_capacity};
use timeshare_domain::claim::Note;
use timeshare_domain::env_file::is_shell_name;
use timeshare_domain::fingerprint::{
    Comparison, Fingerprint, ReloadMode, RunningPrint, compare, stale_groups, with_config,
};
use timeshare_domain::ids::{
    CapabilityName, InstanceId, InstanceKey, ProjectId, ServiceName, VariantName,
};
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::resolution::{
    Candidate, MismatchReport, Mode, Resolution, dependency_layers, resolve,
};
use timeshare_domain::session::HolderKind;
use timeshare_domain::start_order::order_conflict;
use timeshare_domain::telemetry::{Fact, UpOutcome};
use timeshare_domain::time::Timestamp;

/// Every service of one `up`, dependencies first.
#[derive(Debug)]
pub(super) struct UpPlan {
    pub(super) project: ProjectId,
    pub(super) requested: Vec<ServiceName>,
    pub(super) note: Option<Note>,
    pub(super) layers: Vec<Vec<PlannedService>>,
    pub(super) takes: Vec<PlannedTake>,
    /// The start order of each service of the config that has one: the config value, replaced
    /// by the request value.
    pub(super) orders: BTreeMap<ServiceName, u16>,
    /// Instances in any project, with their project, to stop so that the starts fit
    /// under the global `max_instances`. Written with the first layer.
    pub(super) global_evictions: Vec<(ProjectId, InstanceId)>,
}

#[derive(Debug)]
pub(super) struct PlannedService {
    pub(super) service: ServiceName,
    pub(super) action: PlannedAction,
}

/// What `up` does for one service.
#[derive(Debug)]
pub(super) enum PlannedAction {
    Join {
        instance: InstanceId,
        /// The groups that differ, for a join in mode `Shared`.
        despite: Option<Vec<String>>,
        /// Stale groups of the joined instance.
        stale: Option<Vec<String>>,
        lingering: bool,
        /// The caller already holds the instance.
        already_holding: bool,
        /// The instance runs without dependencies and this call has them: relaunch it.
        reconnect: bool,
    },
    RestartCrashed {
        instance: InstanceId,
        /// The flag of this call: the relaunch follows it, in both directions.
        no_deps: bool,
    },
    Start {
        key: InstanceKey,
        caller_fp: Fingerprint,
        /// Instances to stop to make room under `max_instances`.
        evictions: Vec<InstanceId>,
        /// Each listed capability and whether it is granted.
        grants: BTreeMap<CapabilityName, bool>,
        /// Mode `Here` although an instance that is not crashed could have been joined.
        forced_here: bool,
        /// The `--env` pairs of the instance: those of the call for a named service.
        env: BTreeMap<String, String>,
        /// Started by `up --no-deps`: a missing dependency gets the null address.
        no_deps: bool,
    },
}

impl PlannedService {
    /// The instance the caller will hold for this service.
    pub(super) fn target(&self) -> InstanceId {
        match &self.action {
            PlannedAction::Join { instance, .. }
            | PlannedAction::RestartCrashed { instance, .. } => instance.clone(),
            PlannedAction::Start { key, .. } => key.id(),
        }
    }

    pub(super) const fn is_start(&self) -> bool {
        matches!(self.action, PlannedAction::Start { .. })
    }

    /// Whether this service starts a new instance in a variant. An instance in a variant
    /// never gets a capability.
    fn starts_in_variant(&self) -> bool {
        matches!(&self.action, PlannedAction::Start { key, .. } if key.variant.is_some())
    }

    /// The instances to stop so that this service's start fits under `max_instances`.
    pub(super) fn evictions(&self) -> &[InstanceId] {
        match &self.action {
            PlannedAction::Start { evictions, .. } => evictions,
            PlannedAction::Join { .. } | PlannedAction::RestartCrashed { .. } => &[],
        }
    }

    /// How this service resolved, for telemetry.
    pub(super) fn outcome(&self) -> UpOutcome {
        match &self.action {
            PlannedAction::Join {
                already_holding: true,
                ..
            } => UpOutcome::AlreadyHolding,
            PlannedAction::Join {
                despite: None,
                lingering: true,
                ..
            } => UpOutcome::JoinedLingering,
            PlannedAction::Join { despite: None, .. } => UpOutcome::Joined,
            PlannedAction::Join {
                despite: Some(groups),
                ..
            } => UpOutcome::JoinedDespite {
                groups: groups.clone(),
            },
            PlannedAction::RestartCrashed { .. } => UpOutcome::RestartedCrashed,
            PlannedAction::Start {
                forced_here: true, ..
            } => UpOutcome::ForcedHere,
            PlannedAction::Start { .. } => UpOutcome::StartedCold,
        }
    }
}

/// How one service resolved.
enum Planned {
    Action(PlannedAction),
    Unresolved(MismatchReport),
}

/// What every step of one `up` gets.
pub(super) struct UpCtx<'a> {
    pub(super) deps: &'a Deps,
    pub(super) req: &'a UpRequest,
    pub(super) loaded: &'a LoadedConfig,
    pub(super) caller: &'a CallerIdentity,
    pub(super) options: &'a UpOptions<'a>,
}

#[derive(Debug)]
pub(super) struct PlannedTake {
    pub(super) service: ServiceName,
    pub(super) cap: CapabilityName,
    pub(super) requester: InstanceId,
    pub(super) plan: TakePlan,
}

impl Scene<'_> {
    /// Instances of `service`, in every variant, that count against `max_instances`.
    /// Stopping and unsettled instances are excluded.
    fn counted(&self, service: &ServiceName) -> impl Iterator<Item = &Instance> {
        self.instances
            .iter()
            .filter(move |i| i.key.service == *service && !self.blocked(i))
    }

    /// Instances of `service` in `variant` that can be joined. An instance in another
    /// variant is never a candidate.
    fn available(
        &self,
        service: &ServiceName,
        variant: Option<&VariantName>,
    ) -> impl Iterator<Item = &Instance> {
        self.counted(service)
            .filter(move |i| i.key.variant.as_ref() == variant)
    }

    fn blocked(&self, inst: &Instance) -> bool {
        matches!(inst.state, InstanceState::Stopping { .. }) || self.unsettled.contains(&inst.id)
    }

    /// Whether the caller's instance for `target` runs in the primary checkout.
    fn target_is_primary(&self, p: &PlannedService, target: &InstanceId) -> bool {
        if let PlannedAction::Start { key, .. } = &p.action {
            return primary_slot(self.loaded, key);
        }
        self.instances
            .iter()
            .find(|i| &i.id == target)
            .is_some_and(|i| i.is_primary)
    }
}

/// Whether a new instance at `key` is the primary instance: only ordinal 0 in the
/// primary checkout, and never one in a variant.
pub(super) fn primary_slot(loaded: &LoadedConfig, key: &InstanceKey) -> bool {
    loaded.checkout.is_primary && key.ordinal == 0 && key.variant.is_none()
}

/// The project of the loaded config.
pub(super) fn project_of(loaded: &LoadedConfig) -> ProjectId {
    let checkout = &loaded.checkout;
    ProjectId::derive(
        &loaded.config.name,
        checkout.common_dir.as_deref().unwrap_or(&checkout.root),
    )
}

/// Upserts the caller's session, reaps dead supervisors and plans every service.
/// `_locked` is the project lock, which the caller keeps for the first layer.
/// Nothing but the session and reaped instances changes.
pub(super) fn plan_up(
    cx: &UpCtx<'_>,
    now: Timestamp,
    _locked: &LockGuard,
) -> Result<UpPlan, AppError> {
    let cfg = &cx.loaded.config;
    if cx.req.no_deps && cx.req.services.is_empty() {
        return Err(AppError::Usage(
            "--no-deps needs the name of a service".into(),
        ));
    }
    let requested = requested_services(cfg, &cx.req.services)?;
    check_variant(cx)?;
    if cx.req.variant.is_some() {
        cx.deps.record(&project_of(cx.loaded), &[Fact::VariantUp]);
    }
    let note = parse_note(cx.req.note.as_deref())?;
    upsert_session(cx.deps, cx.caller, now)?;

    let depends: BTreeMap<ServiceName, Vec<ServiceName>> = cfg
        .services
        .iter()
        .map(|(name, s)| {
            let wanted = |dep: &&ServiceName| !cx.req.no_deps || requested.contains(dep);
            let deps = s.depends_on.iter().filter(wanted).cloned().collect();
            (name.clone(), deps)
        })
        .collect();
    let order = dependency_layers(&requested, &depends).map_err(|e| config_error(e.to_string()))?;
    let orders = effective_orders(cfg, &cx.req.start_order, &order, &depends)?;
    let scene = Scene::load(cx.deps, cx.loaded, cx.caller, now)?;
    let (layers, takes) = recorded(&scene, plan_layers(&scene, cx.req, &requested, order))?;
    let global_evictions = recorded(&scene, plan_global_evictions(cx.deps, &scene, &layers))?;
    if let Some(unused) = cx
        .req
        .take
        .named
        .iter()
        .find(|c| !takes.iter().any(|t| &t.cap == *c))
    {
        return Err(AppError::Usage(format!(
            "no requested service uses capability '{}'",
            unused.0
        )));
    }
    Ok(UpPlan {
        project: scene.project,
        requested,
        note,
        layers,
        takes,
        orders,
        global_evictions,
    })
}

/// The start order of every service of the config that has one, with the `--start-order`
/// values of the request in place of the config values.
fn effective_orders(
    cfg: &ProjectConfig,
    given: &BTreeMap<ServiceName, u16>,
    layers: &[Vec<ServiceName>],
    depends: &BTreeMap<ServiceName, Vec<ServiceName>>,
) -> Result<BTreeMap<ServiceName, u16>, AppError> {
    if let Some(unknown) = given
        .keys()
        .find(|service| !layers.iter().flatten().any(|s| s == *service))
    {
        return Err(AppError::Usage(format!(
            "--start-order names '{}', which is not a service of this run",
            unknown.0
        )));
    }
    let mut orders: BTreeMap<ServiceName, u16> = cfg
        .services
        .iter()
        .filter_map(|(name, s)| s.start_order.map(|o| (name.clone(), o)))
        .collect();
    orders.extend(given.iter().map(|(name, order)| (name.clone(), *order)));
    if let Some((dependent, dependency)) = order_conflict(&orders, depends) {
        return Err(AppError::Usage(format!(
            "--start-order: '{}' depends on '{}', so '{}' cannot start later",
            dependent.0, dependency.0, dependency.0
        )));
    }
    Ok(orders)
}

/// The request's `--env` needs a variant and names shell keys. The variant must be one of
/// the config, or ad hoc: a call with `--env`, or one that joins a running ad hoc instance
/// of that name. An instance in a variant takes no capability.
fn check_variant(cx: &UpCtx<'_>) -> Result<(), AppError> {
    let (cfg, req) = (&cx.loaded.config, cx.req);
    for key in req.env.keys() {
        if !is_shell_name(key) {
            return Err(AppError::Usage(
                "an --env key is a name: letters, digits and `_`, not starting with a digit"
                    .to_owned(),
            ));
        }
    }
    if let Some(key) = req
        .env
        .iter()
        .find_map(|(k, v)| v.contains('\0').then_some(k))
    {
        return Err(AppError::Usage(format!(
            "the value of --env {key} has a NUL byte, which an environment variable cannot hold"
        )));
    }
    let Some(variant) = &req.variant else {
        if req.env.is_empty() {
            return Ok(());
        }
        return Err(AppError::Usage(
            "--env needs --variant: the values are for an instance in a variant".to_owned(),
        ));
    };
    if !cfg.variants.contains_key(variant) && req.env.is_empty() && !runs_adhoc(cx, variant)? {
        return Err(unknown_variant(cfg, variant));
    }
    if !req.take.is_empty() {
        return Err(AppError::Usage(format!(
            "--take cannot go with --variant '{}': an instance in a variant never holds a capability",
            variant.0
        )));
    }
    Ok(())
}

/// The usage error of a variant that the config does not have, for a call without `--env`.
fn unknown_variant(cfg: &ProjectConfig, variant: &VariantName) -> AppError {
    let known: Vec<&str> = cfg.variants.keys().map(|v| v.0.as_str()).collect();
    let listed = if known.is_empty() {
        "this project has no variants".to_owned()
    } else {
        format!("the variants of this project are: {}", known.join(", "))
    };
    AppError::Usage(format!(
        "unknown variant '{}'; {listed}; --env makes an ad hoc variant",
        variant.0
    ))
}

/// A cheap early check, before anything is written: whether an ad hoc instance of `variant`
/// is recorded and not stopped, so that a call without `--env` can join it. `plan_service`
/// makes the real check, after the reap, for each service the call names.
fn runs_adhoc(cx: &UpCtx<'_>, variant: &VariantName) -> Result<bool, AppError> {
    let project = project_of(cx.loaded);
    Ok(project_instances(cx.deps, &project)?.iter().any(|i| {
        i.variant_origin.is_adhoc()
            && i.key.variant.as_ref() == Some(variant)
            && !i.state.is_stopped()
    }))
}

/// Plans one later layer again against fresh state, with the same rules as [`plan_up`].
/// `_locked` is the project lock the caller holds for this layer.
pub(super) fn plan_layer(
    cx: &UpCtx<'_>,
    requested: &[ServiceName],
    layer: Vec<ServiceName>,
    _locked: &LockGuard,
) -> Result<(Vec<PlannedService>, Vec<PlannedTake>), AppError> {
    let scene = Scene::load(cx.deps, cx.loaded, cx.caller, cx.deps.clock.now())?;
    let planned = plan_layers(&scene, cx.req, requested, vec![layer]);
    let (mut layers, takes) = recorded(&scene, planned)?;
    Ok((layers.pop().unwrap_or_default(), takes))
}

/// Records a planning refusal of `result` as telemetry, then returns `result`.
fn recorded<T>(scene: &Scene<'_>, result: Result<T, AppError>) -> Result<T, AppError> {
    if let Err(e) = &result {
        record_refusal(scene.deps, &scene.project, scene.caller.kind, e);
    }
    result
}

/// Records an unresolved service, a capacity refusal or a refused take as telemetry.
/// Other errors record nothing.
pub(super) fn record_refusal(deps: &Deps, project: &ProjectId, caller: HolderKind, err: &AppError) {
    let resolved = |outcome| Fact::Resolved { caller, outcome };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "only the three refusals are telemetry facts; every other `AppError`, also a new one, records nothing"
    )]
    let facts = match err {
        AppError::Unresolved { reports, .. } => reports
            .iter()
            .map(|report| {
                let groups: BTreeSet<&String> =
                    report.candidates.iter().flat_map(|c| &c.groups).collect();
                let groups = groups.into_iter().cloned().collect();
                resolved(UpOutcome::Unresolved { groups })
            })
            .collect(),
        AppError::Capacity { refusal, .. } => {
            let outcome = UpOutcome::RefusedCapacity {
                scope: refusal.scope,
            };
            vec![resolved(outcome)]
        }
        AppError::TakeRefused { .. } => vec![Fact::Take { granted: false }],
        _ => Vec::new(),
    };
    deps.record(project, &facts);
}

/// Named services get the request's mode; their dependencies get `Shared` or `Auto`.
fn service_mode(req: &UpRequest, requested: &[ServiceName], name: &ServiceName) -> Mode {
    if requested.contains(name) {
        req.mode
    } else if req.shared_deps {
        Mode::Shared
    } else {
        Mode::Auto
    }
}

/// Resolves, then plans capacity and capabilities for `order`. Any unresolved service
/// fails the whole plan.
fn plan_layers(
    scene: &Scene<'_>,
    req: &UpRequest,
    requested: &[ServiceName],
    order: Vec<Vec<ServiceName>>,
) -> Result<(Vec<Vec<PlannedService>>, Vec<PlannedTake>), AppError> {
    let cfg = &scene.loaded.config;
    let mut layers = Vec::new();
    let mut reports = Vec::new();
    for layer in order {
        let mut planned = Vec::new();
        for service in layer {
            let svc = enabled_service(cfg, &service)?;
            let mode = service_mode(req, requested, &service);
            // The pairs go to the services the call names, not to their dependencies.
            let env = requested.contains(&service).then_some(&req.env);
            match plan_service(scene, svc, mode, req, env)? {
                Planned::Action(action) => planned.push(PlannedService { service, action }),
                Planned::Unresolved(report) => reports.push(report),
            }
        }
        layers.push(planned);
    }
    if !reports.is_empty() {
        return Err(AppError::Unresolved {
            reports,
            requested: requested.to_vec(),
            variant: req.variant.clone(),
            with_env: !req.env.is_empty(),
        });
    }
    for p in layers.iter_mut().flatten() {
        if let PlannedAction::Start { evictions, .. } = &mut p.action {
            *evictions = plan_evictions(scene, &p.service)?;
        }
    }
    let takes = plan_capabilities(scene, &req.take, requested, &mut layers)?;
    Ok((layers, takes))
}

/// The named services, or every enabled one (in name order) when none is named.
fn requested_services(
    cfg: &ProjectConfig,
    named: &[ServiceName],
) -> Result<Vec<ServiceName>, AppError> {
    if named.is_empty() {
        return Ok(cfg
            .services
            .values()
            .filter(|s| s.enabled)
            .map(|s| s.name.clone())
            .collect());
    }
    for name in named {
        enabled_service(cfg, name)?;
    }
    Ok(named.to_vec())
}

fn enabled_service<'a>(
    cfg: &'a ProjectConfig,
    name: &ServiceName,
) -> Result<&'a ServiceConfig, AppError> {
    cfg.services
        .get(name)
        .filter(|s| s.enabled)
        .ok_or_else(|| AppError::NotFound(format!("service '{}'", name.0)))
}

/// Touches the caller's session. The first `up` of an agent session sets `called_up` in the
/// same write and counts the session once, whatever project it calls `up` in.
fn upsert_session(deps: &Deps, caller: &CallerIdentity, now: Timestamp) -> Result<(), AppError> {
    let mut first_up = false;
    update_session(deps, caller, now, |s| {
        s.touch(now);
        if s.kind == HolderKind::Agent && !s.called_up {
            s.called_up = true;
            first_up = true;
        }
    })?;
    if first_up {
        deps.record_outside_project(&[Fact::SessionCalledUp]);
    }
    Ok(())
}

pub(super) fn input_spec(
    deps: &Deps,
    svc: &ServiceConfig,
    root: &Path,
) -> Result<InputSpec, AppError> {
    let runtime = runtime_of(deps, svc)?;
    Ok(InputSpec {
        service_dir_inputs: if svc.inputs.is_empty() {
            runtime.default_inputs(svc, root)
        } else {
            svc.inputs.clone()
        },
        respect_gitignore: svc.respect_gitignore,
        groups: svc.input_groups.clone(),
    })
}

/// `env` are the `--env` pairs of a service that the call names (`None`: a dependency). When
/// the call has pairs, only an instance with the same pairs can be joined, in any checkout;
/// with instances and none of them the same, nothing is planned. A named service of an ad hoc
/// variant (not in the config) with no pairs can only be joined, never started: that is the
/// usage error of an unknown variant.
fn plan_service(
    scene: &Scene<'_>,
    svc: &ServiceConfig,
    mode: Mode,
    req: &UpRequest,
    env: Option<&BTreeMap<String, String>>,
) -> Result<Planned, AppError> {
    let variant = req.variant.as_ref();
    let deps = scene.deps;
    let cfg = &scene.loaded.config;
    let root = &scene.loaded.checkout.root;
    let spec = input_spec(deps, svc, &cfg.root)?;
    let caller_fp = deps.fingerprinter.fingerprint(root, &spec)?;
    let adhoc = variant.is_some_and(|v| !cfg.variants.contains_key(v));
    let caller_hash = service_in(cfg, svc, variant, adhoc)?.0.launch_hash();
    let named = env.is_some();
    let pairs = env.cloned().unwrap_or_default();
    let env = &pairs;
    let mut live: Vec<&Instance> = scene.available(&svc.name, variant).collect();
    if !env.is_empty() && !live.is_empty() {
        live.retain(|i| i.env_overrides == *env);
        if let (true, Some(variant)) = (live.is_empty(), variant) {
            return Err(AppError::EnvMismatch {
                service: svc.name.clone(),
                variant: variant.clone(),
            });
        }
    }
    let candidates = live
        .into_iter()
        .map(|i| candidate(scene, i, &caller_fp, &spec, &caller_hash))
        .collect::<Result<Vec<_>, _>>()?;
    let action = match resolve(&svc.name, mode, root, &candidates) {
        Resolution::Unresolved(report) => return Ok(Planned::Unresolved(report)),
        Resolution::RestartCrashed { instance } => PlannedAction::RestartCrashed {
            instance,
            no_deps: req.no_deps,
        },
        Resolution::Join { instance, despite } => {
            let stale = candidates
                .iter()
                .find(|c| c.instance == instance)
                .and_then(|c| c.stale.clone());
            let joined = scene.instances.iter().find(|i| i.id == instance);
            let caller = scene.caller.key();
            PlannedAction::Join {
                lingering: joined.is_some_and(|i| i.linger_since.is_some()),
                already_holding: joined.is_some_and(|i| i.held_by(&caller)),
                reconnect: !req.no_deps && joined.is_some_and(|i| !i.missing_deps.is_empty()),
                instance,
                despite,
                stale,
            }
        }
        Resolution::StartHere => {
            if let Some(v) = variant
                && adhoc
                && named
                && env.is_empty()
            {
                return Err(unknown_variant(cfg, v));
            }
            let key = InstanceKey::new(scene.project.clone(), svc.name.clone(), root.clone(), 0)
                .in_variant(variant.cloned());
            if let Some(busy) = own_slot_busy(scene, &key.id()) {
                return Err(busy);
            }
            // Before anything is committed: a start in a variant needs a readable env file.
            if let Some(v) = variant.filter(|_| !adhoc) {
                env_file_pairs(deps, cfg, v, &svc.name)?;
            }
            PlannedAction::Start {
                key,
                caller_fp,
                evictions: Vec::new(),
                grants: BTreeMap::new(),
                forced_here: mode == Mode::Here && candidates.iter().any(|c| !c.crashed),
                env: env.clone(),
                no_deps: req.no_deps,
            }
        }
    };
    Ok(Planned::Action(action))
}

/// The Busy error when the slot `id` of a planned start is still in use. `up` never waits
/// for it under the lock.
fn own_slot_busy(scene: &Scene<'_>, id: &InstanceId) -> Option<AppError> {
    let own = scene.instances.iter().find(|i| i.id == *id)?;
    Some(AppError::Busy(match own.child_pgid {
        Some(pgid) if scene.pending.contains(id) => {
            waiting_for_group(&own.key.service.0, pgid, true)
        }
        _ => format!(
            "{} in this checkout is stopping; run the command again in a few seconds",
            own.key.service.0
        ),
    }))
}

/// What a caller's checkout is compared by: its files and its launch config.
pub(super) struct CallerSide<'a> {
    pub(super) root: &'a Path,
    pub(super) print: &'a Fingerprint,
    pub(super) spec: &'a InputSpec,
    pub(super) launch_hash: &'a str,
}

/// How the caller's files and launch config compare with the running `inst`, and the
/// groups in which `inst` is stale.
pub(super) fn compare_running(
    deps: &Deps,
    inst: &Instance,
    caller: &CallerSide<'_>,
) -> Result<(Comparison, Option<Vec<String>>), AppError> {
    let CallerSide {
        root,
        print: caller_fp,
        spec,
        launch_hash: caller_hash,
    } = *caller;
    let fingerprinter = &deps.fingerprinter;
    let own = inst.key.checkout == root;
    let at_start = &inst.fingerprint_at_start;
    let (comparison, stale) = match inst.reload {
        // A watching instance in the caller's checkout runs the caller's files.
        ReloadMode::Watch if own => (Comparison::Match, None),
        ReloadMode::Watch => {
            let current = fingerprinter.fingerprint(&inst.key.checkout, spec)?;
            let running = RunningPrint {
                at_start,
                now: Some(&current),
            };
            (compare(caller_fp, running, ReloadMode::Watch), None)
        }
        ReloadMode::NoReload => {
            let current = if own {
                caller_fp.clone()
            } else {
                fingerprinter.fingerprint(&inst.key.checkout, spec)?
            };
            let running = RunningPrint {
                at_start,
                now: None,
            };
            (
                compare(caller_fp, running, ReloadMode::NoReload),
                stale_groups(ReloadMode::NoReload, at_start, &current),
            )
        }
    };
    Ok(with_config(
        comparison,
        stale,
        inst.config_hash.as_deref(),
        caller_hash,
        own,
    ))
}

fn candidate(
    scene: &Scene<'_>,
    inst: &Instance,
    caller_fp: &Fingerprint,
    spec: &InputSpec,
    caller_hash: &str,
) -> Result<Candidate, AppError> {
    let caller = CallerSide {
        root: &scene.loaded.checkout.root,
        print: caller_fp,
        spec,
        launch_hash: caller_hash,
    };
    let (comparison, stale) = compare_running(scene.deps, inst, &caller)?;
    let notes = scene
        .holders(inst)
        .into_iter()
        .filter(Holder::is_live)
        .filter_map(|h| {
            let note = h.claim.note?;
            Some((h.session.label, note.as_str().to_owned()))
        })
        .collect();
    Ok(Candidate {
        instance: inst.id.clone(),
        checkout: inst.key.checkout.clone(),
        ordinal: inst.key.ordinal,
        is_primary: inst.is_primary,
        crashed: inst.state == InstanceState::Crashed,
        comparison,
        stale,
        notes,
    })
}

/// The instances to evict so that a start of `service` fits under `max_instances`.
fn plan_evictions(scene: &Scene<'_>, service: &ServiceName) -> Result<Vec<InstanceId>, AppError> {
    let running: Vec<CapacityView> = scene
        .counted(service)
        .map(|i| capacity_view(scene, i))
        .collect();
    let max = scene.loaded.config.services[service].max_instances;
    plan_capacity(max, &running, 1, CapacityScope::Service).map_err(|refusal| AppError::Capacity {
        service: service.clone(),
        refusal,
    })
}

/// The instances, in any project, to evict so that every planned start fits under the
/// global `max_instances`. The per-service evictions are applied first: their victims
/// are leaving, so they are not counted. Stopping and Stopped instances are not live.
/// An instance this `up` joins or restarts counts as held: the caller is about to hold it.
/// Other projects are not locked, so two `up`s at once may go over by one each.
pub(super) fn plan_global_evictions(
    deps: &Deps,
    scene: &Scene<'_>,
    layers: &[Vec<PlannedService>],
) -> Result<Vec<(ProjectId, InstanceId)>, AppError> {
    let Some(max) = deps.settings.max_instances else {
        return Ok(Vec::new());
    };
    let planned = || layers.iter().flatten();
    let Some(first_start) = planned().find(|p| p.is_start()) else {
        return Ok(Vec::new());
    };
    let starts = u32::try_from(planned().filter(|p| p.is_start()).count()).unwrap_or(u32::MAX);
    let leaving: BTreeSet<&InstanceId> = planned().flat_map(PlannedService::evictions).collect();
    let targets: BTreeSet<InstanceId> = planned().map(PlannedService::target).collect();
    let live: Vec<Instance> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| !i.state.is_leaving() && !leaving.contains(&i.id))
        .collect();
    let running: Vec<CapacityView> = live
        .iter()
        .map(|i| {
            let mut view = capacity_view(scene, i);
            if targets.contains(&i.id) {
                view.live_holders = view.live_holders.max(1);
            }
            view
        })
        .collect();
    let victims =
        plan_capacity(Some(max), &running, starts, CapacityScope::Global).map_err(|refusal| {
            AppError::Capacity {
                service: first_start.service.clone(),
                refusal,
            }
        })?;
    Ok(live
        .into_iter()
        .filter(|i| victims.contains(&i.id))
        .map(|i| (i.key.project, i.id))
        .collect())
}

fn capacity_view(scene: &Scene<'_>, inst: &Instance) -> CapacityView {
    CapacityView {
        instance: inst.id.clone(),
        live_holders: scene.holders(inst).iter().filter(|h| h.is_live()).count(),
        lingering_since: inst.linger_since,
    }
}

/// Plans `--take` for the requested services and auto grants for planned starts, in
/// planning order. Each planned grant counts against the limit for the services
/// after it. Instances planned for eviction do not count (M-3).
fn plan_capabilities(
    scene: &Scene<'_>,
    take: &Take,
    requested: &[ServiceName],
    layers: &mut [Vec<PlannedService>],
) -> Result<Vec<PlannedTake>, AppError> {
    let cfg = &scene.loaded.config;
    if let Some(unknown) = take
        .named
        .iter()
        .find(|c| !cfg.capabilities.contains_key(c))
    {
        return Err(AppError::Usage(format!(
            "unknown capability '{}'",
            unknown.0
        )));
    }
    let caller_view = HolderView {
        session: scene.caller.key(),
        kind: scene.caller.kind,
        live: true,
    };
    let evicted: BTreeSet<InstanceId> = layers
        .iter()
        .flatten()
        .flat_map(|p| p.evictions().iter().cloned())
        .collect();
    let mut views: BTreeMap<CapabilityName, Vec<GrantView>> = BTreeMap::new();
    let mut on: BTreeMap<(InstanceId, CapabilityName), bool> = BTreeMap::new();
    let mut takes: Vec<PlannedTake> = Vec::new();
    let slots = layers.iter().flatten().flat_map(|p| {
        let listed = &cfg.services[&p.service].capabilities;
        listed.iter().map(move |cap| (p, cap))
    });
    for (p, cap) in slots {
        let Some(decl) = cfg.capabilities.get(cap) else {
            continue;
        };
        let target = p.target();
        let current = views
            .entry(cap.clone())
            .or_insert_with(|| scene.grant_views(cap, &evicted));
        let planned = GrantView {
            instance: target.clone(),
            is_primary: scene.target_is_primary(p, &target),
            granted_at: scene.now,
            holders: vec![caller_view.clone()],
        };
        if requested.contains(&p.service) && take.wants(cap) {
            let plan =
                plan_one_take(scene, take, &decl.decl, planned, current).map_err(|refusal| {
                    AppError::TakeRefused {
                        service: p.service.clone(),
                        cap: cap.clone(),
                        refusal,
                    }
                })?;
            if let TakePlan::Evict { victim, .. } = &plan {
                on.insert((victim.clone(), cap.clone()), false);
            }
            on.insert((target.clone(), cap.clone()), true);
            takes.push(PlannedTake {
                service: p.service.clone(),
                cap: cap.clone(),
                requester: target,
                plan,
            });
        } else if p.is_start() {
            let granted =
                !p.starts_in_variant() && auto_grant(&decl.decl, planned.is_primary, current);
            if granted {
                current.push(planned);
            }
            on.insert((target, cap.clone()), granted);
        }
    }
    assign_grants(layers, &on);
    Ok(takes)
}

/// Plans the take of one capability for `planned`, the grant the caller's instance would
/// get, and updates `current` as if the take were done.
fn plan_one_take(
    scene: &Scene<'_>,
    take: &Take,
    decl: &CapabilityDecl,
    planned: GrantView,
    current: &mut Vec<GrantView>,
) -> Result<TakePlan, TakeRefusal> {
    let request = TakeRequest {
        requester: planned.instance.clone(),
        requester_session: scene.caller.key(),
        requester_kind: scene.caller.kind,
        from: take.from.clone(),
        force: take.force,
    };
    let plan = plan_take(decl, &request, current)?;
    match &plan {
        TakePlan::AlreadyHeld => {}
        TakePlan::FreeSlot => current.push(planned),
        TakePlan::Evict { victim, .. } => {
            current.retain(|g| &g.instance != victim);
            current.push(planned);
        }
    }
    Ok(plan)
}

/// Gives each planned start the grants in `on` that name its instance.
fn assign_grants(
    layers: &mut [Vec<PlannedService>],
    on: &BTreeMap<(InstanceId, CapabilityName), bool>,
) {
    for p in layers.iter_mut().flatten() {
        if let PlannedAction::Start { key, grants, .. } = &mut p.action {
            let id = key.id();
            *grants = on
                .iter()
                .filter(|((inst, _), _)| *inst == id)
                .map(|((_, cap), granted)| (cap.clone(), *granted))
                .collect();
        }
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use crate::config::CapabilityConfig;
    use crate::ports::git::CheckoutInfo;
    use crate::ports::session::CallerHint;
    use crate::ports::store::StateStore;
    use crate::testing::{FAKE_BOOT, TestResult, World, expect_err};
    use crate::usecases::up_observer::Silent;

    use timeshare_domain::capability::CapabilityDecl;

    use timeshare_domain::process::ProcessIdentity;

    const MAIN: &str = "/w/main";
    const WT: &str = "/w/wt";

    fn project() -> ProjectId {
        ProjectId::derive("demo", Path::new("/w/main/.git"))
    }

    fn name(s: &str) -> ServiceName {
        ServiceName(s.into())
    }

    fn pay() -> CapabilityName {
        CapabilityName("pay".into())
    }

    /// Two checkouts of project `demo`: `/w/main` (primary) and `/w/wt`.
    fn world(services: &[ServiceConfig]) -> World {
        let world = World::new();
        for (root, primary) in [(MAIN, true), (WT, false)] {
            let config = ProjectConfig {
                name: "demo".into(),
                root: root.into(),
                capabilities: BTreeMap::from([(
                    pay(),
                    CapabilityConfig {
                        decl: CapabilityDecl {
                            name: pay(),
                            limit: 1,
                        },
                        description: None,
                    },
                )]),
                services: services
                    .iter()
                    .map(|s| (s.name.clone(), s.clone()))
                    .collect(),
                profiles: BTreeMap::new(),
                variants: BTreeMap::new(),
            };
            let checkout = CheckoutInfo {
                root: root.into(),
                common_dir: Some("/w/main/.git".into()),
                is_primary: primary,
                branch: None,
                head: None,
                dirty: false,
            };
            world.config().set(root, LoadedConfig { config, checkout });
        }
        world
    }

    /// A Ready, watching instance with a live supervisor.
    #[track_caller]
    fn running(world: &World, service: &str, checkout: &str) -> TestResult<Instance> {
        let now = world.deps().clock.now();
        let supervisor = ProcessIdentity {
            pid: 100,
            start_ticks: 1,
            boot_id: FAKE_BOOT.into(),
        };
        world.processes().add_live(supervisor.clone());
        let key = InstanceKey::new(project(), name(service), checkout.into(), 0);
        let full = format!("fp-{checkout}");
        let inst = Instance {
            worktree: checkout != MAIN,
            is_primary: checkout == MAIN,
            fingerprint_at_start: Fingerprint {
                groups: BTreeMap::from([("other".into(), full.clone())]),
                full,
            },
            last_ready_at: Some(now),
            supervisor: Some(supervisor),
            ..crate::testing::instance(key, now)
        };
        world.store().put_instance(&inst)?;
        Ok(inst)
    }

    #[track_caller]
    fn plan(world: &World, cwd: &str, services: &[&str], mode: Mode) -> TestResult<UpPlan> {
        plan_taking(world, cwd, services, mode, &[])
    }

    #[track_caller]
    fn plan_taking(
        world: &World,
        cwd: &str,
        services: &[&str],
        mode: Mode,
        take: &[&str],
    ) -> TestResult<UpPlan> {
        Ok(try_plan(world, cwd, services, mode, take)??)
    }

    #[track_caller]
    fn try_plan(
        world: &World,
        cwd: &str,
        services: &[&str],
        mode: Mode,
        take: &[&str],
    ) -> TestResult<Result<UpPlan, AppError>> {
        let deps = world.deps();
        let words: Vec<String> = take.iter().map(|t| (*t).to_owned()).collect();
        let req = UpRequest {
            cwd: cwd.into(),
            services: services.iter().map(|s| name(s)).collect(),
            mode,
            shared_deps: false,
            take: Take::parse(&words, None, false),
            note: None,
            variant: None,
            env: BTreeMap::new(),
            start_order: BTreeMap::new(),
            no_deps: false,
            hint: CallerHint::default(),
        };
        let caller = deps.sessions.resolve(&req.hint)?;
        let loaded = deps
            .config
            .load(&req.cwd, &deps.runtimes)?
            .ok_or("no config for the checkout")?;
        world.store().require_project_lock(world.lock());
        let guard = deps.lock.project(&project())?;
        let options = UpOptions {
            observer: &Silent,
            wait_on_join: false,
        };
        let cx = UpCtx {
            deps: &deps,
            req: &req,
            loaded: &loaded,
            caller: &caller,
            options: &options,
        };
        Ok(plan_up(&cx, deps.clock.now(), &guard))
    }

    #[test]
    fn named_services_keep_the_request_mode_and_the_rest_follow_shared_deps() {
        let mut req = UpRequest {
            cwd: MAIN.into(),
            services: vec![name("web")],
            mode: Mode::Here,
            shared_deps: false,
            take: Take::default(),
            note: None,
            variant: None,
            env: BTreeMap::new(),
            start_order: BTreeMap::new(),
            no_deps: false,
            hint: CallerHint::default(),
        };
        let requested = [name("web")];
        assert_eq!(service_mode(&req, &requested, &name("web")), Mode::Here);
        assert_eq!(service_mode(&req, &requested, &name("api")), Mode::Auto);
        req.shared_deps = true;
        assert_eq!(service_mode(&req, &requested, &name("web")), Mode::Here);
        assert_eq!(service_mode(&req, &requested, &name("api")), Mode::Shared);
    }

    fn resolution(p: &PlannedService) -> Resolution {
        match &p.action {
            PlannedAction::Join {
                instance, despite, ..
            } => Resolution::Join {
                instance: instance.clone(),
                despite: despite.clone(),
            },
            PlannedAction::RestartCrashed { instance, .. } => Resolution::RestartCrashed {
                instance: instance.clone(),
            },
            PlannedAction::Start { .. } => Resolution::StartHere,
        }
    }

    fn resolutions(plan: &UpPlan) -> Vec<Vec<(ServiceName, Resolution)>> {
        plan.layers
            .iter()
            .map(|l| {
                l.iter()
                    .map(|p| (p.service.clone(), resolution(p)))
                    .collect()
            })
            .collect()
    }

    /// The key of the instance that `p` starts.
    fn start_key(p: &PlannedService) -> Option<InstanceKey> {
        match &p.action {
            PlannedAction::Start { key, .. } => Some(key.clone()),
            PlannedAction::Join { .. } | PlannedAction::RestartCrashed { .. } => None,
        }
    }

    /// Whether the start `p` is granted `pay`; `None` when it is not listed or `p` starts
    /// nothing.
    fn pay_grant(p: &PlannedService) -> Option<bool> {
        match &p.action {
            PlannedAction::Start { grants, .. } => grants.get(&pay()).copied(),
            PlannedAction::Join { .. } | PlannedAction::RestartCrashed { .. } => None,
        }
    }

    /// The stale groups of the instance that `p` joins.
    fn stale(p: &PlannedService) -> Option<Vec<String>> {
        match &p.action {
            PlannedAction::Join { stale, .. } => stale.clone(),
            PlannedAction::Start { .. } | PlannedAction::RestartCrashed { .. } => None,
        }
    }

    #[test]
    fn up_plans_start_when_nothing_runs() -> TestResult {
        let world = world(&[ServiceConfig::new("web", "fake")]);

        let plan = plan(&world, MAIN, &["web"], Mode::Auto)?;

        assert_eq!(
            resolutions(&plan),
            vec![vec![(name("web"), Resolution::StartHere)]]
        );
        assert_eq!(
            start_key(&plan.layers[0][0]),
            Some(InstanceKey::new(project(), name("web"), MAIN.into(), 0))
        );
        assert!(plan.layers[0][0].evictions().is_empty() && plan.takes.is_empty());
        Ok(())
    }

    #[test]
    fn up_auto_joins_matching_instance() -> TestResult {
        let world = world(&[ServiceConfig::new("web", "fake")]);
        let inst = running(&world, "web", MAIN)?;

        let plan = plan(&world, MAIN, &["web"], Mode::Auto)?;

        let join = Resolution::Join {
            instance: inst.id,
            despite: None,
        };
        assert_eq!(resolutions(&plan), vec![vec![(name("web"), join)]]);
        assert_eq!(start_key(&plan.layers[0][0]), None);
        Ok(())
    }

    #[track_caller]
    fn set_stopping(world: &World, inst: &mut Instance) -> TestResult {
        inst.state = InstanceState::Stopping {
            reason: timeshare_domain::instance::StopReason::Requested,
        };
        world.store().put_instance(inst)?;
        Ok(())
    }

    #[test]
    fn up_ignores_stopping_instance() -> TestResult {
        let world = world(&[ServiceConfig::new("web", "fake")]);
        let mut inst = running(&world, "web", MAIN)?;
        set_stopping(&world, &mut inst)?;

        let plan = plan(&world, WT, &["web"], Mode::Auto)?;

        assert_eq!(
            resolutions(&plan),
            vec![vec![(name("web"), Resolution::StartHere)]]
        );
        Ok(())
    }

    #[test]
    fn capacity_ignores_stopping_instances() -> TestResult {
        let mut web = ServiceConfig::new("web", "fake");
        web.max_instances = Some(1);
        let world = world(&[web]);
        let mut inst = running(&world, "web", MAIN)?;
        set_stopping(&world, &mut inst)?;

        let plan = plan(&world, WT, &["web"], Mode::Here)?;

        assert_eq!(
            resolutions(&plan),
            vec![vec![(name("web"), Resolution::StartHere)]]
        );
        let evictions = plan.layers[0][0].evictions();
        assert!(evictions.is_empty(), "{evictions:?}");
        Ok(())
    }

    #[test]
    fn up_does_not_join_instance_whose_reap_is_pending() -> TestResult {
        let world = world(&[ServiceConfig::new("web", "fake")]);
        let mut inst = running(&world, "web", MAIN)?;
        let child = ProcessIdentity {
            pid: 101,
            start_ticks: 1,
            boot_id: FAKE_BOOT.into(),
        };
        world.processes().add_live(child.clone());
        world.processes().add_group(101);
        world.processes().keep_group(101);
        inst.child = Some(child);
        inst.child_pgid = Some(101);
        world.store().put_instance(&inst)?;
        world.processes().kill(100);

        let plan = plan(&world, WT, &["web"], Mode::Shared)?;

        assert_eq!(world.processes().killed(), vec![101]);
        assert!(world.store().instance(&inst.id)?.is_some());
        assert_eq!(
            resolutions(&plan),
            vec![vec![(name("web"), Resolution::StartHere)]]
        );
        Ok(())
    }

    fn with_pay(name: &str) -> ServiceConfig {
        let mut svc = ServiceConfig::new(name, "fake");
        svc.capabilities = vec![pay()];
        svc
    }

    #[test]
    fn two_services_one_capability_limit1_only_first_gets_it() -> TestResult {
        let world = world(&[with_pay("a"), with_pay("b")]);

        let plan = plan(&world, MAIN, &[], Mode::Auto)?;

        let grants: Vec<_> = plan.layers[0]
            .iter()
            .map(|p| (p.service.0.as_str(), pay_grant(p)))
            .collect();
        assert_eq!(grants, vec![("a", Some(true)), ("b", Some(false))]);
        Ok(())
    }

    #[test]
    fn take_for_a_and_autogrant_for_b_respect_limit() -> TestResult {
        let mut c = ServiceConfig::new("c", "fake");
        c.depends_on = vec![name("b")];
        let world = world(&[with_pay("a"), with_pay("b"), c]);

        let plan = plan_taking(&world, MAIN, &["a", "c"], Mode::Auto, &["pay"])?;

        let layer: Vec<_> = plan.layers[0]
            .iter()
            .map(|p| (p.service.0.as_str(), pay_grant(p)))
            .collect();
        assert_eq!(layer, vec![("a", Some(true)), ("b", Some(false))]);
        assert_eq!(plan.takes.len(), 1);
        assert_eq!(plan.takes[0].service, name("a"));
        assert_eq!(plan.takes[0].plan, TakePlan::FreeSlot);
        Ok(())
    }

    #[test]
    fn up_here_in_worktree_starts_web_joins_api() -> TestResult {
        let mut web = ServiceConfig::new("web", "fake");
        web.depends_on = vec![name("api")];
        let world = world(&[ServiceConfig::new("api", "fake"), web]);
        let api = running(&world, "api", MAIN)?;
        world
            .fingerprinter()
            .set(WT, api.fingerprint_at_start.clone());

        let plan = plan(&world, WT, &["web"], Mode::Here)?;

        let join = Resolution::Join {
            instance: api.id,
            despite: None,
        };
        assert_eq!(
            resolutions(&plan),
            vec![
                vec![(name("api"), join)],
                vec![(name("web"), Resolution::StartHere)],
            ]
        );
        assert_eq!(
            start_key(&plan.layers[1][0]),
            Some(InstanceKey::new(project(), name("web"), WT.into(), 0))
        );
        Ok(())
    }

    /// A primary `web` whose files match the worktree's, launched with `hash`.
    #[track_caller]
    fn primary_web_with_hash(hash: Option<&str>) -> TestResult<(World, Instance)> {
        let world = world(&[ServiceConfig::new("web", "fake")]);
        let mut web = running(&world, "web", MAIN)?;
        web.config_hash = hash.map(str::to_owned);
        world.store().put_instance(&web)?;
        world
            .fingerprinter()
            .set(WT, web.fingerprint_at_start.clone());
        Ok((world, web))
    }

    #[test]
    fn auto_joins_when_launch_config_matches() -> TestResult {
        let own = ServiceConfig::new("web", "fake").launch_hash();
        for hash in [Some(own.as_str()), None] {
            let (world, web) = primary_web_with_hash(hash)?;
            let plan = plan(&world, WT, &["web"], Mode::Auto)?;
            let join = Resolution::Join {
                instance: web.id,
                despite: None,
            };
            assert_eq!(resolutions(&plan), vec![vec![(name("web"), join)]]);
        }
        Ok(())
    }

    #[test]
    fn auto_refuses_an_instance_with_other_launch_config() -> TestResult {
        let (world, web) = primary_web_with_hash(Some("other-branch"))?;

        let err = expect_err(try_plan(&world, WT, &["web"], Mode::Auto, &[])?)?;

        let AppError::Unresolved { reports, .. } = err else {
            return Err(format!("expected a mismatch: {err:?}").into());
        };
        let candidates = &reports[0].candidates;
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].instance, web.id);
        assert_eq!(candidates[0].groups, vec!["config".to_owned()]);
        Ok(())
    }

    #[test]
    fn shared_joins_despite_other_launch_config() -> TestResult {
        let (world, web) = primary_web_with_hash(Some("other-branch"))?;

        let plan = plan(&world, WT, &["web"], Mode::Shared)?;

        let join = Resolution::Join {
            instance: web.id,
            despite: Some(vec!["config".into()]),
        };
        assert_eq!(resolutions(&plan), vec![vec![(name("web"), join)]]);
        // Stale is about the instance's own checkout; the caller's config is not its config.
        assert_eq!(stale(&plan.layers[0][0]), None);
        Ok(())
    }

    #[test]
    fn own_instance_with_edited_config_is_stale() -> TestResult {
        let (world, web) = primary_web_with_hash(Some("before-the-edit"))?;

        let plan = plan(&world, MAIN, &["web"], Mode::Here)?;

        let join = Resolution::Join {
            instance: web.id,
            despite: None,
        };
        assert_eq!(resolutions(&plan), vec![vec![(name("web"), join)]]);
        assert_eq!(stale(&plan.layers[0][0]), Some(vec!["config".into()]));
        Ok(())
    }

    #[test]
    fn nonzero_ordinal_in_primary_checkout_is_not_primary() -> TestResult {
        let world = world(&[with_pay("web")]);
        let deps = world.deps();
        let loaded = deps
            .config
            .load(Path::new(MAIN), &deps.runtimes)?
            .ok_or("no config for the checkout")?;
        let key = |ordinal| InstanceKey::new(project(), name("web"), MAIN.into(), ordinal);
        let decl = CapabilityDecl {
            name: pay(),
            limit: 1,
        };

        assert!(primary_slot(&loaded, &key(0)));
        assert!(!primary_slot(&loaded, &key(1)));
        // With limit 1 the one slot is reserved for the primary instance.
        assert!(auto_grant(&decl, primary_slot(&loaded, &key(0)), &[]));
        assert!(!auto_grant(&decl, primary_slot(&loaded, &key(1)), &[]));
        Ok(())
    }

    #[test]
    fn evicted_instance_frees_its_slot_for_auto_grant() -> TestResult {
        let mut web = with_pay("web");
        web.max_instances = Some(1);
        let world = world(&[web]);
        let deps = world.deps();
        let mut loaded = deps
            .config
            .load(Path::new(WT), &deps.runtimes)?
            .ok_or("no config for the checkout")?;
        loaded
            .config
            .capabilities
            .get_mut(&pay())
            .ok_or("no capability pay")?
            .decl
            .limit = 2;
        world.config().set(WT, loaded);
        // A non-primary, lingering, holderless instance in the only non-reserved slot.
        let mut victim = running(&world, "web", "/w/other")?;
        victim.is_primary = false;
        victim.linger_since = Some(victim.started_at);
        victim.capabilities.insert(
            pay(),
            timeshare_domain::capability::Grant::on(victim.started_at),
        );
        world.store().put_instance(&victim)?;

        let plan = plan(&world, WT, &["web"], Mode::Here)?;

        assert_eq!(plan.layers[0][0].evictions(), [victim.id]);
        assert_eq!(pay_grant(&plan.layers[0][0]), Some(true));
        Ok(())
    }
}
