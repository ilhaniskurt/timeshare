#![cfg(feature = "testing")]
//! The read model of the viewer: `project_view` and `renew_if_held`.

mod common;

use common::{
    MAIN, OTHER, as_human, grant, hold, human_claims, human_key, identity, name, other_project,
    project, running, running_elsewhere, svc, with_profile, world,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::ports::config::{ConfigError, ConfigLoader, GuardConfig, LoadedConfig};
use timeshare_app::ports::dev_runs::DevRunStore as _;
use timeshare_app::ports::events::EventLog;
use timeshare_app::ports::git::{CheckoutInfo, GitError, GitInfo};
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::ports::session::{CallerHint, IdentityError};
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::runtime::RuntimeRegistry;
use timeshare_app::testing::{self, CallbackLog, TestResult, World, expect_err};
use timeshare_app::usecases::list::{ListRequest, foreign_listener_text, list};
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunState, TimeLeft, WorktreeCache, WorktreeRow,
    project_view, renew_if_held,
};
use timeshare_domain::claim::Claim;
use timeshare_domain::dev_run::{DevRunEnd, DevRunRecord};
use timeshare_domain::event::{Event, EventKind, NewEvent};
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName, SessionId};
use timeshare_domain::instance::{Blocker, Hold, Instance, InstanceState};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{Activity, HolderKind, Liveness, Session, SessionKey};
use timeshare_domain::time::Timestamp;

const FEAT: &str = "/w/feat-map";
const FIX: &str = "/w/fix-auth";

fn minutes(n: u64) -> Duration {
    Duration::from_mins(n)
}

/// Registers the checkout `root` of project `demo`: its config and its git data.
#[track_caller]
fn add_checkout(world: &World, root: &str, branch: &str) -> TestResult {
    let deps = world.deps();
    let mut loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config for main")?;
    loaded.config.root = root.into();
    loaded.checkout = CheckoutInfo {
        root: root.into(),
        common_dir: Some("/w/main/.git".into()),
        is_primary: root == MAIN,
        branch: Some(branch.into()),
        head: None,
        dirty: false,
    };
    world.git().set(root, loaded.checkout.clone());
    world.config().set(root, loaded);
    Ok(())
}

/// Three checkouts of `demo`: `main` (where the viewer runs), `feat-map` and `fix-auth`.
#[track_caller]
fn demo(services: &[&str]) -> TestResult<World> {
    let configs: Vec<_> = services.iter().map(|s| svc(s)).collect();
    let world = world(&configs, &[]);
    add_checkout(&world, MAIN, "main")?;
    add_checkout(&world, FEAT, "feat-map")?;
    add_checkout(&world, FIX, "fix-auth")?;
    Ok(world)
}

#[track_caller]
fn view(world: &World) -> TestResult<ProjectView> {
    view_with(&world.deps(), &mut WorktreeCache::default())
}

#[track_caller]
fn view_with(
    deps: &timeshare_app::deps::Deps,
    cache: &mut WorktreeCache,
) -> TestResult<ProjectView> {
    view_in(deps, MAIN, cache)
}

#[track_caller]
fn view_in(
    deps: &timeshare_app::deps::Deps,
    cwd: &str,
    cache: &mut WorktreeCache,
) -> TestResult<ProjectView> {
    Ok(project_view(deps, Path::new(cwd), cache)?)
}

#[track_caller]
fn row<'a>(v: &'a ProjectView, root: &str) -> TestResult<&'a WorktreeRow> {
    v.worktrees
        .iter()
        .find(|w| w.root == Path::new(root))
        .ok_or_else(|| format!("no worktree {root}").into())
}

#[track_caller]
fn instance_row<'a>(v: &'a ProjectView, service: &str, root: &str) -> TestResult<&'a InstanceRow> {
    v.worktrees
        .iter()
        .flat_map(|w| &w.instances)
        .find(|r| {
            r.instance.key.service.0 == service
                && r.instance.key.checkout.as_path() == Path::new(root)
        })
        .ok_or_else(|| format!("no instance row {service}@{root}").into())
}

fn session_labels(w: &WorktreeRow) -> Vec<&str> {
    w.sessions.iter().map(|s| s.label.as_str()).collect()
}

fn all_session_labels(v: &ProjectView) -> Vec<&str> {
    v.worktrees.iter().flat_map(session_labels).collect()
}

fn agent_key(id: &str) -> SessionKey {
    SessionKey::Id(SessionId(id.into()))
}

/// A stored agent session working in `dir`; it is anchorless and Active.
#[track_caller]
fn put_agent(world: &World, id: &str, dir: Option<&str>) -> TestResult<SessionKey> {
    let key = agent_key(id);
    let now = world.deps().clock.now();
    world.store().put_session(&Session {
        cwd: dir.map(PathBuf::from),
        ..testing::session(key.clone(), now)
    })?;
    Ok(key)
}

/// Adds a claim of `key` to `inst` (its session is stored by the caller of this).
#[track_caller]
fn claim(world: &World, inst: &mut Instance, key: &SessionKey) -> TestResult {
    inst.holders.push(Claim {
        session: key.clone(),
        since: world.deps().clock.now(),
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

#[track_caller]
fn log_event(world: &World, project: ProjectId, at: u64) -> TestResult<u64> {
    Ok(world.events().append(NewEvent {
        at: Timestamp(at),
        project,
        instance: InstanceId("demo.web.0".into()),
        service: name("web"),
        actor: None,
        kind: EventKind::Started,
    })?)
}

#[test]
fn worktrees_group_instances_and_sessions() -> TestResult {
    let world = demo(&["api", "web"])?;
    as_human(&world);
    let mut api = running(&world, "api", MAIN, 1000)?;
    api.starter = Some(human_key());
    human_claims(&world, &mut api)?;
    let mut web = running(&world, "web", MAIN, 1010)?;
    let cb87 = put_agent(&world, "s-cb87", Some(MAIN))?;
    web.starter = Some(cb87.clone());
    claim(&world, &mut web, &cb87)?;
    claim(&world, &mut web, &human_key())?;
    running(&world, "web", FEAT, 1020)?;
    put_agent(&world, "s-44ae", Some(FIX))?;

    let v = view(&world)?;

    let shape: Vec<_> = v
        .worktrees
        .iter()
        .map(|w| {
            (
                w.root.display().to_string(),
                w.branch.clone(),
                w.is_here,
                w.is_primary,
            )
        })
        .collect();
    let expected = [
        (MAIN, "main", true, true),
        (FEAT, "feat-map", false, false),
        (FIX, "fix-auth", false, false),
    ];
    let expected: Vec<_> = expected
        .iter()
        .map(|(r, b, h, p)| ((*r).to_owned(), Some((*b).to_owned()), *h, *p))
        .collect();
    assert_eq!(shape, expected);
    let services = |w: &WorktreeRow| -> Vec<String> {
        w.instances
            .iter()
            .map(|i| i.instance.key.service.0.clone())
            .collect()
    };
    assert_eq!(services(row(&v, MAIN)?), ["api", "web"]);
    assert_eq!(services(row(&v, FEAT)?), ["web"]);
    assert_eq!(services(row(&v, FIX)?), Vec::<String>::new());
    assert_eq!(session_labels(row(&v, MAIN)?), ["you@pts/0", "s-cb87"]);
    assert_eq!(session_labels(row(&v, FEAT)?), Vec::<&str>::new());
    assert_eq!(session_labels(row(&v, FIX)?), ["s-44ae"]);
    assert_eq!(v.project, project());
    assert_eq!(v.name, "demo");
    assert_eq!(v.here, Path::new(MAIN));
    Ok(())
}

#[test]
fn worktrees_are_ordered_by_branch_after_the_one_here() -> TestResult {
    let world = demo(&["web"])?;
    // `fix-auth` sorts after `feat-map`, whatever the order of the roots.
    running(&world, "web", FIX, 1000)?;
    running(&world, "web", FEAT, 1010)?;
    running(&world, "web", MAIN, 1020)?;

    let v = view(&world)?;

    let roots: Vec<_> = v
        .worktrees
        .iter()
        .map(|w| w.root.display().to_string())
        .collect();
    assert_eq!(roots, [MAIN, FEAT, FIX]);
    Ok(())
}

#[test]
fn the_branch_is_the_current_one_and_falls_back_to_the_recorded_one() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", FEAT, 1000)?;
    web.branch = Some("recorded".into());
    world.store().put_instance(&web)?;

    let v = view(&world)?;
    assert_eq!(row(&v, FEAT)?.branch.as_deref(), Some("feat-map"));

    // The checkout is gone: the instance still shows, with the branch it recorded.
    world.git().set_error(FEAT, GitError::Failed("gone".into()));
    world.clock().advance(Duration::from_secs(6));
    let v = view(&world)?;
    assert_eq!(row(&v, FEAT)?.branch.as_deref(), Some("recorded"));
    assert_eq!(row(&v, FEAT)?.instances.len(), 1);
    Ok(())
}

#[test]
fn relation_started_joined_view_only() -> TestResult {
    let world = demo(&["web", "api", "db", "worker"])?;
    let caller = agent_key("sess-test");
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.starter = Some(caller.clone());
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    api.starter = Some(agent_key("s-other"));
    hold(&world, &mut api, "s-other", HolderKind::Agent)?;
    hold(&world, &mut api, "sess-test", HolderKind::Agent)?;
    let mut db = running(&world, "db", MAIN, 1020)?;
    db.starter = Some(agent_key("s-other"));
    hold(&world, &mut db, "s-other", HolderKind::Agent)?;
    // The caller started it and then left.
    let mut worker = running(&world, "worker", MAIN, 1030)?;
    worker.starter = Some(caller);
    world.store().put_instance(&worker)?;

    let v = view(&world)?;

    let relation = |s: &str| -> TestResult<Relation> { Ok(instance_row(&v, s, MAIN)?.relation) };
    assert_eq!(relation("web")?, Relation::Started);
    assert_eq!(relation("api")?, Relation::Joined);
    assert_eq!(relation("db")?, Relation::ViewOnly);
    assert_eq!(relation("worker")?, Relation::ViewOnly);
    Ok(())
}

#[test]
fn held_without_known_starter_is_joined() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.starter = None;
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;

    let v = view(&world)?;

    assert_eq!(instance_row(&v, "web", MAIN)?.relation, Relation::Joined);
    Ok(())
}

#[test]
fn an_unresolvable_caller_has_no_relation() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.starter = Some(agent_key("sess-test"));
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    world
        .sessions()
        .set_caller(Err(IdentityError::NotFound("none".into())));

    let v = view(&world)?;

    let row = instance_row(&v, "web", MAIN)?;
    assert_eq!(row.relation, Relation::ViewOnly);
    assert!(row.holders.iter().all(|h| !h.line.is_caller));
    assert!(
        v.worktrees
            .iter()
            .flat_map(|w| &w.sessions)
            .all(|s| !s.is_caller)
    );
    Ok(())
}

#[test]
fn an_expired_claim_of_the_caller_is_view_only() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.starter = Some(agent_key("sess-test"));
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    // The anchorless session expires after 30 minutes.
    world.clock().advance(minutes(31));

    let v = view(&world)?;

    let row = instance_row(&v, "web", MAIN)?;
    assert_eq!(row.relation, Relation::ViewOnly);
    assert_eq!(row.holders.len(), 1);
    assert_eq!(row.holders[0].line.liveness, Liveness::Released);
    Ok(())
}

#[test]
fn started_by_uses_the_stored_label_after_the_session_is_gone() -> TestResult {
    let world = demo(&["web", "api", "db"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.starter = Some(agent_key("s-gone"));
    web.starter_label = Some("s-gone-label".into());
    world.store().put_instance(&web)?;
    // No stored label: the live session's label.
    let mut api = running(&world, "api", MAIN, 1010)?;
    let live = put_agent(&world, "s-live", None)?;
    api.starter = Some(live);
    api.starter_label = None;
    world.store().put_instance(&api)?;
    // No label and no session: unknown.
    let mut db = running(&world, "db", MAIN, 1020)?;
    db.starter = Some(agent_key("s-nobody"));
    db.starter_label = None;
    world.store().put_instance(&db)?;

    let v = view(&world)?;

    let by = |s: &str| -> TestResult<Option<String>> {
        Ok(instance_row(&v, s, MAIN)?.started_by.clone())
    };
    assert_eq!(by("web")?.as_deref(), Some("s-gone-label"));
    assert_eq!(by("api")?.as_deref(), Some("s-live"));
    assert_eq!(by("db")?, None);
    Ok(())
}

#[test]
fn uptime_and_linger_are_given() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.linger_since = Some(world.deps().clock.now());
    world.store().put_instance(&web)?;
    world.clock().advance(Duration::from_secs(100));

    let v = view(&world)?;

    let row = instance_row(&v, "web", MAIN)?;
    assert_eq!(row.uptime, Duration::from_secs(100));
    assert_eq!(row.linger_left, Some(Duration::from_secs(500)));
    Ok(())
}

#[test]
fn a_held_instance_has_no_uptime_yet() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    web.state = InstanceState::Starting;
    web.readiness = None;
    web.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: web.generation.clone(),
            service: ServiceName("api".into()),
        }],
        until: Timestamp(9_000_000),
    });
    world.store().put_instance(&web)?;
    world.clock().advance(Duration::from_secs(100));

    let v = view(&world)?;

    assert_eq!(instance_row(&v, "web", MAIN)?.uptime, Duration::ZERO);
    Ok(())
}

#[test]
fn stopped_instances_and_other_projects_are_absent_and_crashed_ones_show() -> TestResult {
    let world = demo(&["web", "api", "db"])?;
    let mut stopped = running(&world, "web", MAIN, 1000)?;
    stopped.state = InstanceState::Stopped {
        reason: timeshare_domain::instance::StopReason::Requested,
    };
    world.store().put_instance(&stopped)?;
    let mut crashed = running(&world, "api", MAIN, 1010)?;
    crashed.state = InstanceState::Crashed;
    world.store().put_instance(&crashed)?;
    running_elsewhere(&world, "db", 1020)?;

    let v = view(&world)?;

    let ids: Vec<_> = v
        .worktrees
        .iter()
        .flat_map(|w| &w.instances)
        .map(|i| i.instance.key.service.0.clone())
        .collect();
    assert_eq!(ids, ["api"]);
    Ok(())
}

#[test]
fn sessions_of_other_projects_are_absent() -> TestResult {
    let world = demo(&["web"])?;
    add_other_project(&world)?;
    put_agent(&world, "s-elsewhere", Some(OTHER))?;
    put_agent(&world, "s-here", Some(MAIN))?;

    let v = view(&world)?;

    assert_eq!(all_session_labels(&v), ["s-here"]);
    Ok(())
}

/// Project `other` at `/o`: git and config.
#[track_caller]
fn add_other_project(world: &World) -> TestResult {
    let mut loaded = world
        .deps()
        .config
        .load(Path::new(MAIN), &world.deps().runtimes)?
        .ok_or("no config")?;
    loaded.config.name = "other".into();
    loaded.config.root = OTHER.into();
    loaded.checkout = CheckoutInfo {
        root: OTHER.into(),
        common_dir: Some("/o/.git".into()),
        is_primary: true,
        branch: Some("trunk".into()),
        head: None,
        dirty: false,
    };
    world.git().set(OTHER, loaded.checkout.clone());
    world.config().set(OTHER, loaded);
    Ok(())
}

#[test]
fn released_sessions_are_absent() -> TestResult {
    let world = demo(&["web"])?;
    put_agent(&world, "s-old", Some(MAIN))?;
    // The human session expires after 12 hours, the anchorless agent after 30 minutes.
    world.clock().advance(minutes(31));
    put_agent(&world, "s-new", Some(MAIN))?;

    let v = view(&world)?;

    assert_eq!(all_session_labels(&v), ["s-new"]);
    Ok(())
}

#[test]
fn parked_sessions_are_present() -> TestResult {
    let world = demo(&["web"])?;
    let now = world.deps().clock.now();
    world.processes().add_live(identity(3000));
    let key = agent_key("s-parked");
    world.store().put_session(&Session {
        anchor: Some(identity(3000)),
        activity: Activity::Idle { since: now },
        cwd: Some(MAIN.into()),
        ..testing::session(key, now)
    })?;
    world.clock().advance(minutes(31));

    let v = view(&world)?;

    let sessions = &row(&v, MAIN)?.sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].liveness, Liveness::Parked);
    assert_eq!(sessions[0].time_left, None);
    Ok(())
}

#[test]
fn session_without_dir_shows_under_an_instance_it_holds() -> TestResult {
    let world = demo(&["web", "api"])?;
    let mut web = running(&world, "web", FEAT, 1000)?;
    let key = put_agent(&world, "s-nodir", None)?;
    claim(&world, &mut web, &key)?;
    // It holds two: the first in checkout order is the one it shows under.
    let mut api = running(&world, "api", FIX, 1010)?;
    claim(&world, &mut api, &key)?;

    let v = view(&world)?;

    assert_eq!(session_labels(row(&v, FEAT)?), ["s-nodir"]);
    assert_eq!(session_labels(row(&v, FIX)?), Vec::<&str>::new());
    assert_eq!(all_session_labels(&v), ["s-nodir"]);
    let held = &row(&v, FEAT)?.sessions[0].holds;
    assert_eq!(held, &[name("api"), name("web")]);
    Ok(())
}

#[test]
fn session_without_dir_and_claims_is_absent() -> TestResult {
    let world = demo(&["web"])?;
    running(&world, "web", MAIN, 1000)?;
    put_agent(&world, "s-nothing", None)?;

    let v = view(&world)?;

    assert_eq!(all_session_labels(&v), Vec::<&str>::new());
    Ok(())
}

#[test]
fn a_session_working_elsewhere_but_holding_here_shows_under_what_it_holds() -> TestResult {
    let world = demo(&["web"])?;
    add_other_project(&world)?;
    let mut web = running(&world, "web", FEAT, 1000)?;
    let key = put_agent(&world, "s-away", Some(OTHER))?;
    claim(&world, &mut web, &key)?;

    let v = view(&world)?;

    assert_eq!(session_labels(row(&v, FEAT)?), ["s-away"]);
    Ok(())
}

#[test]
fn a_session_that_works_here_shows_in_the_checkout_it_works_in() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    let key = put_agent(&world, "s-fix", Some("/w/fix-auth/src"))?;
    claim(&world, &mut web, &key)?;

    let v = view(&world)?;

    assert_eq!(session_labels(row(&v, FIX)?), ["s-fix"]);
    assert_eq!(session_labels(row(&v, MAIN)?), Vec::<&str>::new());
    Ok(())
}

#[test]
fn a_work_dir_wins_over_the_hook_dir() -> TestResult {
    let world = demo(&["web"])?;
    let now = world.deps().clock.now();
    world.store().put_session(&Session {
        cwd: Some(MAIN.into()),
        work_dir: Some(FEAT.into()),
        ..testing::session(agent_key("s-work"), now)
    })?;

    let v = view(&world)?;

    assert_eq!(session_labels(row(&v, FEAT)?), ["s-work"]);
    Ok(())
}

#[test]
fn the_human_row_is_under_this_checkout() -> TestResult {
    let world = demo(&["web"])?;
    as_human(&world);
    // The human holds only an instance of another checkout and has no directory.
    let mut web = running(&world, "web", FEAT, 1000)?;
    human_claims(&world, &mut web)?;

    let v = view(&world)?;

    assert_eq!(session_labels(row(&v, MAIN)?), ["you@pts/0"]);
    assert_eq!(session_labels(row(&v, FEAT)?), Vec::<&str>::new());
    let me = &row(&v, MAIN)?.sessions[0];
    assert!(me.is_caller);
    assert_eq!(me.kind, HolderKind::Human);
    assert_eq!(me.holds, [name("web")]);
    assert_eq!(all_session_labels(&v).len(), 1);
    Ok(())
}

#[test]
fn an_expired_human_session_has_no_row() -> TestResult {
    let world = demo(&["web"])?;
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    world.clock().advance(Duration::from_hours(12));

    let v = view(&world)?;

    assert_eq!(all_session_labels(&v), Vec::<&str>::new());
    Ok(())
}

#[test]
fn deleted_session_dir_is_skipped() -> TestResult {
    let world = demo(&["web"])?;
    world
        .git()
        .set_error("/w/gone", GitError::Failed("no such directory".into()));
    put_agent(&world, "s-gone", Some("/w/gone"))?;
    put_agent(&world, "s-here", Some(MAIN))?;

    let v = view(&world)?;

    assert_eq!(all_session_labels(&v), ["s-here"]);
    Ok(())
}

#[test]
fn time_left_of_human_hold_and_idle_agent() -> TestResult {
    let world = demo(&["web"])?;
    as_human(&world);
    let now = world.deps().clock.now();
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    world.processes().add_live(identity(3000));
    world.processes().add_live(identity(3010));
    let held = agent_key("s-held");
    world.store().put_session(&Session {
        anchor: Some(identity(3000)),
        hold_until: Some(now.plus(minutes(32))),
        activity: Activity::Idle { since: now },
        ..testing::session(held.clone(), now)
    })?;
    let idle = agent_key("s-idle");
    world.store().put_session(&Session {
        anchor: Some(identity(3010)),
        activity: Activity::Idle { since: now },
        ..testing::session(idle.clone(), now)
    })?;
    let active = put_agent(&world, "s-active", None)?;
    for key in [&held, &idle, &active] {
        claim(&world, &mut web, key)?;
    }
    world.clock().advance(minutes(10));

    let v = view(&world)?;

    let by_label = |label: &str| -> TestResult<Option<TimeLeft>> {
        Ok(instance_row(&v, "web", MAIN)?
            .holders
            .iter()
            .find(|h| h.line.label == label)
            .ok_or("no holder")?
            .time_left)
    };
    let human = Some(TimeLeft::HumanExpiry(Duration::from_mins(12 * 60 - 10)));
    let hold_left = Some(TimeLeft::Hold(minutes(22)));
    let park = Some(TimeLeft::Park(minutes(20)));
    assert_eq!(by_label("you@pts/0")?, human);
    assert_eq!(by_label("s-held")?, hold_left);
    assert_eq!(by_label("s-idle")?, park);
    assert_eq!(by_label("s-active")?, None);
    let sessions = &row(&v, MAIN)?.sessions;
    let of = |label: &str| {
        sessions
            .iter()
            .find(|s| s.label == label)
            .map(|s| s.time_left)
    };
    assert_eq!(of("you@pts/0"), Some(human));
    assert_eq!(of("s-held"), Some(hold_left));
    assert_eq!(of("s-idle"), Some(park));
    assert_eq!(of("s-active"), Some(None));
    Ok(())
}

#[test]
fn unreadable_session_of_a_holder_shows_as_in_ls() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut web, "s-ab12", HolderKind::Agent)?;
    world.store().make_session_unreadable(agent_key("s-ab12"));

    let v = view(&world)?;

    let report = list(
        &world.deps(),
        &ListRequest {
            cwd: MAIN.into(),
            mine: false,
            all_projects: false,
            context: false,
            hint: CallerHint::default(),
        },
    )?;
    let holders = &instance_row(&v, "web", MAIN)?.holders;
    assert_eq!(holders.len(), 1);
    assert_eq!(holders[0].line, report.instances[0].holders[0]);
    assert_eq!(holders[0].line.liveness, Liveness::Live);
    assert_eq!(holders[0].time_left, None);
    Ok(())
}

#[test]
fn unfinished_run_of_a_dead_starter_shows_failed() -> TestResult {
    let world = demo(&["web"])?;
    let now = world.deps().clock.now();
    world.processes().add_live(identity(4000));
    let record = |id: &str| testing::dev_run(id, &project().0, now);
    let dead = DevRunRecord {
        starter: Some(identity(4999)),
        ..record("run-dead")
    };
    let running_run = DevRunRecord {
        starter: Some(identity(4000)),
        ..record("run-live")
    };
    let ended = DevRunRecord {
        starter: Some(identity(4999)),
        end: Some((now, DevRunEnd::Succeeded)),
        ..record("run-ended")
    };
    for run in [&dead, &running_run, &ended] {
        world.dev_runs().put(run)?;
    }
    // Another project's run does not show.
    world
        .dev_runs()
        .put(&testing::dev_run("run-other", &other_project().0, now))?;

    let v = view(&world)?;

    let states: Vec<_> = v
        .runs
        .iter()
        .map(|r| (r.record.id.0.clone(), r.state))
        .collect();
    assert_eq!(
        states,
        [
            ("run-dead".to_owned(), RunState::Dead),
            ("run-ended".to_owned(), RunState::Ended),
            ("run-live".to_owned(), RunState::Running),
        ]
    );
    Ok(())
}

#[test]
fn events_are_the_last_ten_of_the_project() -> TestResult {
    let world = demo(&["web"])?;
    for at in 1..=12 {
        log_event(&world, project(), at)?;
        if at % 4 == 0 {
            log_event(&world, other_project(), 1000 + at)?;
        }
    }

    let v = view(&world)?;

    let ats: Vec<u64> = v.events.iter().map(|e| e.at.0).collect();
    assert_eq!(ats, [12, 11, 10, 9, 8, 7, 6, 5, 4, 3]);
    assert!(v.events.iter().all(|e| e.project == project()));
    Ok(())
}

/// An event log that counts and records the `visit_after` calls.
struct CountingEvents {
    inner: Arc<dyn EventLog>,
    visits: Mutex<Vec<u64>>,
}

impl CountingEvents {
    fn visits(&self) -> MutexGuard<'_, Vec<u64>> {
        self.visits.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl EventLog for CountingEvents {
    fn append(&self, e: NewEvent) -> Result<u64, StoreError> {
        self.inner.append(e)
    }
    fn visit_after(&self, seq: u64, visit: &mut dyn FnMut(&Event)) -> Result<(), StoreError> {
        self.visits().push(seq);
        self.inner.visit_after(seq, visit)
    }
    fn last_seq(&self) -> Result<u64, StoreError> {
        self.inner.last_seq()
    }
}

#[test]
fn the_event_log_is_read_again_only_after_it_grew_and_only_from_where_it_ended() -> TestResult {
    let world = demo(&["web"])?;
    for at in 1..=3 {
        log_event(&world, project(), at)?;
    }
    let counting = Arc::new(CountingEvents {
        inner: world.deps().events,
        visits: Mutex::default(),
    });
    let mut deps = world.deps();
    deps.events = Arc::<CountingEvents>::clone(&counting);
    let mut cache = WorktreeCache::default();

    let first = view_with(&deps, &mut cache)?;
    let again = view_with(&deps, &mut cache)?;
    assert_eq!(*counting.visits(), [0]);
    assert_eq!(again.events, first.events);

    log_event(&world, project(), 4)?;
    let third = view_with(&deps, &mut cache)?;
    assert_eq!(*counting.visits(), [0, 3]);
    let ats: Vec<u64> = third.events.iter().map(|e| e.at.0).collect();
    assert_eq!(ats, [4, 3, 2, 1]);
    Ok(())
}

#[test]
fn no_fingerprint_is_computed() -> TestResult {
    let world = demo(&["web"])?;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    world.fingerprinter().on_fingerprint(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    world.fingerprinter().fail(MAIN);
    world.fingerprinter().fail(FEAT);
    let mut main = running(&world, "web", MAIN, 1000)?;
    main.reload = timeshare_domain::fingerprint::ReloadMode::NoReload;
    world.store().put_instance(&main)?;
    running(&world, "web", FEAT, 1010)?;

    let v = view(&world)?;

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(v.warnings, Vec::<String>::new());
    assert_eq!(v.worktrees.len(), 2);
    Ok(())
}

/// Counts the calls of the git port.
struct CountingGit {
    inner: Arc<dyn GitInfo>,
    checkouts: Mutex<Vec<PathBuf>>,
    roots: Mutex<Vec<PathBuf>>,
}

impl CountingGit {
    fn new(inner: Arc<dyn GitInfo>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            checkouts: Mutex::default(),
            roots: Mutex::default(),
        })
    }
    fn checkouts_of(&self, dir: &str) -> usize {
        let calls = self
            .checkouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        calls
            .iter()
            .filter(|d| d.as_path() == Path::new(dir))
            .count()
    }
    fn total(&self) -> usize {
        let checkouts = self
            .checkouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        checkouts.len() + roots.len()
    }
}

impl GitInfo for CountingGit {
    fn checkout(&self, dir: &Path) -> Result<CheckoutInfo, GitError> {
        self.checkouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(dir.to_path_buf());
        self.inner.checkout(dir)
    }
    fn root(&self, dir: &Path) -> Result<Option<PathBuf>, GitError> {
        self.roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(dir.to_path_buf());
        self.inner.root(dir)
    }
}

#[test]
fn git_is_asked_once_per_root_within_five_seconds() -> TestResult {
    let world = demo(&["web"])?;
    running(&world, "web", FEAT, 1000)?;
    put_agent(&world, "s-a", Some(FEAT))?;
    put_agent(&world, "s-b", Some(FEAT))?;
    put_agent(&world, "s-c", Some(FIX))?;
    put_agent(&world, "s-d", Some(MAIN))?;
    let git = CountingGit::new(world.deps().git);
    let mut deps = world.deps();
    deps.git = Arc::<CountingGit>::clone(&git);
    // The real loader asks git for the checkout too: that answer serves the view.
    deps.config = Arc::new(GitBackedConfig {
        git: Arc::<CountingGit>::clone(&git),
        inner: world.deps().config,
        guards: AtomicUsize::new(0),
    });
    let mut cache = WorktreeCache::default();

    view_with(&deps, &mut cache)?;
    for root in [MAIN, FEAT, FIX] {
        assert_eq!(git.checkouts_of(root), 1, "{root}");
    }
    let asked = git.total();

    world.clock().advance(Duration::from_secs(4));
    view_with(&deps, &mut cache)?;
    assert_eq!(git.total(), asked);

    world.clock().advance(Duration::from_secs(2));
    view_with(&deps, &mut cache)?;
    assert_eq!(git.checkouts_of(FEAT), 2);
    assert!(git.total() > asked);
    Ok(())
}

/// A config loader that asks git for the checkout first, as `TomlConfigLoader` does.
struct GitBackedConfig {
    git: Arc<dyn GitInfo>,
    inner: Arc<dyn ConfigLoader>,
    /// The calls of `load_for_guard`.
    guards: AtomicUsize,
}

impl ConfigLoader for GitBackedConfig {
    fn load(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<LoadedConfig>, ConfigError> {
        match self.git.checkout(cwd) {
            Ok(_) | Err(GitError::NotARepo) => {}
            Err(e) => return Err(ConfigError::message(e.to_string())),
        }
        self.inner.load(cwd, registry)
    }

    // The real loader finds the root without git here.
    fn load_for_guard(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<GuardConfig>, ConfigError> {
        self.guards.fetch_add(1, Ordering::SeqCst);
        self.inner.load_for_guard(cwd, registry)
    }
}

/// Counts the loads of the config port.
struct CountingConfig {
    inner: Arc<dyn ConfigLoader>,
    loads: AtomicUsize,
}

impl ConfigLoader for CountingConfig {
    fn load(
        &self,
        cwd: &Path,
        registry: &RuntimeRegistry,
    ) -> Result<Option<LoadedConfig>, ConfigError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.inner.load(cwd, registry)
    }
}

#[test]
fn the_config_of_the_cwd_is_cached_for_five_seconds() -> TestResult {
    let world = demo(&["web"])?;
    let config = Arc::new(CountingConfig {
        inner: world.deps().config,
        loads: AtomicUsize::new(0),
    });
    let mut deps = world.deps();
    deps.config = Arc::<CountingConfig>::clone(&config);
    let mut cache = WorktreeCache::default();

    view_with(&deps, &mut cache)?;
    let loads = config.loads.load(Ordering::SeqCst);
    // A config that breaks shows within five seconds, not at once.
    world
        .config()
        .set_error(MAIN, ConfigError::message("bad key".into()));
    view_with(&deps, &mut cache)?;
    assert_eq!(config.loads.load(Ordering::SeqCst), loads);

    world.clock().advance(Duration::from_secs(6));
    let err = format!("{:?}", expect_err(view_with(&deps, &mut cache))?);
    assert!(err.contains("bad key"), "{err}");
    Ok(())
}

#[test]
fn outside_a_project_the_view_is_a_config_error() -> TestResult {
    let world = demo(&["web"])?;

    let result = project_view(
        &world.deps(),
        Path::new("/nowhere"),
        &mut WorktreeCache::default(),
    );

    assert!(matches!(expect_err(result)?, AppError::Config(_)));
    Ok(())
}

#[test]
fn services_and_profiles_come_from_the_config_of_the_cwd() -> TestResult {
    let mut off = svc("legacy");
    off.enabled = false;
    let world = world(&[svc("web"), off, svc("api")], &[]);
    add_checkout(&world, MAIN, "main")?;
    with_profile(&world, "full", &["web", "api"], Mode::Here)?;

    let v = view(&world)?;

    assert_eq!(v.services, [name("api"), name("web")]);
    let profiles: Vec<_> = v.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(profiles, ["full"]);
    assert_eq!(v.profiles[0].services, [name("web"), name("api")]);
    Ok(())
}

fn listener() -> ListenerInfo {
    ListenerInfo {
        pid: Some(42),
        cmd: Some("node server.js".into()),
    }
}

/// An instance of another project, also named `demo`, that uses capability `db`.
#[track_caller]
fn same_name_elsewhere(world: &World) -> TestResult {
    world.git().set(
        "/o/main",
        CheckoutInfo {
            root: "/o/main".into(),
            common_dir: Some("/o/main/.git".into()),
            is_primary: true,
            branch: None,
            head: None,
            dirty: false,
        },
    );
    let mut inst = running(world, "web", "/o/main", 2000)?;
    world.store().delete_instance(&inst.id)?;
    inst.key.project = ProjectId::derive("demo", Path::new("/o/main/.git"));
    inst.id = inst.key.id();
    grant(world, &mut inst, "db")
}

#[test]
fn warnings_match_ls() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(7078);
    let mut api = svc("api");
    api.preferred_port = Some(7079);
    let world = world(&[web, api], &[("db", 1)]);
    add_checkout(&world, MAIN, "main")?;
    world.ports().set_listener(7078, Some(listener()));
    let mut orphan = running(&world, "api", MAIN, 1000)?;
    orphan.port = 7079;
    orphan.child_pgid = Some(1001);
    orphan.orphan_since = Some(world.deps().clock.now());
    world.store().put_instance(&orphan)?;
    same_name_elsewhere(&world)?;

    let v = view(&world)?;

    let report = list(
        &world.deps(),
        &ListRequest {
            cwd: MAIN.into(),
            mine: false,
            all_projects: false,
            context: false,
            hint: CallerHint::default(),
        },
    )?;
    let mut expected = report.warnings.clone();
    expected.extend(
        report
            .foreign
            .iter()
            .map(|(p, i)| foreign_listener_text(*p, i)),
    );
    assert_eq!(v.warnings, expected);
    assert_eq!(
        v.warnings,
        [
            format!("possible orphan group 1001 (instance {})", orphan.id.0),
            "another project named 'demo' (/o/main/.git) has live instances using capability db"
                .to_owned(),
            "port 7078 is in use by node server.js (pid 42), not by timeshare".to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn foreign_listeners_are_probed_once_per_five_seconds() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(7078);
    let world = world(&[web], &[]);
    add_checkout(&world, MAIN, "main")?;
    world.ports().set_listener(7078, Some(listener()));
    let deps = world.deps();
    let mut cache = WorktreeCache::default();

    assert_eq!(view_with(&deps, &mut cache)?.warnings.len(), 1);
    world.ports().set_listener(7078, None);
    world.clock().advance(Duration::from_secs(4));
    assert_eq!(view_with(&deps, &mut cache)?.warnings.len(), 1);
    world.clock().advance(Duration::from_secs(2));
    assert_eq!(view_with(&deps, &mut cache)?.warnings, Vec::<String>::new());
    Ok(())
}

#[test]
fn orphan_warnings_are_not_cached() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    let deps = world.deps();
    let mut cache = WorktreeCache::default();
    assert_eq!(view_with(&deps, &mut cache)?.warnings, Vec::<String>::new());

    web.child_pgid = Some(1001);
    web.orphan_since = Some(deps.clock.now());
    world.store().put_instance(&web)?;

    assert_eq!(view_with(&deps, &mut cache)?.warnings.len(), 1);
    Ok(())
}

#[test]
fn a_failing_dev_run_or_event_read_is_a_warning_not_a_failure() -> TestResult {
    let world = demo(&["web"])?;
    running(&world, "web", MAIN, 1000)?;
    log_event(&world, project(), 1)?;
    let deps = world.deps();
    let mut cache = WorktreeCache::default();
    world
        .dev_runs()
        .fail_next(StoreError::Io("runs unreadable".into()));

    let v = view_with(&deps, &mut cache)?;
    assert_eq!(v.worktrees.len(), 1);
    assert_eq!(v.runs, []);
    assert_eq!(v.events.len(), 1);
    assert_eq!(v.warnings.len(), 1);
    assert!(
        v.warnings[0].contains("runs unreadable"),
        "{:?}",
        v.warnings
    );

    // The events cannot be read now: the view keeps the ones of the last good read.
    log_event(&world, project(), 2)?;
    world
        .events()
        .fail_next(StoreError::Io("events unreadable".into()));
    let v = view_with(&deps, &mut cache)?;
    assert_eq!(v.worktrees.len(), 1);
    assert_eq!(v.events.iter().map(|e| e.at.0).collect::<Vec<_>>(), [1]);
    assert_eq!(v.warnings.len(), 1);
    assert!(
        v.warnings[0].contains("events unreadable"),
        "{:?}",
        v.warnings
    );
    Ok(())
}

#[test]
fn the_view_writes_nothing_locks_nothing_and_reaps_nothing() -> TestResult {
    let world = demo(&["web"])?;
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    // A dead supervisor: a reap would remove or change the record.
    world.processes().kill(1000);
    let puts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&puts);
    world.store().on_put_instance(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    let session_puts = world.store().session_puts();
    world.store().require_project_lock(world.lock());

    let v = view(&world)?;

    assert_eq!(puts.load(Ordering::SeqCst), 0);
    assert_eq!(world.store().session_puts(), session_puts);
    assert_eq!(world.lock().project_count(&project()), 0);
    assert_eq!(world.stored(&web.id)?, web);
    assert_eq!(v.worktrees[0].instances.len(), 1);
    Ok(())
}

/// A human with a claim on a running instance of this project; the clock is 1 h on.
#[track_caller]
fn human_with_claim(world: &World) -> TestResult<Instance> {
    as_human(world);
    let mut web = running(world, "web", MAIN, 1000)?;
    human_claims(world, &mut web)?;
    world.clock().advance(Duration::from_hours(1));
    Ok(web)
}

#[test]
fn renewal_moves_the_expiry_of_a_live_claim() -> TestResult {
    let world = demo(&["web"])?;
    human_with_claim(&world)?;
    let puts = world.store().session_puts();

    let renewed = renew_if_held(&world.deps(), &project())?;

    assert!(renewed);
    let session = world.store().session(&human_key())?.ok_or("no session")?;
    assert_eq!(session.last_command_at, world.deps().clock.now());
    assert_eq!(world.store().session_puts(), puts + 1);
    Ok(())
}

#[test]
fn renewal_never_revives_an_expired_session() -> TestResult {
    let world = demo(&["web"])?;
    human_with_claim(&world)?;
    world.clock().advance(Duration::from_hours(12));
    let puts = world.store().session_puts();
    let before = world.store().session(&human_key())?.ok_or("no session")?;

    let renewed = renew_if_held(&world.deps(), &project())?;

    assert!(!renewed);
    assert_eq!(world.store().session_puts(), puts);
    assert_eq!(world.store().session(&human_key())?, Some(before));
    Ok(())
}

#[test]
fn renewal_needs_a_claim_in_this_project() -> TestResult {
    let world = demo(&["web"])?;
    as_human(&world);
    // The only claim is on an instance of another project.
    let mut other = running_elsewhere(&world, "web", 2000)?;
    human_claims(&world, &mut other)?;
    world.clock().advance(Duration::from_hours(1));
    let puts = world.store().session_puts();

    assert!(!renew_if_held(&world.deps(), &project())?);
    assert_eq!(world.store().session_puts(), puts);

    // A claim on a stopped instance of this project does not count either.
    let mut stopped = running(&world, "web", MAIN, 1000)?;
    stopped.state = InstanceState::Stopped {
        reason: timeshare_domain::instance::StopReason::Requested,
    };
    claim(&world, &mut stopped, &human_key())?;
    assert!(!renew_if_held(&world.deps(), &project())?);
    assert_eq!(world.store().session_puts(), puts);
    Ok(())
}

#[test]
fn renewal_is_for_a_live_human_with_a_session_only() -> TestResult {
    let world = demo(&["web"])?;
    let mut web = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    let puts = world.store().session_puts();

    // An agent caller is not renewed.
    assert!(!renew_if_held(&world.deps(), &project())?);
    // A caller who cannot be resolved is not renewed.
    world
        .sessions()
        .set_caller(Err(IdentityError::NotFound("none".into())));
    assert!(!renew_if_held(&world.deps(), &project())?);
    // A human whose session is not stored gets none made.
    as_human(&world);
    claim(&world, &mut web, &human_key())?;
    assert!(!renew_if_held(&world.deps(), &project())?);
    assert_eq!(world.store().sessions()?.len(), 1);
    assert_eq!(world.store().session_puts(), puts);
    Ok(())
}

#[test]
fn renewal_checks_liveness_and_writes_under_the_sessions_lock() -> TestResult {
    let world = demo(&["web"])?;
    human_with_claim(&world)?;
    world.store().require_project_lock(world.lock());
    let log = CallbackLog::default();
    let (recorder, lock) = (log.clone(), world.lock().clone());
    world.store().on_next_session_read(
        human_key(),
        Box::new(move || {
            recorder.record(|| {
                if lock.sessions_held() {
                    Ok(())
                } else {
                    Err("the session was read without the sessions lock".into())
                }
            });
        }),
    );

    assert!(renew_if_held(&world.deps(), &project())?);

    log.check()
}

#[test]
fn an_anchorless_idle_agent_has_no_park_time_and_a_hold_still_shows() -> TestResult {
    let world = demo(&["web"])?;
    let now = world.deps().clock.now();
    let mut web = running(&world, "web", MAIN, 1000)?;
    let plain = agent_key("s-plain");
    world.store().put_session(&Session {
        activity: Activity::Idle { since: now },
        ..testing::session(plain.clone(), now)
    })?;
    let held = agent_key("s-held");
    world.store().put_session(&Session {
        activity: Activity::Idle { since: now },
        hold_until: Some(now.plus(minutes(20))),
        ..testing::session(held.clone(), now)
    })?;
    claim(&world, &mut web, &plain)?;
    claim(&world, &mut web, &held)?;
    world.clock().advance(minutes(5));

    let v = view(&world)?;

    let left = |label: &str| -> TestResult<Option<TimeLeft>> {
        Ok(instance_row(&v, "web", MAIN)?
            .holders
            .iter()
            .find(|h| h.line.label == label)
            .ok_or("no holder")?
            .time_left)
    };
    assert_eq!(left("s-plain")?, None);
    assert_eq!(left("s-held")?, Some(TimeLeft::Hold(minutes(15))));
    Ok(())
}

#[test]
fn a_detached_head_shows_no_branch_and_the_recorded_one_is_only_a_fallback() -> TestResult {
    let world = demo(&["web"])?;
    running(&world, "web", FEAT, 1000)?;
    world.git().set(
        FEAT,
        CheckoutInfo {
            root: FEAT.into(),
            common_dir: Some("/w/main/.git".into()),
            is_primary: false,
            branch: None,
            head: Some("abc123".into()),
            dirty: false,
        },
    );

    let v = view(&world)?;

    // The instance recorded `main`, but git answered: the checkout has no branch.
    assert_eq!(row(&v, FEAT)?.branch, None);
    Ok(())
}

#[test]
fn a_checkout_answer_for_another_root_is_ignored() -> TestResult {
    let world = demo(&["web"])?;
    running(&world, "web", FEAT, 1000)?;
    world.git().set(
        FEAT,
        CheckoutInfo {
            root: "/w/elsewhere".into(),
            common_dir: Some("/w/main/.git".into()),
            is_primary: true,
            branch: Some("wrong".into()),
            head: None,
            dirty: false,
        },
    );

    let v = view(&world)?;

    assert_eq!(row(&v, FEAT)?.branch.as_deref(), Some("main"));
    assert!(!row(&v, FEAT)?.is_primary);
    Ok(())
}

/// A checkout `root` whose config lives in `config_dir`; the project is `name`.
#[track_caller]
fn add_config_in(world: &World, config_dir: &str, root: &str, name: &str, git: bool) -> TestResult {
    let deps = world.deps();
    let mut loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config for main")?;
    loaded.config.name = name.into();
    loaded.config.root = config_dir.into();
    loaded.checkout = CheckoutInfo {
        root: root.into(),
        common_dir: git.then(|| PathBuf::from(format!("{root}/.git"))),
        is_primary: true,
        branch: git.then(|| "trunk".to_owned()),
        head: None,
        dirty: false,
    };
    if git {
        world.git().set(root, loaded.checkout.clone());
    }
    world.config().set(config_dir, loaded);
    Ok(())
}

#[test]
fn a_project_outside_git_shows_its_sessions() -> TestResult {
    let world = demo(&["web"])?;
    add_config_in(&world, "/n/plain", "/n/plain", "plain", false)?;
    put_agent(&world, "s-plain", Some("/n/plain/src"))?;
    put_agent(&world, "s-main", Some(MAIN))?;

    let v = view_in(&world.deps(), "/n/plain", &mut WorktreeCache::default())?;

    assert_eq!(v.name, "plain");
    assert_eq!(session_labels(row(&v, "/n/plain")?), ["s-plain"]);
    assert_eq!(all_session_labels(&v), ["s-plain"]);
    Ok(())
}

#[test]
fn a_config_in_a_subdirectory_of_the_repo_places_its_sessions_at_the_repo_root() -> TestResult {
    let world = demo(&["web"])?;
    add_config_in(&world, "/w/mono/apps/web", "/w/mono", "demo", true)?;
    add_config_in(&world, "/w/mono/apps/other", "/w/mono", "other", true)?;
    put_agent(&world, "s-web", Some("/w/mono/apps/web/src"))?;
    put_agent(&world, "s-other", Some("/w/mono/apps/other"))?;
    // The root of the repo has no config of its own.
    put_agent(&world, "s-root", Some("/w/mono"))?;

    let v = view_in(
        &world.deps(),
        "/w/mono/apps/web",
        &mut WorktreeCache::default(),
    )?;

    // Another project in the same repo is not this one.
    assert_eq!(all_session_labels(&v), ["s-web"]);
    assert_eq!(session_labels(row(&v, "/w/mono")?), ["s-web"]);
    Ok(())
}

/// The log of `inner`, with a counter that is `gap` ahead of the highest seq.
struct GapEvents {
    inner: Arc<dyn EventLog>,
    gap: u64,
    visits: AtomicUsize,
}

impl EventLog for GapEvents {
    fn append(&self, e: NewEvent) -> Result<u64, StoreError> {
        self.inner.append(e)
    }
    fn visit_after(&self, seq: u64, visit: &mut dyn FnMut(&Event)) -> Result<(), StoreError> {
        self.visits.fetch_add(1, Ordering::SeqCst);
        self.inner.visit_after(seq, visit)
    }
    fn last_seq(&self) -> Result<u64, StoreError> {
        Ok(self.inner.last_seq()? + self.gap)
    }
}

#[test]
fn a_gap_in_the_event_counter_does_not_rescan_the_log_every_call() -> TestResult {
    let world = demo(&["web"])?;
    log_event(&world, project(), 1)?;
    let events = Arc::new(GapEvents {
        inner: world.deps().events,
        gap: 5,
        visits: AtomicUsize::new(0),
    });
    let mut deps = world.deps();
    deps.events = Arc::<GapEvents>::clone(&events);
    let mut cache = WorktreeCache::default();

    for _ in 0..3 {
        assert_eq!(view_with(&deps, &mut cache)?.events.len(), 1);
    }

    assert_eq!(events.visits.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn a_clock_that_steps_back_does_not_keep_old_answers() -> TestResult {
    let world = demo(&["web"])?;
    let deps = world.deps();
    let mut cache = WorktreeCache::default();
    view_with(&deps, &mut cache)?;
    world
        .config()
        .set_error(MAIN, ConfigError::message("bad key".into()));
    let now = deps.clock.now();
    world.clock().set(Timestamp(now.0 - 3_600_000));

    let err = format!("{:?}", expect_err(view_with(&deps, &mut cache))?);

    assert!(err.contains("bad key"), "{err}");
    Ok(())
}

#[test]
fn probe_warnings_are_kept_per_cwd() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(7078);
    let world = world(&[web], &[]);
    add_checkout(&world, MAIN, "main")?;
    add_checkout(&world, FEAT, "feat-map")?;
    // This checkout's config prefers another port.
    let deps = world.deps();
    let mut loaded = deps
        .config
        .load(Path::new(FEAT), &deps.runtimes)?
        .ok_or("no config")?;
    for service in loaded.config.services.values_mut() {
        service.preferred_port = Some(7090);
    }
    world.config().set(FEAT, loaded);
    world.ports().set_listener(7078, Some(listener()));
    let mut cache = WorktreeCache::default();

    let main = view_in(&deps, MAIN, &mut cache)?;
    let feat = view_in(&deps, FEAT, &mut cache)?;

    assert_eq!(main.warnings.len(), 1);
    assert_eq!(feat.warnings, Vec::<String>::new());
    Ok(())
}

/// The deps of `world` with a counting git and a loader that costs what the real one does.
fn probing_deps(
    world: &World,
) -> (
    timeshare_app::deps::Deps,
    Arc<CountingGit>,
    Arc<GitBackedConfig>,
) {
    let git = CountingGit::new(world.deps().git);
    let config = Arc::new(GitBackedConfig {
        git: Arc::<CountingGit>::clone(&git),
        inner: world.deps().config,
        guards: AtomicUsize::new(0),
    });
    let mut deps = world.deps();
    deps.git = Arc::<CountingGit>::clone(&git);
    deps.config = Arc::<GitBackedConfig>::clone(&config);
    (deps, git, config)
}

const ELSEWHERE: usize = 10;

#[test]
fn sessions_in_the_repos_of_other_projects_cost_no_git() -> TestResult {
    let world = demo(&["web"])?;
    for n in 0..ELSEWHERE {
        let root = format!("/e/repo{n}");
        add_config_in(&world, &root, &root, &format!("other{n}"), true)?;
        put_agent(&world, &format!("s-{n}"), Some(&format!("{root}/src")))?;
    }
    put_agent(&world, "s-here", Some(FEAT))?;
    let (deps, git, _) = probing_deps(&world);
    let mut cache = WorktreeCache::default();

    let v = view_with(&deps, &mut cache)?;

    assert_eq!(all_session_labels(&v), ["s-here"]);
    for n in 0..ELSEWHERE {
        let dir = format!("/e/repo{n}/src");
        assert_eq!(git.checkouts_of(&dir), 0, "{dir}");
        assert_eq!(git.checkouts_of(&format!("/e/repo{n}")), 0, "repo {n}");
    }
    Ok(())
}

#[test]
fn a_negative_answer_is_kept_for_a_minute() -> TestResult {
    let world = demo(&["web"])?;
    for n in 0..ELSEWHERE {
        let root = format!("/e/repo{n}");
        add_config_in(&world, &root, &root, &format!("other{n}"), true)?;
        put_agent(&world, &format!("s-{n}"), Some(&root))?;
    }
    let (deps, _, config) = probing_deps(&world);
    let mut cache = WorktreeCache::default();

    view_with(&deps, &mut cache)?;
    let asked = config.guards.load(Ordering::SeqCst);
    assert_eq!(asked, ELSEWHERE);

    world.clock().advance(Duration::from_secs(30));
    view_with(&deps, &mut cache)?;
    assert_eq!(config.guards.load(Ordering::SeqCst), asked, "after 30 s");

    world.clock().advance(Duration::from_secs(31));
    view_with(&deps, &mut cache)?;
    assert_eq!(
        config.guards.load(Ordering::SeqCst),
        2 * asked,
        "after 61 s"
    );
    Ok(())
}

#[test]
fn a_project_of_the_same_name_in_another_repo_is_decided_by_the_full_load() -> TestResult {
    let world = demo(&["web"])?;
    add_config_in(&world, "/y/clone", "/y/clone", "demo", true)?;
    put_agent(&world, "s-clone", Some("/y/clone"))?;
    put_agent(&world, "s-here", Some(MAIN))?;
    let (deps, git, _) = probing_deps(&world);

    let v = view_with(&deps, &mut WorktreeCache::default())?;

    assert_eq!(all_session_labels(&v), ["s-here"]);
    assert_eq!(git.checkouts_of("/y/clone"), 1);
    Ok(())
}
