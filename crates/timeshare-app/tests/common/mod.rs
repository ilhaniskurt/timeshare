//! Fixtures shared by the `up` tests: two checkouts of project `demo`.
#![allow(
    dead_code,
    reason = "shared by several test binaries; none uses every item"
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};
use timeshare_app::config::{
    CapabilityConfig, Profile, ProjectConfig, ServiceConfig, Variant, VariantService,
};
use timeshare_app::ports::config::LoadedConfig;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::session::{CallerHint, CallerIdentity, IdSourceKind};
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, CallbackLog, FAKE_BOOT, TestResult, World};
use timeshare_app::usecases::take::Take;
use timeshare_app::usecases::up::UpRequest;
use timeshare_domain::capability::{CapabilityDecl, Grant};
use timeshare_domain::claim::Claim;
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::{
    CapabilityName, InstanceId, InstanceKey, ProjectId, ServiceName, SessionId, VariantName,
};
use timeshare_domain::instance::{Instance, InstanceEvent, ReadinessOutcome};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{HolderKind, Session, SessionKey};

pub(crate) const MAIN: &str = "/w/main";
pub(crate) const WT: &str = "/w/wt";

pub(crate) fn svc(name: &str) -> ServiceConfig {
    ServiceConfig::new(name, "fake")
}

pub(crate) fn name(s: &str) -> ServiceName {
    ServiceName(s.into())
}

pub(crate) fn pay() -> CapabilityName {
    CapabilityName("pay".into())
}

/// What the store holds for `inst` now; `None` when it was removed.
#[track_caller]
pub(crate) fn stored_opt(world: &World, inst: &Instance) -> TestResult<Option<Instance>> {
    Ok(world.store().instance(&inst.id)?)
}

pub(crate) fn project() -> ProjectId {
    ProjectId::derive("demo", Path::new("/w/main/.git"))
}

/// Two checkouts of project `demo`: `/w/main` (primary) and `/w/wt`.
pub(crate) fn world(services: &[ServiceConfig], caps: &[(&str, u32)]) -> World {
    let world = World::new();
    for (root, primary) in [(MAIN, true), (WT, false)] {
        let config = ProjectConfig {
            name: "demo".into(),
            root: root.into(),
            capabilities: caps
                .iter()
                .map(|(name, limit)| {
                    let name = CapabilityName((*name).into());
                    let decl = CapabilityDecl {
                        name: name.clone(),
                        limit: *limit,
                    };
                    (
                        name,
                        CapabilityConfig {
                            decl,
                            description: None,
                        },
                    )
                })
                .collect(),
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
            branch: Some("main".into()),
            head: None,
            dirty: false,
        };
        world.config().set(root, LoadedConfig { config, checkout });
    }
    world
}

pub(crate) fn identity(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_ticks: 1,
        boot_id: FAKE_BOOT.into(),
    }
}

/// A Ready, watching instance whose supervisor (`pid`) and child (`pid + 1`) are live.
#[track_caller]
pub(crate) fn running(
    world: &World,
    service: &str,
    checkout: &str,
    pid: u32,
) -> TestResult<Instance> {
    running_in(world, project(), service, checkout, pid)
}

/// Like [`running`], in project `other` at `/o`, which `up` in `demo` does not lock.
#[track_caller]
pub(crate) fn running_elsewhere(world: &World, service: &str, pid: u32) -> TestResult<Instance> {
    running_in(world, other_project(), service, OTHER, pid)
}

pub(crate) const OTHER: &str = "/o";

pub(crate) fn other_project() -> ProjectId {
    ProjectId::derive("other", Path::new("/o/.git"))
}

#[track_caller]
fn running_in(
    world: &World,
    project: ProjectId,
    service: &str,
    checkout: &str,
    pid: u32,
) -> TestResult<Instance> {
    let key = InstanceKey::new(project, ServiceName(service.into()), checkout.into(), 0);
    running_key(world, key, pid)
}

/// Like [`running`], in the variant `variant` of the service.
#[track_caller]
pub(crate) fn running_variant(
    world: &World,
    service: &str,
    checkout: &str,
    pid: u32,
    variant: &str,
) -> TestResult<Instance> {
    let key = InstanceKey::new(project(), ServiceName(service.into()), checkout.into(), 0)
        .in_variant(Some(VariantName(variant.into())));
    running_key(world, key, pid)
}

#[track_caller]
fn running_key(world: &World, key: InstanceKey, pid: u32) -> TestResult<Instance> {
    let checkout = key.checkout.to_string_lossy().into_owned();
    let checkout = checkout.as_str();
    let now = world.deps().clock.now();
    world.processes().add_live(identity(pid));
    world.processes().add_live(identity(pid + 1));
    world.processes().add_group(pid + 1);
    let full = format!("fp-{checkout}");
    let inst = Instance {
        branch: Some("main".into()),
        worktree: checkout != MAIN,
        is_primary: checkout == MAIN,
        fingerprint_at_start: Fingerprint {
            groups: BTreeMap::from([("other".into(), full.clone())]),
            full,
        },
        last_ready_at: Some(now),
        supervisor: Some(identity(pid)),
        child: Some(identity(pid + 1)),
        child_pgid: Some(pid + 1),
        ..testing::instance(key, now)
    };
    world.store().put_instance(&inst)?;
    Ok(inst)
}

/// Adds a live anchorless holder session to `inst`.
#[track_caller]
pub(crate) fn hold(world: &World, inst: &mut Instance, id: &str, kind: HolderKind) -> TestResult {
    let now = world.deps().clock.now();
    let key = SessionKey::Id(SessionId(id.into()));
    world.store().put_session(&Session {
        kind,
        ..testing::session(key.clone(), now)
    })?;
    inst.holders.push(Claim {
        session: key,
        since: now,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

pub(crate) fn req(cwd: &str, services: &[&str], mode: Mode) -> UpRequest {
    UpRequest {
        cwd: cwd.into(),
        services: services.iter().map(|s| ServiceName((*s).into())).collect(),
        mode,
        shared_deps: false,
        take: Take::default(),
        note: None,
        variant: None,
        env: BTreeMap::new(),
        start_order: BTreeMap::new(),
        no_deps: false,
        hint: CallerHint::default(),
    }
}

/// A `--take` of the capabilities `words` (`all` for every one).
pub(crate) fn take(words: &[&str]) -> Take {
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    Take::parse(&words, None, false)
}

/// Turns `cap` on for `inst` (granted at its start) and stores it.
#[track_caller]
pub(crate) fn grant(world: &World, inst: &mut Instance, cap: &str) -> TestResult {
    inst.capabilities.insert(
        CapabilityName(cap.into()),
        Grant {
            on: true,
            granted_at: Some(inst.started_at),
        },
    );
    world.store().put_instance(inst)?;
    Ok(())
}

pub(crate) fn human_key() -> SessionKey {
    SessionKey::Human { uid: 1000 }
}

/// Makes the world's caller the human `user:1000:pts/0`.
pub(crate) fn as_human(world: &World) {
    world.sessions().set_caller(Ok(CallerIdentity {
        session_id: SessionId("user:1000:pts/0".into()),
        label: "you@pts/0".into(),
        kind: HolderKind::Human,
        anchor: None,
        source: IdSourceKind::Human,
    }));
}

/// Gives the human a stored session and a claim on `inst`.
#[track_caller]
pub(crate) fn human_claims(world: &World, inst: &mut Instance) -> TestResult {
    let now = world.deps().clock.now();
    world.store().put_session(&Session {
        session_id: SessionId("user:1000:pts/0".into()),
        label: "you@pts/0".into(),
        ..testing::session(human_key(), now)
    })?;
    inst.holders.push(Claim {
        session: human_key(),
        since: now,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

/// Declares profile `profile` in both checkouts' configs.
#[track_caller]
pub(crate) fn with_profile(
    world: &World,
    profile: &str,
    services: &[&str],
    mode: Mode,
) -> TestResult {
    let deps = world.deps();
    for root in [MAIN, WT] {
        let mut loaded = deps
            .config
            .load(Path::new(root), &deps.runtimes)?
            .ok_or("no config for the checkout")?;
        loaded.config.profiles.insert(
            profile.into(),
            Profile {
                services: services.iter().map(|s| name(s)).collect(),
                mode,
            },
        );
        world.config().set(root, loaded);
    }
    Ok(())
}

/// Declares variant `variant` in both checkouts' configs. `services` are the settings of the
/// variant for each service it changes.
#[track_caller]
pub(crate) fn with_variant(
    world: &World,
    variant: &str,
    linger: Option<Duration>,
    services: &[(&str, VariantService)],
) -> TestResult {
    let deps = world.deps();
    for root in [MAIN, WT] {
        let mut loaded = deps
            .config
            .load(Path::new(root), &deps.runtimes)?
            .ok_or("no config for the checkout")?;
        loaded.config.variants.insert(
            VariantName(variant.into()),
            Variant {
                linger,
                services: services
                    .iter()
                    .map(|(service, settings)| (name(service), settings.clone()))
                    .collect(),
            },
        );
        world.config().set(root, loaded);
    }
    Ok(())
}

/// Plays the supervisor of every spawned instance: it reports the child answering.
#[must_use]
pub(crate) fn answer(world: &World) -> CallbackLog {
    let deps = world.deps();
    let clock = world.clock().clone();
    let played = CallbackLog::default();
    let log = played.clone();
    world
        .spawner()
        .on_spawn_supervisor(Box::new(move |id: &InstanceId| {
            clock.hold_sleeps();
            let (deps, clock, id) = (deps.clone(), clock.clone(), id.clone());
            let log = log.clone();
            std::thread::spawn(move || {
                log.record(|| {
                    let _lock = deps.lock.project(&project())?;
                    let mut inst = deps
                        .store
                        .instance(&id)?
                        .ok_or("the spawned instance is not stored")?;
                    let event = InstanceEvent::Readiness(ReadinessOutcome::Answered);
                    inst.apply(event, deps.clock.now())?;
                    deps.store.put_instance(&inst)?;
                    Ok(())
                });
                clock.release_sleeps();
            });
        }));
    played
}

/// Waits until at least `n` threads wait for the project lock of `project()`.
#[track_caller]
pub(crate) fn wait_for_lock_waiters(world: &World, n: usize) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    while world.lock().project_waiters(&project()) < n {
        if Instant::now() > deadline {
            return Err(format!("fewer than {n} threads wait for the project lock").into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
