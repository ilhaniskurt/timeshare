#![cfg(feature = "testing")]
//! The in-memory fakes behave like the ports they stand in for.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use timeshare_app::config::ProjectConfig;
use timeshare_app::deps::Deps;
use timeshare_app::ports::config::LoadedConfig;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::ids::IdSource;
use timeshare_app::ports::install::Unobserved;
use timeshare_app::ports::process::{ChildHandle, ExitInfo, ResolvedLaunch, SignalError};
use timeshare_app::ports::readiness::ProbeOnce;
use timeshare_app::ports::store::{StoreError, SupervisorRequest};
use timeshare_app::runtime::ReadyCheck;
use timeshare_app::runtime::{ChildStdin, StopSignal};
use timeshare_app::testing::{self, MemStore, TestResult, World};
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::{
    Generation, InstanceId, InstanceKey, ProjectId, ServiceName, SessionId,
};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::process::ProbeResult;
use timeshare_domain::session::{Session, SessionKey};
use timeshare_domain::time::Timestamp;

fn instance(now: Timestamp) -> Instance {
    let key = InstanceKey::new(
        ProjectId("demo-0000abcd".into()),
        ServiceName("web".into()),
        PathBuf::from("/repo"),
        0,
    );
    Instance {
        generation: Generation("gen-1".into()),
        state: InstanceState::Starting,
        ..testing::instance(key, now)
    }
}

fn session(now: Timestamp) -> Session {
    testing::session(SessionKey::Id(SessionId("s-1".into())), now)
}

#[test]
fn world_round_trips_instances_and_sessions() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let now = deps.clock.now();
    let inst = instance(now);
    let sess = session(now);

    deps.store.put_instance(&inst)?;
    deps.store.put_session(&sess)?;

    assert_eq!(deps.store.instance(&inst.id)?, Some(inst.clone()));
    assert_eq!(deps.store.instances()?, vec![inst.clone()]);
    assert_eq!(deps.store.session(&sess.key)?, Some(sess.clone()));
    assert_eq!(deps.store.sessions()?, vec![sess.clone()]);

    deps.store.delete_instance(&inst.id)?;
    deps.store.delete_session(&sess.key)?;
    assert_eq!(deps.store.instance(&inst.id)?, None);
    assert_eq!(deps.store.sessions()?, Vec::<Session>::new());
    Ok(())
}

#[test]
fn fake_clock_sleep_advances_now() {
    let world = World::new();
    let deps = world.deps();
    let before = deps.clock.now();

    deps.clock.sleep(Duration::from_secs(15));
    assert_eq!(deps.clock.now(), before.plus(Duration::from_secs(15)));

    world.clock().advance(Duration::from_secs(5));
    assert_eq!(deps.clock.now(), before.plus(Duration::from_secs(20)));

    world.clock().set(Timestamp(7));
    assert_eq!(deps.clock.now(), Timestamp(7));
}

#[test]
fn fake_child_waits_for_exit_and_signals_need_proof() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let launch = ResolvedLaunch {
        argv: vec!["fake-server".into()],
        cwd: PathBuf::from("/repo"),
        env: BTreeMap::new(),
        stdin: ChildStdin::Null,
    };
    let child = deps.spawner.spawn_child(&launch, &PathBuf::from("/l"))?;
    assert_eq!(child.identity.pid, 1000);
    assert_eq!(world.spawner().launches().len(), 1);

    let waiter = {
        let deps = deps.clone();
        let child = child.clone();
        std::thread::spawn(move || deps.spawner.wait_child(&child))
    };
    let exit = ExitInfo {
        code: Some(0),
        signal: None,
        usage: None,
    };
    world.exit_child(child.identity.pid, exit);
    assert_eq!(waiter.join().map_err(|_| "worker thread panicked")??, exit);
    assert!(deps.signaller.group_empty(child.pgid));
    assert_eq!(
        deps.signaller.terminate_group(&child, StopSignal::Term),
        Err(SignalError::Unproven)
    );
    Ok(())
}

fn project() -> ProjectId {
    ProjectId("demo-0000abcd".into())
}

#[track_caller]
fn spawn(deps: &Deps) -> TestResult<ChildHandle> {
    let launch = ResolvedLaunch {
        argv: vec!["fake-server".into()],
        cwd: PathBuf::from("/repo"),
        env: BTreeMap::new(),
        stdin: ChildStdin::Null,
    };
    Ok(deps.spawner.spawn_child(&launch, &PathBuf::from("/l"))?)
}

#[test]
fn guard_drop_releases() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let p = deps.lock.project(&project())?;
    let ports = deps.lock.ports()?;
    assert!(world.lock().project_held(&project()));
    assert!(world.lock().ports_held());
    drop(ports);
    drop(p);
    assert!(!world.lock().project_held(&project()));
    assert!(!world.lock().ports_held());
    Ok(())
}

#[test]
#[should_panic(expected = "taken again while held")]
fn reentry_panics() {
    let world = World::new();
    let deps = world.deps();
    let Ok(_a) = deps.lock.project(&project()) else {
        return;
    };
    let Ok(_b) = deps.lock.project(&project()) else {
        return;
    };
}

#[test]
#[should_panic(expected = "while the ports lock is held")]
fn ports_then_project_panics() {
    let world = World::new();
    let deps = world.deps();
    let Ok(_ports) = deps.lock.ports() else {
        return;
    };
    let Ok(_p) = deps.lock.project(&project()) else {
        return;
    };
}

#[test]
fn second_thread_blocks_until_release() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let guard = deps.lock.project(&project())?;
    let ports = deps.lock.ports()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let other = deps;
    let waiter = std::thread::spawn(move || -> TestResult {
        let _p = other.lock.project(&project())?;
        let _ports = other.lock.ports()?;
        tx.send(())?;
        Ok(())
    });

    assert!(
        rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "the second thread must wait"
    );
    drop(ports);
    drop(guard);
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|e| format!("the second thread gets the locks after release: {e}"))?;
    waiter.join().map_err(|_| "worker thread panicked")??;
    assert_eq!(world.lock().project_count(&project()), 2);
    assert_eq!(world.lock().ports_count(), 2);
    assert!(!world.lock().project_held(&project()));
    Ok(())
}

#[test]
#[should_panic(expected = "project lock demo-0000abcd taken while the sessions lock is held")]
fn project_lock_while_holding_sessions_panics() {
    let world = World::new();
    let deps = world.deps();
    let Ok(_sessions) = deps.lock.sessions() else {
        return;
    };
    let Ok(_project) = deps.lock.project(&project()) else {
        return;
    };
}

#[test]
#[should_panic(expected = "ports lock taken while the sessions lock is held")]
fn ports_lock_while_holding_sessions_panics() {
    let world = World::new();
    let deps = world.deps();
    let Ok(_sessions) = deps.lock.sessions() else {
        return;
    };
    let Ok(_ports) = deps.lock.ports() else {
        return;
    };
}

#[test]
fn sessions_lock_after_project_lock_is_allowed_and_blocks_other_threads() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let _project = deps.lock.project(&project())?;
    let sessions = deps.lock.sessions()?;
    assert!(world.lock().sessions_held());
    let (tx, rx) = std::sync::mpsc::channel();
    let other = deps;
    let waiter = std::thread::spawn(move || -> TestResult {
        let _s = other.lock.sessions()?;
        tx.send(())?;
        Ok(())
    });
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    drop(sessions);
    rx.recv_timeout(Duration::from_secs(5))?;
    waiter.join().map_err(|_| "worker thread panicked")??;
    assert!(!world.lock().sessions_held());
    Ok(())
}

#[test]
fn lock_counts() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    for _ in 0..2 {
        let _p = deps.lock.project(&project())?;
        let _ports = deps.lock.ports()?;
    }
    assert_eq!(world.lock().project_count(&project()), 2);
    assert_eq!(world.lock().ports_count(), 2);
    assert_eq!(world.lock().project_count(&ProjectId("other".into())), 0);
    Ok(())
}

#[test]
#[should_panic(expected = "put_session without the sessions lock")]
fn require_project_lock_panics_on_unlocked_session_write() {
    let world = World::new();
    let deps = world.deps();
    world.store().require_project_lock(world.lock());
    let now = deps.clock.now();
    {
        let Ok(_s) = deps.lock.sessions() else {
            return;
        };
        if deps.store.put_session(&session(now)).is_err() {
            return;
        }
    }
    assert!(deps.store.put_session(&session(now)).is_ok());
}

#[test]
#[should_panic(expected = "put_request without a project lock")]
fn require_project_lock_covers_requests() {
    let world = World::new();
    let deps = world.deps();
    world.store().require_project_lock(world.lock());
    let request = SupervisorRequest::Stop {
        generation: Generation("gen-1".into()),
        reason: StopReason::Requested,
    };
    assert!(
        deps.store
            .put_request(&InstanceId("i".into()), &request)
            .is_ok()
    );
}

#[test]
fn store_and_events_fail_next_once() {
    let world = World::new();
    let deps = world.deps();
    world
        .store()
        .fail_next(StoreError::Schema { found: 2, ours: 1 });
    assert_eq!(
        deps.store.instances(),
        Err(StoreError::Schema { found: 2, ours: 1 })
    );
    assert_eq!(deps.store.instances(), Ok(Vec::new()));
    world.events().fail_next(StoreError::Io("disk".into()));
    assert_eq!(deps.events.last_seq(), Err(StoreError::Io("disk".into())));
    assert_eq!(deps.events.last_seq(), Ok(0));
}

#[test]
fn terminate_empties_group_and_ends_leader() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let child = spawn(&deps)?;
    deps.signaller.terminate_group(&child, StopSignal::Term)?;
    assert!(deps.signaller.group_empty(child.pgid));
    assert_eq!(deps.identity.probe(&child.identity), ProbeResult::Gone);
    assert_eq!(
        deps.spawner.wait_child(&child)?,
        ExitInfo {
            code: None,
            signal: Some(15),
            usage: None,
        }
    );
    assert!(deps.spawner.wait_child(&child).is_err());
    Ok(())
}

#[test]
fn stubborn_group_survives_terminate_until_kill() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let child = spawn(&deps)?;
    world.processes().set_stubborn(child.pgid);
    deps.signaller.terminate_group(&child, StopSignal::Term)?;
    assert!(!deps.signaller.group_empty(child.pgid));
    assert_eq!(deps.identity.probe(&child.identity), ProbeResult::Same);
    deps.signaller.kill_group(&child)?;
    assert!(deps.signaller.group_empty(child.pgid));
    assert_eq!(deps.spawner.wait_child(&child)?.signal, Some(9));
    assert_eq!(world.processes().terminated(), vec![child.pgid]);
    assert_eq!(world.processes().killed(), vec![child.pgid]);
    Ok(())
}

#[test]
fn readiness_repeats_last_value() {
    let world = World::new();
    let deps = world.deps();
    world
        .readiness()
        .script(20000, vec![ProbeOnce::Nothing, ProbeOnce::Answered]);
    let probe = || deps.readiness.probe(20000, "http", &ReadyCheck::Tcp);
    assert_eq!(probe(), ProbeOnce::Nothing);
    assert_eq!(probe(), ProbeOnce::Answered);
    assert_eq!(probe(), ProbeOnce::Answered);
    assert_eq!(
        deps.readiness.probe(20001, "http", &ReadyCheck::Tcp),
        ProbeOnce::Nothing
    );
}

#[test]
fn config_and_git_use_longest_prefix() -> TestResult {
    let world = World::new();
    let deps = world.deps();
    let checkout = |root: &str| CheckoutInfo {
        root: PathBuf::from(root),
        common_dir: None,
        is_primary: true,
        branch: None,
        head: None,
        dirty: false,
    };
    let loaded = |name: &str, root: &str| LoadedConfig {
        config: ProjectConfig {
            name: name.into(),
            root: PathBuf::from(root),
            capabilities: BTreeMap::new(),
            services: BTreeMap::new(),
            profiles: BTreeMap::new(),
            variants: BTreeMap::new(),
        },
        checkout: checkout(root),
    };
    world.config().set("/repo", loaded("outer", "/repo"));
    world
        .config()
        .set("/repo/inner", loaded("inner", "/repo/inner"));
    world.git().set("/repo", checkout("/repo"));
    world.git().set("/repo/inner", checkout("/repo/inner"));

    let cwd = PathBuf::from("/repo/inner/src");
    let found = deps
        .config
        .load(&cwd, &deps.runtimes)?
        .ok_or("no config for the checkout")?;
    assert_eq!(found.config.name, "inner");
    assert_eq!(deps.git.checkout(&cwd)?.root, PathBuf::from("/repo/inner"));
    let other = PathBuf::from("/elsewhere");
    assert_eq!(deps.config.load(&other, &deps.runtimes)?, None);
    assert!(deps.git.checkout(&other).is_err());
    Ok(())
}

#[test]
fn mem_dev_runs_keep_the_dev_run_store_contract() -> TestResult {
    testing::dev_run_store_contract(&testing::MemDevRuns::default())
}

#[test]
fn parts_of_a_missing_log_are_empty() -> TestResult {
    testing::log_parts_of_a_missing_log_are_empty(World::new().logs())
}

#[test]
fn rotated_part_is_readable_after_rotation() -> TestResult {
    let world = World::new();
    testing::log_rotated_part_is_readable_after_rotation(world.logs(), &|id| {
        world.logs().rotate(id);
        Ok(())
    })
}

#[test]
fn read_part_caps_at_one_mib() -> TestResult {
    testing::log_read_part_caps_at_one_mib(World::new().logs())
}

#[test]
fn fake_ids_count_each_kind_on_its_own() {
    let ids = testing::FakeIds::default();
    assert_eq!(ids.generation(), Generation("gen-1".into()));
    assert_eq!(ids.dev_run(), DevRunId("run-1".into()));
    assert_eq!(ids.dev_run(), DevRunId("run-2".into()));
    assert_eq!(ids.generation(), Generation("gen-2".into()));
}

#[test]
fn mem_store_keeps_the_state_store_contract() -> TestResult {
    testing::state_store_contract(&MemStore::default())?;
    Ok(())
}

#[test]
fn fake_log_delete_keeps_a_log_written_after_listing() -> TestResult {
    let world = World::new();
    let id = InstanceId("web".into());
    world.logs().set_mtime(&id, Timestamp(100));
    let listed = world.deps().logs.list()?;
    assert_eq!(listed, vec![(id.clone(), Timestamp(100))]);

    world.logs().set_mtime(&id, Timestamp(200));
    world.deps().logs.delete(&id, Timestamp(100))?;
    assert!(world.logs().exists(&id));

    world.deps().logs.delete(&id, Timestamp(200))?;
    assert!(!world.logs().exists(&id));
    Ok(())
}

#[test]
fn install_world_records_updates_and_harness_calls() -> TestResult {
    use timeshare_app::ports::install::InstallError;
    use timeshare_app::testing::{HarnessCall, install_world};
    use timeshare_domain::install::{BinaryStep, InstallSource, MarketplaceSource, PluginStep};

    let world = install_world();
    let source = InstallSource::LocalPath {
        checkout: "/repo".into(),
    };
    world.add_probe("local", Ok(Some(source.clone())));
    let deps = world.deps();

    let exe = deps.exe.path()?;
    assert_eq!(deps.probes[0].probe(&exe, &deps.paths), Ok(Some(source)));

    let step = BinaryStep::Release;
    assert!(deps.updaters[0].handles(&step));
    assert!(!deps.updaters[0].handles(&BinaryStep::Skip));
    assert_eq!(
        deps.updaters[0].new_state_schema(&step, &Unobserved),
        Ok(None)
    );
    assert_eq!(
        deps.updaters[0].update(&step, &Unobserved)?.version,
        "0.2.0"
    );
    assert_eq!(world.updater().steps(), vec![step]);

    let harness = deps.harnesses.get("claude").ok_or("no claude harness")?;
    assert_eq!(deps.harnesses.names(), vec!["claude"]);
    assert!(deps.harnesses.get("codex").is_none());
    let m = MarketplaceSource::Directory("/repo".into());
    harness.install(&m, &Unobserved)?;
    world
        .harness()
        .set_failure(Some(InstallError::Io("boom".into())));
    assert_eq!(
        harness.update(&m, &PluginStep::Reinstall, &Unobserved),
        Err(InstallError::Io("boom".into()))
    );
    assert_eq!(
        world.harness().calls(),
        vec![
            HarnessCall::Install(m.clone()),
            HarnessCall::Update(m, PluginStep::Reinstall)
        ]
    );
    Ok(())
}
