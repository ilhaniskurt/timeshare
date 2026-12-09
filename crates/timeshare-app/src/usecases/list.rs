//! `ls`: the instances of a project, with who holds them, and the `SessionStart` block.

use crate::config::ProjectConfig;
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::port_probe::ListenerInfo;
use crate::ports::session::{CallerHint, CallerIdentity};
use crate::usecases::TAG;
use crate::usecases::caller::touch_session;
use crate::usecases::claims_view::{HolderLine, holder_lines, orphan_warning};
use crate::usecases::launch::service_in;
use crate::usecases::up_plan::{input_spec, project_of};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;
use timeshare_domain::fingerprint::{
    Comparison, Fingerprint, ReloadMode, stale_groups, with_config,
};
use timeshare_domain::ids::{CapabilityName, InstanceKey, ProjectId};
use timeshare_domain::instance::{Hold, Instance, InstanceState};
use timeshare_domain::session::{HolderKind, Liveness, Session, SessionKey};
use timeshare_domain::start_order::{name_without, waiting_word};
use timeshare_domain::time::{Timestamp, duration_text};

/// The most lines `context_block` returns.
const CONTEXT_LINES: usize = 15;

/// What `ls` is asked for.
#[derive(Clone, Debug)]
pub struct ListRequest {
    pub cwd: PathBuf,
    pub mine: bool,
    /// Every project in the store. Only instances of the cwd's project get a stale check
    /// and `free_slots`, because the config of the other projects is not loaded.
    pub all_projects: bool,
    /// Set by the `SessionStart` hook: skips the fingerprints, which are slow to compute.
    /// Use [`ListRequest::session_start`].
    pub context: bool,
    pub hint: CallerHint,
}

impl ListRequest {
    /// The request of the `SessionStart` hook: this project, no fingerprints.
    pub fn session_start(cwd: PathBuf, hint: CallerHint) -> Self {
        Self {
            cwd,
            mine: false,
            all_projects: false,
            context: true,
            hint,
        }
    }
}

/// One instance, ready to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceView {
    pub instance: Instance,
    pub holders: Vec<HolderLine>,
    /// The fingerprint of the instance's checkout now; computed only for `NoReload` instances.
    pub fingerprint_now: Option<Fingerprint>,
    pub stale: Option<Vec<String>>,
    pub lingering_left: Option<Duration>,
    /// For an instance that the caller holds as a human: the time before the session expires.
    pub human_time_left: Option<Duration>,
    /// Per capability of the project: the limit minus the instances that have it on.
    /// Empty for an instance of a project whose config is not loaded (`all_projects`).
    pub free_slots: BTreeMap<CapabilityName, u32>,
    pub uptime: Duration,
}

/// The result of `ls`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListReport {
    pub instances: Vec<InstanceView>,
    /// Listeners on a service's preferred port that no instance owns.
    pub foreign: Vec<(u16, ListenerInfo)>,
    pub warnings: Vec<String>,
}

/// Lists instances. It changes nothing, except that `mine` renews the caller's session
/// after the list is built. It does not reap dead supervisors and takes no project
/// lock.
///
/// Outside a project, and without `all_projects`, the report is empty.
pub fn list(deps: &Deps, req: &ListRequest) -> Result<ListReport, AppError> {
    list_with_config(deps, req).map(|(report, _)| report)
}

/// Like [`list`], and also the config of the cwd's project, when there is one. The
/// `SessionStart` hook needs both and must not load the config (and ask git) twice.
pub fn list_with_config(
    deps: &Deps,
    req: &ListRequest,
) -> Result<(ListReport, Option<ProjectConfig>), AppError> {
    let caller = deps.sessions.resolve(&req.hint);
    let caller = if req.mine { Some(caller?) } else { caller.ok() };
    let (report, config) = build_report(deps, req, caller.as_ref())?;
    if req.mine
        && let Some(c) = &caller
    {
        let now = deps.clock.now();
        touch_session(deps, c, now)?;
    }
    Ok((report, config))
}

fn build_report(
    deps: &Deps,
    req: &ListRequest,
    caller: Option<&CallerIdentity>,
) -> Result<(ListReport, Option<ProjectConfig>), AppError> {
    let now = deps.clock.now();
    let key = caller.map(CallerIdentity::key);
    let key = key.as_ref();
    // Every project's instances can be listed without this directory's config.
    let (loaded, load_warning) = match deps.config.load(&req.cwd, &deps.runtimes) {
        Ok(loaded) => (loaded, None),
        Err(e) if req.all_projects => (
            None,
            Some(format!("the config of this directory did not load: {e}")),
        ),
        Err(e) => return Err(e.into()),
    };
    let project = loaded.as_ref().map(project_of);
    if project.is_none() && !req.all_projects {
        return Ok((ListReport::default(), None));
    }
    let cfg = loaded.as_ref().map(|l| &l.config);

    let live: Vec<Instance> = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| !i.state.is_stopped())
        .collect();
    let rows = Rows {
        deps,
        now,
        key,
        loaded: loaded.as_ref(),
        project: project.as_ref(),
        fingerprints: !req.context,
        free_slots: project
            .as_ref()
            .zip(cfg)
            .map_or_default(|(p, cfg)| free_slots(&live, p, cfg)),
        human_session: match (caller, key) {
            (Some(c), Some(k)) if c.kind == HolderKind::Human => deps.store.session(k)?,
            _ => None,
        },
    };

    let mut shown: Vec<&Instance> = live
        .iter()
        .filter(|i| req.all_projects || Some(&i.key.project) == project.as_ref())
        .filter(|i| !req.mine || rows.held_by_caller(i))
        .collect();
    shown.sort_by_key(|i| {
        (
            i.key.project.0.clone(),
            i.key.service.0.clone(),
            i.key.checkout.clone(),
            i.key.ordinal,
            i.key.variant.clone(),
        )
    });

    let mut instances = Vec::new();
    let mut warnings: Vec<String> = load_warning.into_iter().collect();
    for inst in shown {
        warnings.extend(orphan_warning(inst));
        let (view, warning) = rows.view(inst);
        warnings.extend(warning);
        warnings.extend(rows.lost_variant(inst));
        instances.push(view);
    }

    let mut foreign = Vec::new();
    if let (Some(p), Some(cfg)) = (&project, cfg) {
        let probed = probed_warnings(deps, cfg, p, &live);
        foreign = probed.foreign;
        warnings.extend(probed.same_name);
    }
    let report = ListReport {
        instances,
        foreign,
        warnings,
    };
    Ok((report, loaded.map(|l| l.config)))
}

/// What `ls` and the viewer learn by probing ports and other projects' checkouts.
pub(crate) struct Probed {
    pub foreign: Vec<(u16, ListenerInfo)>,
    pub same_name: Vec<String>,
}

/// The foreign listeners and the same-name warnings of `project`, for the instances `live`
/// of every project.
pub(crate) fn probed_warnings(
    deps: &Deps,
    cfg: &ProjectConfig,
    project: &ProjectId,
    live: &[Instance],
) -> Probed {
    Probed {
        foreign: foreign_listeners(deps, cfg, live),
        same_name: same_name_warnings(deps, cfg, project, live),
    }
}

/// What the rows of one `ls` share.
struct Rows<'a> {
    deps: &'a Deps,
    now: Timestamp,
    /// The caller's session key.
    key: Option<&'a SessionKey>,
    /// The config of the caller's directory and its project.
    loaded: Option<&'a LoadedConfig>,
    project: Option<&'a ProjectId>,
    /// Whether to fingerprint the checkouts of the project's instances.
    fingerprints: bool,
    free_slots: BTreeMap<CapabilityName, u32>,
    /// The caller's session, when the caller is a human.
    human_session: Option<Session>,
}

impl Rows<'_> {
    fn held_by_caller(&self, inst: &Instance) -> bool {
        self.key.is_some_and(|k| inst.held_by(k))
    }

    /// A warning for an instance of the caller's checkout whose variant the config no longer
    /// has: the supervisor cannot relaunch it.
    fn lost_variant(&self, inst: &Instance) -> Option<String> {
        let variant = inst
            .key
            .variant
            .as_ref()
            .filter(|_| !inst.variant_origin.is_adhoc())?;
        let loaded = self.loaded?;
        let here =
            Some(&inst.key.project) == self.project && inst.key.checkout == loaded.checkout.root;
        if !here || loaded.config.variants.contains_key(variant) {
            return None;
        }
        Some(format!(
            "{} runs in variant '{}', which timeshare.toml no longer has: a relaunch of it fails",
            inst.key.service.0, variant.0
        ))
    }

    /// The row of `inst`, and a warning when its checkout cannot be fingerprinted.
    fn view(&self, inst: &Instance) -> (InstanceView, Option<String>) {
        let Self { deps, now, .. } = *self;
        let own = Some(&inst.key.project) == self.project;
        let cfg = self.loaded.map(|l| &l.config);
        let mut warning = None;
        let (fingerprint_now, stale) = match cfg {
            Some(cfg) if own && self.fingerprints => fingerprint_state(deps, cfg, inst)
                .unwrap_or_else(|e| {
                    warning = Some(format!(
                        "could not fingerprint {} in {}: {e}",
                        inst.key.service.0,
                        inst.key.checkout.display()
                    ));
                    (None, None)
                }),
            _ => (None, None),
        };
        // Only in the caller's checkout is the loaded config the one the instance's
        // checkout has now. The hash is cheap, so the SessionStart context gets it too.
        let here = self
            .loaded
            .filter(|l| own && inst.key.checkout == l.checkout.root);
        // A variant instance runs the service as its variant changes it. A config that
        // lost the variant says nothing about the instance.
        let applied = here
            .and_then(|l| {
                let svc = l.config.services.get(&inst.key.service)?;
                service_in(
                    &l.config,
                    svc,
                    inst.key.variant.as_ref(),
                    inst.variant_origin.is_adhoc(),
                )
                .ok()
            })
            .map(|(svc, _)| svc);
        let stale = match applied {
            Some(svc) => {
                let running = inst.config_hash.as_deref();
                with_config(Comparison::Match, stale, running, &svc.launch_hash(), true).1
            }
            None => stale,
        };
        let human_time_left = self
            .human_session
            .as_ref()
            .filter(|_| self.held_by_caller(inst))
            .map(|s| {
                let idle = now.since(s.last_command_at);
                deps.settings
                    .liveness
                    .human_idle_expiry
                    .saturating_sub(idle)
            });
        let view = InstanceView {
            holders: holder_lines(deps, inst, self.key, now),
            fingerprint_now,
            stale,
            lingering_left: inst
                .linger_since
                .map(|since| inst.linger.saturating_sub(now.since(since))),
            human_time_left,
            free_slots: if own {
                self.free_slots.clone()
            } else {
                BTreeMap::new()
            },
            uptime: now.since(inst.started_at),
            instance: inst.clone(),
        };
        (view, warning)
    }
}

fn free_slots(
    live: &[Instance],
    project: &ProjectId,
    cfg: &ProjectConfig,
) -> BTreeMap<CapabilityName, u32> {
    cfg.capabilities
        .iter()
        .map(|(name, c)| {
            let used = live
                .iter()
                .filter(|i| i.key.project == *project)
                .filter(|i| i.capabilities.get(name).is_some_and(|g| g.on))
                .count();
            let used = u32::try_from(used).unwrap_or(u32::MAX);
            (name.clone(), c.decl.limit.saturating_sub(used))
        })
        .collect()
}

/// The fingerprint now and the stale groups.
type FingerprintState = (Option<Fingerprint>, Option<Vec<String>>);

/// The fingerprint of a `NoReload` instance's checkout now, and the groups that changed
/// since it started. `Err` when the checkout cannot be fingerprinted: `ls` shows a warning
/// and goes on.
fn fingerprint_state(
    deps: &Deps,
    cfg: &ProjectConfig,
    inst: &Instance,
) -> Result<FingerprintState, AppError> {
    if inst.reload != ReloadMode::NoReload {
        return Ok((None, None));
    }
    let Some(svc) = cfg.services.get(&inst.key.service) else {
        return Ok((None, None));
    };
    let spec = input_spec(deps, svc, &cfg.root)?;
    let now = deps.fingerprinter.fingerprint(&inst.key.checkout, &spec)?;
    let stale = stale_groups(inst.reload, &inst.fingerprint_at_start, &now);
    Ok((Some(now), stale))
}

fn foreign_listeners(
    deps: &Deps,
    cfg: &ProjectConfig,
    live: &[Instance],
) -> Vec<(u16, ListenerInfo)> {
    let ports: BTreeSet<u16> = cfg
        .services
        .values()
        .filter_map(|s| s.preferred_port)
        .collect();
    ports
        .into_iter()
        .filter(|port| !live.iter().any(|i| i.port == *port))
        .filter_map(|port| deps.ports.listener(port).map(|info| (port, info)))
        .collect()
}

/// Another project with this project's name has live instances that use one of
/// this project's capabilities.
pub(crate) fn same_name_warnings(
    deps: &Deps,
    cfg: &ProjectConfig,
    project: &ProjectId,
    live: &[Instance],
) -> Vec<String> {
    let mut found: BTreeMap<(ProjectId, CapabilityName), &Instance> = BTreeMap::new();
    for inst in live {
        let other = &inst.key.project;
        if other == project || other.name() != cfg.name {
            continue;
        }
        for (cap, grant) in &inst.capabilities {
            if grant.on && cfg.capabilities.contains_key(cap) {
                found.entry((other.clone(), cap.clone())).or_insert(inst);
            }
        }
    }
    found
        .into_iter()
        .map(|((_, cap), inst)| {
            let dir = deps
                .git
                .checkout(&inst.key.checkout)
                .ok()
                .and_then(|c| c.common_dir)
                .unwrap_or_else(|| inst.key.checkout.clone());
            format!(
                "another project named '{}' ({}) has live instances using capability {}",
                cfg.name,
                dir.display(),
                cap.0
            )
        })
        .collect()
}

/// `port 3000 is in use by node (pid 4242), not by timeshare`.
pub fn foreign_listener_text(port: u16, info: &ListenerInfo) -> String {
    let who = match (&info.cmd, info.pid) {
        (Some(cmd), Some(pid)) => format!("{cmd} (pid {pid})"),
        (Some(cmd), None) => cmd.clone(),
        (None, Some(pid)) => format!("pid {pid}"),
        (None, None) => "another process".to_owned(),
    };
    format!("port {port} is in use by {who}, not by timeshare")
}

/// Who reads the `SessionStart` intro.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    /// The main agent of a session. It also gets the line about its subagents.
    Main,
    Subagent,
}

/// The static part of the `SessionStart` text: what timeshare is for this project and how
/// to use it. It is never cut. `None` when the project has no enabled service.
pub fn intro_block(config: &ProjectConfig, audience: Audience) -> Option<String> {
    let services: Vec<&str> = config
        .services
        .values()
        .filter(|s| s.enabled)
        .map(|s| s.name.0.as_str())
        .collect();
    if services.is_empty() {
        return None;
    }
    let mut lines = vec![services_line(&services), use_line()];
    let names: Vec<&str> = config.variants.keys().map(|v| v.0.as_str()).collect();
    lines.push(variants_line(&names));
    lines.push(finish_line());
    if audience == Audience::Main {
        lines.push(subagent_line());
    }
    Some(lines.join("\n"))
}

fn services_line(services: &[&str]) -> String {
    format!(
        "{TAG} This project's dev servers run through timeshare. Services: {}.",
        services.join(", ")
    )
}

fn use_line() -> String {
    format!(
        "{TAG} To use one: MCP tool `up` or `timeshare up <service>`. It returns the URL. Do not start a service directly."
    )
}

fn variants_line(names: &[&str]) -> String {
    if names.is_empty() {
        return format!(
            "{TAG} For a separate instance with other settings (for example a test database): `up <service> --variant NAME --env KEY=VALUE` makes one."
        );
    }
    format!(
        "{TAG} For a separate instance with other settings (for example a test database): `up <service>` with variant. Variants: {}.",
        names.join(", ")
    )
}

fn finish_line() -> String {
    format!(
        "{TAG} When you have finished: `leave`. To free the port immediately: `leave` with now."
    )
}

fn subagent_line() -> String {
    format!("{TAG} Tell each subagent that needs a server to use timeshare.")
}

fn block_head() -> String {
    format!("{TAG} Shared dev servers for this project:")
}

/// The instance block of the `SessionStart` text (the intro is `intro_block`), or `None` when
/// there is nothing to say. It has at most 15 lines.
/// Warnings and foreign listeners come first, so that a cut drops instance lines first.
pub fn context_block(r: &ListReport) -> Option<String> {
    let mut entries: Vec<String> = r
        .warnings
        .iter()
        .map(|w| format!("{TAG} warning: {w}"))
        .collect();
    entries.extend(
        r.foreign
            .iter()
            .map(|(port, info)| format!("{TAG} {}", foreign_listener_text(*port, info))),
    );
    entries.extend(r.instances.iter().map(instance_line));
    if entries.is_empty() {
        return None;
    }
    let room = CONTEXT_LINES - 1;
    if entries.len() > room {
        let hidden = entries.len() - (room - 1);
        entries.truncate(room - 1);
        entries.push(format!("{TAG} … {hidden} more (timeshare ls)"));
    }
    let mut lines = vec![block_head()];
    lines.extend(entries);
    Some(lines.join("\n"))
}

fn instance_line(v: &InstanceView) -> String {
    let inst = &v.instance;
    let without: Vec<&str> = inst.missing_deps.iter().map(|s| s.0.as_str()).collect();
    let svc = &name_without(&inst.key.service.0, &without);
    let url = &inst.url;
    match inst.state {
        InstanceState::Crashed => {
            return format!(
                "timeshare: {svc} crashed (was at {url}{}). Restart with: {}",
                variant_note(v),
                up_command(v)
            );
        }
        InstanceState::Stopping { .. } | InstanceState::Stopped { .. } => {
            return format!(
                "timeshare: {svc} is stopping (was at {url}{})",
                variant_note(v)
            );
        }
        InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting => {}
    }
    let waits_for: Vec<String> = inst
        .hold
        .as_ref()
        .map_or_default(Hold::services)
        .into_iter()
        .map(|s| s.0)
        .collect();
    let mut parts = vec![waiting_word(inst.state.as_str(), &waits_for)];
    if let (true, Some(branch)) = (inst.worktree, &inst.branch) {
        parts.push(format!("worktree {branch}"));
    }
    if let Some(variant) = &inst.key.variant {
        parts.push(format!("variant {}", variant.0));
    }
    parts.push(holders_text(v));
    if let Some(groups) = &v.stale {
        parts.push(format!("stale: {}", groups.join(", ")));
    }
    format!(
        "timeshare: {svc} running at {url} ({}). Join with: {}",
        parts.join(", "),
        up_command(v)
    )
}

/// `, variant testdb` for an instance in a variant, else nothing.
fn variant_note(v: &InstanceView) -> String {
    v.instance
        .key
        .variant
        .as_ref()
        .map_or_default(|variant| format!(", variant {}", variant.0))
}

fn up_command(v: &InstanceView) -> String {
    up_command_of(&v.instance.key)
}

/// The `up` command that reaches the instance of `key`: `--variant NAME` for a variant.
pub(crate) fn up_command_of(key: &InstanceKey) -> String {
    match &key.variant {
        Some(variant) => format!("timeshare up {} --variant {}", key.service.0, variant.0),
        None => format!("timeshare up {}", key.service.0),
    }
}

fn holders_text(v: &InstanceView) -> String {
    let live: Vec<&HolderLine> = v
        .holders
        .iter()
        .filter(|h| h.liveness == Liveness::Live)
        .collect();
    let name = |h: &HolderLine| {
        if h.is_caller {
            "you".to_owned()
        } else {
            h.label.clone()
        }
    };
    match live.as_slice() {
        [] => {
            let parked = v
                .holders
                .iter()
                .filter(|h| h.liveness == Liveness::Parked)
                .count();
            let parked = if parked > 0 {
                format!(" ({parked} parked)")
            } else {
                String::new()
            };
            match v.lingering_left {
                Some(left) => format!("lingering, {} left{parked}", duration_text(left)),
                None if parked.is_empty() => "no holders".to_owned(),
                None => format!("no live holders{parked}"),
            }
        }
        [h] if h.kind == HolderKind::Human => match v.human_time_left.filter(|_| h.is_caller) {
            Some(left) => format!("held by {} (human, {} left)", name(h), duration_text(left)),
            None => format!("held by {} (human)", name(h)),
        },
        _ => {
            let each: Vec<String> = live
                .iter()
                .map(|h| match &h.note {
                    Some(note) => format!("{} \"{note}\"", name(h)),
                    None => name(h),
                })
                .collect();
            let noun = if live.len() == 1 {
                "session"
            } else {
                "sessions"
            };
            format!("held by {} {noun}: {}", live.len(), each.join(", "))
        }
    }
}
