#![cfg(feature = "testing")]
//! `sweep`: released sessions, dead supervisors, orphan groups, old logs.

mod common;

use common::{MAIN, WT, hold, identity, project, running, stored_opt, svc, world};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::process::ExitInfo;
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{self, FAKE_BOOT, TestResult, World};
use timeshare_app::usecases::claims_view::reap_dead_supervisors;
use timeshare_app::usecases::sweep::{SweepReport, sweep};
use timeshare_domain::claim::Claim;
use timeshare_domain::dev_run::{DevRunEnd, DevRunId, DevRunRecord};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;

const MIN: Duration = Duration::from_secs(60);

/// Deps that check the lock discipline: writes need the project or the sessions lock.
fn deps(world: &World) -> Deps {
    world.store().require_project_lock(world.lock());
    world.deps()
}

#[track_caller]
fn web(world: &World, pid: u32) -> TestResult<Instance> {
    running(world, "web", MAIN, pid)
}

fn anchored(pid: u32, activity: Activity) -> Session {
    let anchor = ProcessIdentity {
        pid,
        start_ticks: 1,
        boot_id: FAKE_BOOT.into(),
    };
    let key = SessionKey::Anchor {
        pid,
        start_ticks: 1,
        boot_id: FAKE_BOOT.into(),
    };
    Session {
        anchor: Some(anchor),
        activity,
        ..testing::session(key, Timestamp(0))
    }
}

/// Stores `session` and gives it a claim on `inst`.
#[track_caller]
fn claim(world: &World, inst: &mut Instance, session: &Session) -> TestResult {
    world.store().put_session(session)?;
    inst.holders.push(Claim {
        session: session.key.clone(),
        since: Timestamp(0),
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

fn signals(world: &World) -> (Vec<u32>, Vec<u32>) {
    (world.processes().terminated(), world.processes().killed())
}

/// The supervisor of `inst` died and its child leader ended, but other members of the
/// child's group live on.
#[track_caller]
fn orphan(world: &World, pid: u32) -> TestResult<Instance> {
    let inst = web(world, pid)?;
    world.processes().keep_group(pid + 1);
    world.processes().kill(pid);
    world.processes().exit_child(
        pid + 1,
        ExitInfo {
            code: None,
            signal: None,
            usage: None,
        },
    );
    Ok(inst)
}

#[test]
fn sweep_releases_dead_anchor_sessions() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = web(&world, 100)?;
    hold(&world, &mut inst, "live", HolderKind::Agent)?;
    let now = world.deps().clock.now();

    // The anchor processes of `dead` and `lone` are not in the process table.
    let dead = anchored(900, Activity::Active { since: now });
    claim(&world, &mut inst, &dead)?;
    let idle = Activity::Idle {
        since: Timestamp(now.0 - u64::try_from((60 * MIN).as_millis())?),
    };
    let parked = anchored(901, idle);
    world
        .processes()
        .add_live(parked.anchor.clone().ok_or("no anchor")?);
    claim(&world, &mut inst, &parked)?;
    let lone = anchored(902, Activity::Active { since: now });
    world.store().put_session(&lone)?;

    let report = sweep(&deps(&world))?;

    assert_eq!(report.released_sessions, 2);
    let keys: Vec<SessionKey> = world
        .store()
        .sessions()?
        .into_iter()
        .map(|s| s.key)
        .collect();
    assert!(!keys.contains(&dead.key) && !keys.contains(&lone.key));
    assert!(keys.contains(&parked.key), "a parked session stays");
    let after = stored_opt(&world, &inst)?.ok_or("the instance is not stored")?;
    let held: Vec<&SessionKey> = after.holders.iter().map(|c| &c.session).collect();
    assert_eq!(held.len(), 2);
    assert!(held.contains(&&parked.key) && !held.contains(&&dead.key));
    assert_eq!(after.state, InstanceState::Ready, "claims never stop it");
    assert_eq!(signals(&world), (vec![], vec![]));
    let left: Vec<_> = world
        .events()
        .all()
        .into_iter()
        .filter(|e| e.kind == EventKind::HolderLeft)
        .collect();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].instance, inst.id);
    assert_eq!(left[0].actor.as_ref().map(|(k, _)| k), Some(&dead.key));
    Ok(())
}

#[test]
fn sweep_removes_claims_of_missing_sessions() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = web(&world, 100)?;
    let ghost = anchored(
        900,
        Activity::Active {
            since: Timestamp(0),
        },
    );
    claim(&world, &mut inst, &ghost)?;
    world.store().delete_session(&ghost.key)?;

    let report = sweep(&deps(&world))?;

    assert_eq!(report.released_sessions, 0);
    assert_eq!(
        stored_opt(&world, &inst)?
            .ok_or("the instance is not stored")?
            .holders,
        Vec::<Claim>::new()
    );
    Ok(())
}

#[test]
fn sweep_reaps_dead_supervisor_kills_proven_child() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = web(&world, 100)?;
    world.processes().kill(100);

    let report = sweep(&deps(&world))?;

    assert_eq!(report.reaped, vec![inst.id.clone()]);
    assert_eq!(report.killed_orphans, vec![inst.id.clone()]);
    assert_eq!(signals(&world), (vec![], vec![101]));
    assert!(stored_opt(&world, &inst)?.is_none());
    let stopped = world.events().all().into_iter().any(|e| {
        e.kind
            == EventKind::Stopped {
                reason: StopReason::Swept,
            }
    });
    assert!(stopped);
    Ok(())
}

#[test]
fn sweep_leaves_instances_with_a_live_supervisor() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = web(&world, 100)?;

    let report = sweep(&deps(&world))?;

    assert_eq!(report.reaped, Vec::<InstanceId>::new());
    assert!(stored_opt(&world, &inst)?.is_some());
    assert_eq!(signals(&world), (vec![], vec![]));
    Ok(())
}

#[test]
fn sweep_never_signals_unproven_child() -> TestResult {
    type Break = fn(&World);
    let variants: [(&str, Break); 3] = [
        ("different", |w| {
            w.processes().add_live(ProcessIdentity {
                pid: 101,
                start_ticks: 2,
                boot_id: FAKE_BOOT.into(),
            });
        }),
        ("unreadable", |w| w.processes().set_unreadable(101)),
        ("gone", |w| w.processes().kill(101)),
    ];
    for (name, unprove) in variants {
        let world = world(&[svc("web")], &[]);
        let inst = web(&world, 100)?;
        world.processes().kill(100);
        unprove(&world);

        // The group still has members: the record stays and nothing is signalled.
        let report = sweep(&deps(&world))?;
        assert!(report.reaped.is_empty(), "{name}");
        assert!(stored_opt(&world, &inst)?.is_some(), "{name}");
        assert_eq!(signals(&world), (vec![], vec![]), "{name}");

        // The group is empty: the record goes, still without a signal.
        world.processes().empty_group(101);
        let report = sweep(&deps(&world))?;
        assert_eq!(report.reaped, vec![inst.id], "{name}");
        assert!(report.killed_orphans.is_empty(), "{name}");
        assert_eq!(signals(&world), (vec![], vec![]), "{name}");
    }
    Ok(())
}

#[test]
fn sweep_reaps_record_of_supervisor_that_died_at_boot() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let mut bare = web(&world, 100)?;
    bare.state = InstanceState::Starting;
    bare.supervisor = None;
    bare.child = None;
    bare.child_pgid = None;
    world.store().put_instance(&bare)?;
    // A launched child that is still the one on record is stopped.
    let mut launched = running(&world, "api", MAIN, 200)?;
    launched.state = InstanceState::Starting;
    launched.supervisor = None;
    world.store().put_instance(&launched)?;
    // Within the grace, `up` or the new supervisor may still record the supervisor.
    world.clock().advance(Duration::from_secs(9));
    let report = sweep(&deps(&world))?;
    assert!(report.reaped.is_empty() && report.killed_orphans.is_empty());

    world.clock().advance(Duration::from_secs(1));
    let report = sweep(&deps(&world))?;

    assert_eq!(report.reaped.len(), 2);
    assert_eq!(report.killed_orphans, vec![launched.id.clone()]);
    assert_eq!(signals(&world), (vec![], vec![201]));
    assert!(stored_opt(&world, &bare)?.is_none() && stored_opt(&world, &launched)?.is_none());
    Ok(())
}

#[test]
fn sweep_reaps_every_project_one_at_a_time() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let one = web(&world, 100)?;
    let mut other = running(&world, "web", WT, 200)?;
    world.store().delete_instance(&other.id)?;
    let elsewhere = ProjectId("other-00000001".into());
    other.key.project = elsewhere.clone();
    other.id = other.key.id();
    world.store().put_instance(&other)?;
    world.processes().kill(100);
    world.processes().kill(200);

    let report = sweep(&deps(&world))?;

    assert_eq!(report.reaped.len(), 2);
    assert!(stored_opt(&world, &one)?.is_none());
    assert_eq!(world.lock().project_count(&project()), 1);
    assert_eq!(world.lock().project_count(&elsewhere), 1);
    Ok(())
}

#[test]
fn sweep_goes_on_when_the_record_of_an_older_schema_cannot_be_rewritten() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = web(&world, 100)?;
    let ghost = anchored(
        900,
        Activity::Active {
            since: Timestamp(0),
        },
    );
    claim(&world, &mut inst, &ghost)?;
    world.store().delete_session(&ghost.key)?;
    // An older timeshare may still run the instance: the store refuses to rewrite it.
    world
        .store()
        .fail_next_put_instance(StoreError::Schema { found: 1, ours: 2 });

    let report = sweep(&deps(&world))?;

    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains(&inst.id.0),
        "{:?}",
        report.warnings
    );
    let kept = stored_opt(&world, &inst)?.ok_or("the instance is not stored")?;
    assert_eq!(kept.holders, inst.holders, "the record is as it was");
    Ok(())
}

#[test]
fn sweep_goes_on_when_the_stamp_of_an_older_schema_orphan_cannot_be_written() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = orphan(&world, 100)?;
    world
        .store()
        .fail_next_put_instance(StoreError::Schema { found: 1, ours: 2 });

    let report = sweep(&deps(&world))?;

    assert_eq!(report.reaped, Vec::<InstanceId>::new());
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains(&inst.id.0),
        "{:?}",
        report.warnings
    );
    let kept = stored_opt(&world, &inst)?.ok_or("the record stays")?;
    assert_eq!(kept.orphan_since, None);
    Ok(())
}

#[test]
fn a_failing_write_that_is_no_schema_refusal_still_ends_the_sweep() -> TestResult {
    let world = world(&[svc("web")], &[]);
    orphan(&world, 100)?;
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    assert!(sweep(&deps(&world)).is_err());
    Ok(())
}

#[test]
fn pending_reap_kept_while_group_not_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = orphan(&world, 100)?;
    let deps = deps(&world);
    let first = deps.clock.now();

    let report = sweep(&deps)?;

    assert!(report.reaped.is_empty() && report.warnings.is_empty());
    let kept = stored_opt(&world, &inst)?.ok_or("the record stays")?;
    assert_eq!(kept.orphan_since, Some(first));
    assert_eq!(signals(&world), (vec![], vec![]), "identity is unproven");

    world.clock().advance(5 * MIN);
    let _lock = deps.lock.project(&project())?;
    let reaped = reap_dead_supervisors(&deps, &project())?;
    assert_eq!(reaped.pending, vec![inst.id.clone()]);
    assert_eq!(reaped.removed, Vec::<InstanceId>::new());
    let kept = stored_opt(&world, &inst)?.ok_or("the instance is not stored")?;
    assert_eq!(kept.orphan_since, Some(first), "the first pass sets it");
    assert_eq!(signals(&world), (vec![], vec![]));
    Ok(())
}

#[test]
fn pending_reap_writes_only_the_first_stamp() -> TestResult {
    let world = world(&[svc("web")], &[]);
    orphan(&world, 100)?;
    let deps = deps(&world);
    let writes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&writes);
    world.store().on_put_instance(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));

    for _ in 0..3 {
        sweep(&deps)?;
        world.clock().advance(MIN);
    }

    assert_eq!(writes.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn pending_reap_removed_once_group_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = orphan(&world, 100)?;
    let deps = deps(&world);
    sweep(&deps)?;
    assert!(stored_opt(&world, &inst)?.is_some());

    world.processes().empty_group(101);
    world.clock().advance(MIN);
    let report = sweep(&deps)?;

    assert_eq!(report.reaped, vec![inst.id.clone()]);
    assert!(report.warnings.is_empty(), "the group ended by itself");
    assert!(stored_opt(&world, &inst)?.is_none());
    Ok(())
}

#[test]
fn pending_reap_stays_past_10_min_while_group_not_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = orphan(&world, 100)?;
    let deps = deps(&world);
    sweep(&deps)?;

    world.clock().advance(60 * MIN);
    let report = sweep(&deps)?;

    assert!(
        report.reaped.is_empty(),
        "never removed while the group has members"
    );
    let kept = stored_opt(&world, &inst)?.ok_or("the record stays findable")?;
    assert!(kept.orphan_since.is_some());
    assert_eq!(signals(&world), (vec![], vec![]), "never signalled");

    world.processes().empty_group(101);
    let report = sweep(&deps)?;
    assert_eq!(report.reaped, vec![inst.id.clone()]);
    assert!(stored_opt(&world, &inst)?.is_none());
    Ok(())
}

#[test]
fn killed_child_with_members_left_stays_pending() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = web(&world, 100)?;
    world.processes().keep_group(101);
    world.processes().kill(100);
    let deps = deps(&world);

    let report = sweep(&deps)?;

    assert_eq!(report.reaped, Vec::<InstanceId>::new());
    assert_eq!(report.killed_orphans, vec![inst.id.clone()]);
    let kept = stored_opt(&world, &inst)?.ok_or("the instance is not stored")?;
    assert_eq!(kept.orphan_since, Some(deps.clock.now()));

    world.clock().advance(11 * MIN);
    let report = sweep(&deps)?;
    assert_eq!(report.reaped, Vec::<InstanceId>::new());
    assert!(stored_opt(&world, &inst)?.is_some());
    assert_eq!(
        signals(&world),
        (vec![], vec![101]),
        "killed once, on the proven child"
    );
    Ok(())
}

#[test]
fn sweep_deletes_old_logs() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = web(&world, 100)?;
    let now = world.deps().clock.now();
    let day_ms = u64::try_from((24 * 60 * MIN).as_millis())?;
    let days = |n: u64| Timestamp(now.0 - n * day_ms);
    let id = |s: &str| InstanceId(s.into());
    world.logs().set_mtime(&id("old-gone"), days(8));
    world.logs().set_mtime(&id("old-gone-too"), days(30));
    world.logs().set_mtime(&inst.id, days(8));
    world.logs().set_mtime(&id("recent"), days(1));

    let report = sweep(&deps(&world))?;

    assert_eq!(report.deleted_files, 2);
    assert!(!world.logs().exists(&id("old-gone")));
    assert!(!world.logs().exists(&id("old-gone-too")));
    assert!(world.logs().exists(&inst.id), "an instance still has it");
    assert!(world.logs().exists(&id("recent")));
    Ok(())
}

#[test]
fn sweep_purges_expired_bad_ports() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let now = world.deps().clock.now();
    world.store().add_bad_port(20001, Timestamp(now.0 - 1))?;
    world.store().add_bad_port(20002, Timestamp(now.0 + 1000))?;
    // From here, bad-port writes panic without the ports lock.
    world.store().require_project_lock(world.lock());

    sweep(&deps(&world))?;

    assert_eq!(world.store().bad_port_marks(), 1);
    assert!(world.store().bad_ports(now)?.contains(&20002));
    Ok(())
}

#[test]
fn sweep_on_an_empty_store_does_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let report = sweep(&deps(&world))?;
    assert_eq!(report, SweepReport::default());
    Ok(())
}

const HOUR: Duration = Duration::from_hours(1);
const JUST_BEFORE_HOUR: Duration = Duration::from_secs(3599);

fn dev_run(world: &World, id: &str) -> DevRunRecord {
    testing::dev_run(id, &project().0, world.deps().clock.now())
}

#[track_caller]
fn put_run(world: &World, run: &DevRunRecord) -> TestResult {
    world.dev_runs().put(run)?;
    world.dev_runs().request_cancel(&run.project, &run.id)?;
    Ok(())
}

fn exists(world: &World, run: &DevRunRecord) -> TestResult<bool> {
    let record = world.dev_runs().get(&run.project, &run.id)?.is_some();
    let mark = world.dev_runs().cancel_requested(&run.project, &run.id)?;
    assert_eq!(record, mark, "the record and its cancel mark go together");
    Ok(record)
}

#[test]
fn sweep_deletes_runs_an_hour_after_the_end() -> TestResult {
    let world = world(&[], &[]);
    let ended = world.deps().clock.now();
    // The starter is still live and the run is old: only the end counts.
    world.processes().add_live(identity(500));
    let run = DevRunRecord {
        starter: Some(identity(500)),
        created_at: Timestamp(0),
        end: Some((ended, DevRunEnd::Succeeded)),
        ..dev_run(&world, "done")
    };
    put_run(&world, &run)?;

    world.clock().advance(JUST_BEFORE_HOUR);
    assert_eq!(sweep(&deps(&world))?.deleted_dev_runs, 0);
    assert!(exists(&world, &run)?);

    world.clock().advance(Duration::from_secs(1));
    assert_eq!(sweep(&deps(&world))?.deleted_dev_runs, 1);
    assert!(!exists(&world, &run)?);
    Ok(())
}

#[test]
fn sweep_deletes_dead_unfinished_runs_after_an_hour() -> TestResult {
    let world = world(&[], &[]);
    let gone = DevRunRecord {
        starter: Some(identity(500)),
        ..dev_run(&world, "gone")
    };
    let other = DevRunRecord {
        starter: Some(identity(501)),
        ..dev_run(&world, "other")
    };
    let nobody = dev_run(&world, "nobody");
    let unreadable = DevRunRecord {
        starter: Some(identity(502)),
        ..dev_run(&world, "unreadable")
    };
    world.processes().add_live(testing_identity(501, 2));
    world.processes().add_live(identity(502));
    world.processes().set_unreadable(502);
    let all = [&gone, &other, &nobody, &unreadable];
    for run in all {
        put_run(&world, run)?;
    }

    world.clock().advance(JUST_BEFORE_HOUR);
    assert_eq!(sweep(&deps(&world))?.deleted_dev_runs, 0);
    for run in all {
        assert!(exists(&world, run)?, "{}", run.id.0);
    }

    world.clock().advance(Duration::from_secs(1));
    assert_eq!(sweep(&deps(&world))?.deleted_dev_runs, 3);
    for run in [&gone, &other, &nobody] {
        assert!(!exists(&world, run)?, "{}", run.id.0);
    }
    assert!(
        exists(&world, &unreadable)?,
        "an unreadable probe proves nothing"
    );
    Ok(())
}

fn testing_identity(pid: u32, start_ticks: u64) -> ProcessIdentity {
    ProcessIdentity {
        start_ticks,
        ..identity(pid)
    }
}

#[test]
fn sweep_keeps_a_running_one() -> TestResult {
    let world = world(&[], &[]);
    let running = DevRunRecord {
        starter: Some(identity(500)),
        ..dev_run(&world, "running")
    };
    world.processes().add_live(identity(500));
    put_run(&world, &running)?;

    world.clock().advance(24 * HOUR);
    let report = sweep(&deps(&world))?;

    assert_eq!(report.deleted_dev_runs, 0);
    assert!(exists(&world, &running)?);
    Ok(())
}

#[test]
fn sweep_handles_a_project_without_instances() -> TestResult {
    let world = world(&[], &[]);
    assert_eq!(world.deps().store.instances()?.len(), 0);
    let run = DevRunRecord {
        end: Some((world.deps().clock.now(), DevRunEnd::Cancelled)),
        ..dev_run(&world, "lonely")
    };
    put_run(&world, &run)?;
    world.clock().advance(HOUR);

    let report = sweep(&deps(&world))?;

    assert_eq!(report.deleted_dev_runs, 1);
    assert!(!exists(&world, &run)?);
    assert_eq!(world.lock().project_count(&project()), 0, "no lock needed");
    let missing = DevRunId("none".into());
    assert!(world.dev_runs().get(&project(), &missing)?.is_none());
    Ok(())
}

/// Three finished runs that are long past due.
#[track_caller]
fn due_runs(world: &World) -> TestResult<[DevRunRecord; 3]> {
    let ended = world.deps().clock.now();
    let runs = ["a", "b", "c"].map(|id| DevRunRecord {
        end: Some((ended, DevRunEnd::Succeeded)),
        ..dev_run(world, id)
    });
    for run in &runs {
        put_run(world, run)?;
    }
    world.clock().advance(HOUR);
    Ok(runs)
}

/// An expired and an unexpired bad port, and the lock check that makes a purge without the
/// ports lock panic.
fn bad_ports(world: &World) -> TestResult {
    let now = world.deps().clock.now();
    world.store().add_bad_port(20001, Timestamp(now.0 - 1))?;
    world.store().add_bad_port(20002, Timestamp(now.0 + 1000))?;
    world.store().require_project_lock(world.lock());
    Ok(())
}

#[test]
fn sweep_reports_a_failing_dev_run_list_and_goes_on() -> TestResult {
    let world = world(&[], &[]);
    let runs = due_runs(&world)?;
    bad_ports(&world)?;
    world
        .dev_runs()
        .fail_next(StoreError::Io("dev-runs: denied".into()));

    let report = sweep(&deps(&world))?;

    assert_eq!(report.deleted_dev_runs, 0);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains("dev-runs: denied"),
        "{:?}",
        report.warnings
    );
    assert_eq!(world.store().bad_port_marks(), 1, "the purge still ran");
    assert!(exists(&world, &runs[0])?, "nothing was lost");
    Ok(())
}

#[test]
fn sweep_goes_on_after_a_failing_dev_run_delete() -> TestResult {
    let world = world(&[], &[]);
    let [first, middle, last] = due_runs(&world)?;
    bad_ports(&world)?;
    let denied = StoreError::Io("denied".into());
    world.dev_runs().fail_delete_of(&middle.id, denied);

    let report = sweep(&deps(&world))?;

    assert_eq!(report.deleted_dev_runs, 2);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains(&middle.id.0),
        "{:?}",
        report.warnings
    );
    assert!(!exists(&world, &first)?);
    assert!(exists(&world, &middle)?);
    assert!(
        !exists(&world, &last)?,
        "the run after the failure goes too"
    );
    assert_eq!(world.store().bad_port_marks(), 1, "the purge still ran");
    Ok(())
}

#[test]
fn sweep_goes_on_after_a_dev_run_that_cannot_be_read_again() -> TestResult {
    let world = world(&[], &[]);
    let [first, middle, last] = due_runs(&world)?;
    world
        .dev_runs()
        .fail_get_of(&middle.id, StoreError::Io("unreadable".into()));

    let report = sweep(&deps(&world))?;

    assert_eq!(report.deleted_dev_runs, 2);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(!exists(&world, &first)? && !exists(&world, &last)?);
    let left: Vec<DevRunId> = world
        .dev_runs()
        .list_all()?
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(left, vec![middle.id]);
    Ok(())
}

#[test]
fn sweep_deletes_a_dev_run_only_if_it_is_still_due_when_it_reads_it_again() -> TestResult {
    let world = world(&[], &[]);
    let stale = DevRunRecord {
        starter: Some(identity(500)),
        ..dev_run(&world, "revived")
    };
    put_run(&world, &stale)?;
    world.clock().advance(HOUR);
    // After the sweep listed it, its starter is a live process again.
    let live = DevRunRecord {
        starter: Some(identity(600)),
        ..stale.clone()
    };
    world.processes().add_live(identity(600));
    let store = Arc::clone(&world.deps().dev_runs);
    let log = testing::CallbackLog::default();
    let hooked = log.clone();
    let hook = Box::new(move || hooked.record(|| Ok(store.put(&live)?)));
    world.dev_runs().on_next_list_all(hook);

    let report = sweep(&deps(&world))?;

    log.check()?;
    assert_eq!(report.deleted_dev_runs, 0);
    assert!(exists(&world, &stale)?);
    Ok(())
}
