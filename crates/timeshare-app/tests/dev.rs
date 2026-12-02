#![cfg(feature = "testing")]
//! `dev down`, and the follower of a log.

mod common;

use common::{
    MAIN, WT, as_human, hold, human_claims, human_key, identity, name, project, running,
    running_variant, svc, wait_for_lock_waiters, with_profile, world,
};
use std::path::{Path, PathBuf};
use timeshare_app::error::AppError;
use timeshare_app::ports::process::SignalError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, StoreError, SupervisorRequest};
use timeshare_app::testing::{self, TestResult, World, expect_err};
use timeshare_app::usecases::dev::{DownReport, TailLog, dev_down};
use timeshare_app::usecases::dev_run::begin_dev_run;
use timeshare_domain::claim::Claim;
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{InstanceId, ServiceName, SessionId};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;

fn down(world: &World, profile: Option<&str>, all: bool) -> Result<Vec<InstanceId>, AppError> {
    let report = dev_down(&world.deps(), Path::new(MAIN), profile, all)?;
    assert_eq!(report.warnings, Vec::<String>::new());
    Ok(stopped_ids(&report))
}

fn stopped_ids(report: &DownReport) -> Vec<InstanceId> {
    report.stopped.iter().map(|t| t.instance.clone()).collect()
}

#[test]
fn dev_down_refused_in_agent_session_exit_16() -> TestResult {
    let world = world(&[svc("web")], &[]);
    world.sessions().set_agent_session_detected(true);

    let err = expect_err(dev_down(&world.deps(), Path::new(MAIN), None, false))?;
    assert_eq!(err, AppError::AgentSession { instead: "leave" });
    assert_eq!(err.exit_code(), 16);
    Ok(())
}

#[test]
fn dev_down_refused_for_an_agent_caller() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // The default caller is an agent whose environment the fake does not flag.
    assert_eq!(
        expect_err(dev_down(&world.deps(), Path::new(MAIN), None, false))?,
        AppError::AgentSession { instead: "leave" }
    );
    Ok(())
}

#[test]
fn dev_down_refused_before_touching_store() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    world.sessions().set_agent_session_detected(true);
    world.store().fail_next(StoreError::Io("boom".into()));

    assert_eq!(
        expect_err(dev_down(&world.deps(), Path::new(MAIN), None, true))?,
        AppError::AgentSession { instead: "leave" }
    );

    // The failure is still queued: nothing read the store.
    assert!(world.store().instances().is_err());
    Ok(())
}

#[test]
fn tail_follows_from_the_end() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let id = running(&world, "web", MAIN, 1000)?.id;
    for line in ["one", "two", "three"] {
        world.logs().append(&id, line);
    }
    let deps = world.deps();

    let mut tail = TailLog::from_end(&deps, &id)?;
    assert_eq!(tail.poll(&deps)?, b"");

    world.logs().append(&id, "four");
    world.logs().append(&id, "\u{1b}[32mfive\u{1b}[0m");
    assert_eq!(tail.poll(&deps)?, b"four\n\x1b[32mfive\x1b[0m\n");
    assert_eq!(tail.poll(&deps)?, b"");
    Ok(())
}

#[test]
fn tail_of_an_empty_log_is_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let id = running(&world, "web", MAIN, 1000)?.id;
    let mut tail = TailLog::from_end(&world.deps(), &id)?;
    assert_eq!(tail.poll(&world.deps())?, Vec::<u8>::new());
    Ok(())
}

#[test]
fn tail_poll_after_rotation_restarts() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let id = running(&world, "web", MAIN, 1000)?.id;
    for line in ["aaaa", "bbbb", "cccc"] {
        world.logs().append(&id, line);
    }
    let deps = world.deps();
    let mut tail = TailLog::from_end(&deps, &id)?;

    world.logs().rotate(&id);
    world.logs().append(&id, "new");

    assert_eq!(tail.poll(&deps)?, b"new\n");
    world.logs().append(&id, "more");
    assert_eq!(tail.poll(&deps)?, b"more\n");
    Ok(())
}

#[test]
fn dev_down_stops_unheld_at_once_reports_kept() -> TestResult {
    let world = world(&[svc("web"), svc("api"), svc("docs")], &[]);
    with_profile(&world, "front", &["web", "api"], Mode::Here)?;
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    human_claims(&world, &mut api)?;
    hold(&world, &mut api, "sess-agent", HolderKind::Agent)?;
    // Not in the profile: the human claim stays.
    let mut docs = running(&world, "docs", MAIN, 1020)?;
    human_claims(&world, &mut docs)?;
    world.store().require_project_lock(world.lock());

    let report = dev_down(&world.deps(), Path::new(MAIN), Some("front"), false)?;

    assert_eq!(stopped_ids(&report), vec![web.id.clone()]);
    assert_eq!(report.warnings, Vec::<String>::new());
    let stopping = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    assert_eq!(world.stored(&web.id)?.state, stopping);
    assert_eq!(
        world.store().pending_request(&web.id),
        Some(SupervisorRequest::Stop {
            generation: web.generation.clone(),
            reason: StopReason::Requested,
        })
    );
    assert_eq!(
        world.processes().notified(),
        vec![web.supervisor.clone().ok_or("no supervisor")?]
    );

    assert_eq!(report.kept.len(), 1);
    let (kept, lines) = &report.kept[0];
    assert_eq!((&kept.instance, &kept.service), (&api.id, &api.key.service));
    assert_eq!(report.stopped[0].service, web.key.service);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].session_id, "sess-agent");
    assert_eq!(world.stored(&api.id)?.state, InstanceState::Ready);
    assert!(world.store().pending_request(&api.id).is_none());

    let left = |id: &InstanceId| {
        world
            .events()
            .all()
            .into_iter()
            .filter(|e| &e.instance == id && e.kind == EventKind::HolderLeft)
            .count()
    };
    assert_eq!((left(&web.id), left(&api.id), left(&docs.id)), (1, 1, 0));
    assert_eq!(world.stored(&docs.id)?.holders.len(), 1);
    Ok(())
}

#[test]
fn dev_down_all_ends_every_human_claim_in_project() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let mut api = running(&world, "api", WT, 1010)?;
    human_claims(&world, &mut api)?;

    let mut stopped = down(&world, None, true)?;
    stopped.sort();

    let mut expected = vec![web.id.clone(), api.id.clone()];
    expected.sort();
    assert_eq!(stopped, expected);
    for id in [&web.id, &api.id] {
        assert!(matches!(
            world.stored(id)?.state,
            InstanceState::Stopping { .. }
        ));
    }
    Ok(())
}

#[test]
fn dev_down_keeps_agent_claims() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    hold(&world, &mut web, "sess-agent", HolderKind::Agent)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;

    assert_eq!(stopped_ids(&report), Vec::<InstanceId>::new());
    assert_eq!(report.kept.len(), 1);
    let inst = world.stored(&web.id)?;
    assert_eq!(inst.state, InstanceState::Ready);
    let holders: Vec<_> = inst.holders.iter().map(|c| c.session.clone()).collect();
    assert_eq!(
        holders,
        vec![SessionKey::Id(SessionId("sess-agent".into()))]
    );
    // The agent's session is untouched.
    let agent = world
        .store()
        .session(&SessionKey::Id(SessionId("sess-agent".into())))?
        .ok_or("no stored session")?;
    assert_eq!(agent.kind, HolderKind::Agent);
    Ok(())
}

#[test]
fn dev_down_without_claims_does_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), None, false)?;

    assert!(report.stopped.is_empty() && report.kept.is_empty());
    assert_eq!(world.stored(&web.id)?.state, InstanceState::Ready);
    Ok(())
}

#[track_caller]
fn set_state(world: &World, inst: &mut Instance, state: InstanceState) -> TestResult {
    inst.state = state;
    world.store().put_instance(inst)?;
    Ok(())
}

#[test]
fn dev_down_skips_stopped_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let stopped = InstanceState::Stopped {
        reason: StopReason::Requested,
    };
    set_state(&world, &mut web, stopped)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;

    assert_eq!(report, DownReport::default());
    assert_eq!(world.stored(&web.id)?.state, stopped);
    assert_eq!(world.stored(&web.id)?.holders.len(), 1);
    assert!(world.store().take_request(&web.id)?.is_none());
    Ok(())
}

#[test]
fn dev_down_stopping_instance_gets_no_second_request() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let stopping = InstanceState::Stopping {
        reason: StopReason::Forced,
    };
    set_state(&world, &mut web, stopping)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;

    assert_eq!(stopped_ids(&report), vec![web.id.clone()]);
    assert_eq!(report.warnings, Vec::<String>::new());
    assert_eq!(world.stored(&web.id)?.state, stopping);
    assert_eq!(world.stored(&web.id)?.holders, Vec::<Claim>::new());
    assert!(world.store().take_request(&web.id)?.is_none());
    assert_eq!(
        world.processes().notified(),
        Vec::<timeshare_domain::process::ProcessIdentity>::new()
    );
    Ok(())
}

#[test]
fn dev_down_error_on_one_instance_is_a_warning() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    human_claims(&world, &mut api)?;
    let order: Vec<_> = world
        .store()
        .instances()?
        .into_iter()
        .map(|i| i.id)
        .collect();
    let (first, second) = (order[0].clone(), order[1].clone());
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;

    assert_eq!(stopped_ids(&report), vec![second.clone()]);
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].starts_with(&format!("{}: ", first.0)));
    assert!(report.warnings[0].contains("disk"));
    assert!(matches!(
        world.stored(&second)?.state,
        InstanceState::Stopping { .. }
    ));
    assert_eq!(world.stored(&first)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn dev_down_returns_the_error_when_nothing_could_be_processed() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    let err = expect_err(dev_down(&world.deps(), Path::new(MAIN), None, true))?;

    assert!(err.to_string().contains("disk"), "{err}");
    Ok(())
}

#[test]
fn dev_down_stops_when_the_only_other_holder_is_parked() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    // Two hours in: an idle agent with an anchor is parked, the human is fresh.
    let long_ago = Timestamp(0);
    world.clock().set(Timestamp(2 * 3600 * 1000));
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let anchor = identity(2000);
    world.processes().add_live(anchor.clone());
    let agent_key = SessionKey::Anchor {
        pid: anchor.pid,
        start_ticks: anchor.start_ticks,
        boot_id: anchor.boot_id.clone(),
    };
    world.store().put_session(&Session {
        session_id: SessionId("sess-parked".into()),
        label: "parked".into(),
        anchor: Some(anchor),
        activity: Activity::Idle { since: long_ago },
        ..testing::session(agent_key.clone(), long_ago)
    })?;
    web.holders.push(Claim {
        session: agent_key.clone(),
        since: long_ago,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&web)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;

    assert_eq!(stopped_ids(&report), vec![web.id.clone()]);
    let inst = world.stored(&web.id)?;
    assert!(matches!(inst.state, InstanceState::Stopping { .. }));
    let holders: Vec<_> = inst.holders.iter().map(|c| c.session.clone()).collect();
    assert_eq!(holders, vec![agent_key]);
    Ok(())
}

#[test]
fn dev_down_missing_profile_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;

    let err = expect_err(dev_down(
        &world.deps(),
        Path::new(MAIN),
        Some("nope"),
        false,
    ))?;

    assert_eq!(err, AppError::NotFound("profile 'nope'".into()));
    assert_eq!(world.stored(&web.id)?.holders.len(), 1);
    Ok(())
}

#[test]
fn dev_down_notify_failure_is_a_warning() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    world
        .processes()
        .fail_notify_next(SignalError::Io("boom".into()));

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;

    assert_eq!(stopped_ids(&report), vec![web.id.clone()]);
    assert_eq!(
        report.warnings,
        vec![format!(
            "could not notify the supervisor of {}: boom",
            web.id.0
        )]
    );
    Ok(())
}

#[test]
fn dev_down_cancels_a_run_in_scope() -> TestResult {
    let world = world(&[svc("web"), svc("api"), svc("docs")], &[]);
    with_profile(&world, "front", &["web", "api"], Mode::Here)?;
    as_human(&world);
    let now = world.deps().clock.now();
    let run = |id: &str, requested: &[&str]| {
        let mut record = testing::dev_run(id, &project().0, now);
        record.requested = requested.iter().map(|s| name(s)).collect();
        world.deps().dev_runs.put(&record)
    };
    run("in-scope", &["web"])?;
    run("out-of-scope", &["docs"])?;
    let marked = |id: &str| {
        world
            .deps()
            .dev_runs
            .cancel_requested(&project(), &DevRunId(id.into()))
    };

    down(&world, Some("front"), false)?;

    assert!(marked("in-scope")?);
    assert!(!marked("out-of-scope")?);

    // `--all` cancels every unfinished run.
    down(&world, None, true)?;
    assert!(marked("out-of-scope")?);
    Ok(())
}

#[test]
fn dev_down_sets_the_cancel_mark_before_it_takes_the_project_lock() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let now = world.deps().clock.now();
    world
        .deps()
        .dev_runs
        .put(&testing::dev_run("r", &project().0, now))?;
    let held = world.deps().lock.project(&project())?;
    let (deps, cwd) = (world.deps(), PathBuf::from(MAIN));
    let downer = std::thread::spawn(move || dev_down(&deps, &cwd, None, true));
    wait_for_lock_waiters(&world, 1)?;

    // dev_down waits for the lock that this test holds: the mark must be there already.
    let marked = world
        .deps()
        .dev_runs
        .cancel_requested(&project(), &DevRunId("r".into()))?;
    drop(held);
    downer.join().map_err(|_| "dev_down panicked")??;

    assert!(marked);
    Ok(())
}

#[test]
fn dev_down_cancels_a_run_that_will_start_its_dependency() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    with_profile(&world, "back", &["api"], Mode::Here)?;
    as_human(&world);
    world.processes().set_own(identity(777));
    let run = begin_dev_run(
        &world.deps(),
        Path::new(MAIN),
        Some("front"),
        &CallerHint::default(),
    )?;
    let marked = || {
        world
            .deps()
            .dev_runs
            .cancel_requested(&run.project, &run.id)
    };
    // The starter has planned nothing yet, so only the record knows about api.
    assert!(!marked()?);

    down(&world, Some("back"), false)?;

    assert!(marked()?);
    Ok(())
}

#[test]
fn dev_down_fails_when_the_dev_run_store_fails_and_drops_no_claim() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    world.dev_runs().fail_next(StoreError::Io("boom".into()));

    let err = expect_err(dev_down(&world.deps(), Path::new(MAIN), None, true))?;

    assert_eq!(err, AppError::Internal("boom".into()));
    let after = world.stored(&web.id)?;
    assert!(after.held_by(&human_key()));
    assert_eq!(world.store().pending_request(&web.id), None);
    Ok(())
}

#[test]
fn dev_down_reports_the_runs_it_cancelled() -> TestResult {
    let world = world(&[svc("web"), svc("docs")], &[]);
    as_human(&world);
    let now = world.deps().clock.now();
    let run = |id: &str, requested: &[&str]| {
        let mut record = testing::dev_run(id, &project().0, now);
        record.requested = requested.iter().map(|s| name(s)).collect();
        world.deps().dev_runs.put(&record)
    };
    run("in-scope", &["web"])?;
    run("out-of-scope", &["docs"])?;
    with_profile(&world, "front", &["web"], Mode::Here)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), Some("front"), false)?;

    assert_eq!(report.cancelled, vec![DevRunId("in-scope".into())]);
    Ok(())
}

#[test]
fn dev_down_names_a_dependency_out_of_scope_that_the_human_still_holds() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let mut docs = svc("docs");
    docs.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web, docs], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    as_human(&world);
    let mut web_inst = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web_inst)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    human_claims(&world, &mut api)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), Some("front"), false)?;

    assert_eq!(report.still_held, vec![name("api")]);
    // With `all` every service is in scope: nothing is left behind.
    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;
    assert_eq!(report.still_held, Vec::<ServiceName>::new());
    Ok(())
}

#[test]
fn dev_down_names_no_dependency_that_is_in_scope_or_not_held_by_the_human() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api"), name("db")];
    let world = world(&[svc("api"), svc("db"), web], &[]);
    with_profile(&world, "both", &["web", "api"], Mode::Here)?;
    as_human(&world);
    let mut web_inst = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web_inst)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    human_claims(&world, &mut api)?;
    // db runs for an agent only.
    let mut db = running(&world, "db", MAIN, 1020)?;
    hold(&world, &mut db, "sess-agent", HolderKind::Agent)?;

    let report = dev_down(&world.deps(), Path::new(MAIN), Some("both"), false)?;

    assert_eq!(report.still_held, Vec::<ServiceName>::new());
    Ok(())
}

#[test]
fn dev_down_does_not_act_on_a_variant_instance() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;
    let mut in_testdb = running_variant(&world, "web", MAIN, 1010, "testdb")?;
    human_claims(&world, &mut in_testdb)?;
    // A variant dependency that the human holds is not a default one that is "still held".
    let mut api = running_variant(&world, "api", MAIN, 1020, "testdb")?;
    human_claims(&world, &mut api)?;
    world.store().require_project_lock(world.lock());

    let report = dev_down(&world.deps(), Path::new(MAIN), Some("front"), false)?;

    assert_eq!(stopped_ids(&report), vec![web.id.clone()]);
    assert_eq!(world.stored(&in_testdb.id)?.state, InstanceState::Ready);
    assert_eq!(world.stored(&in_testdb.id)?.holders.len(), 1);

    let report = dev_down(&world.deps(), Path::new(MAIN), None, true)?;
    assert_eq!(report.stopped.len(), 0, "{report:?}");
    assert_eq!(world.stored(&api.id)?.holders.len(), 1);
    Ok(())
}
