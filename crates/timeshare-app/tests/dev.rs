#![cfg(feature = "testing")]
//! `dev`: attach a human to a profile, follow a log, and `dev down`.

mod common;

use common::{
    MAIN, WT, answer, as_human, hold, human_claims, human_key, identity, name, project, running,
    svc, wait_for_lock_waiters, with_profile, world,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::ports::process::SignalError;
use timeshare_app::ports::store::{StateStore, StoreError, SupervisorRequest};
use timeshare_app::testing::{self, TestResult, World, expect_err};
use timeshare_app::usecases::dev::{DevSession, DownReport, TailLog, dev_attach, dev_down};
use timeshare_app::usecases::dev_run::begin_dev_run;
use timeshare_domain::claim::Claim;
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{InstanceId, SessionId};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;

fn attach(world: &World, profile: Option<&str>) -> Result<DevSession, AppError> {
    dev_attach(&world.deps(), Path::new(MAIN), profile)
}

fn down(world: &World, profile: Option<&str>, all: bool) -> Result<Vec<InstanceId>, AppError> {
    let report = dev_down(&world.deps(), Path::new(MAIN), profile, all)?;
    assert_eq!(report.warnings, Vec::<String>::new());
    Ok(stopped_ids(&report))
}

fn stopped_ids(report: &DownReport) -> Vec<InstanceId> {
    report.stopped.iter().map(|t| t.instance.clone()).collect()
}

#[test]
fn dev_refused_in_agent_session_exit_16() -> TestResult {
    let world = world(&[svc("web")], &[]);
    world.sessions().set_agent_session_detected(true);

    let err = expect_err(attach(&world, None))?;
    assert_eq!(err, AppError::AgentSession);
    assert_eq!(err.exit_code(), 16);
    assert_eq!(
        expect_err(dev_down(&world.deps(), Path::new(MAIN), None, false))?,
        AppError::AgentSession
    );
    Ok(())
}

#[test]
fn dev_refused_for_an_agent_caller() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // The default caller is an agent whose environment the fake does not flag.
    assert_eq!(expect_err(attach(&world, None))?, AppError::AgentSession);
    Ok(())
}

#[test]
fn dev_refused_before_touching_store() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    world.sessions().set_agent_session_detected(true);
    world.store().fail_next(StoreError::Io("boom".into()));

    assert_eq!(expect_err(attach(&world, None))?, AppError::AgentSession);
    assert_eq!(
        expect_err(dev_down(&world.deps(), Path::new(MAIN), None, true))?,
        AppError::AgentSession
    );

    // The failure is still queued: nothing read the store.
    assert!(world.store().instances().is_err());
    Ok(())
}

#[test]
fn dev_default_profile_here_creates_human_claim() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let played = answer(&world);

    let dev = attach(&world, None)?;

    assert_eq!(dev.profile, "default");
    let names: Vec<_> = dev.services.iter().map(|(s, ..)| s.0.as_str()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"web") && names.contains(&"api"));
    for (_, id, url) in &dev.services {
        let inst = world.stored(id)?;
        assert_eq!(inst.key.checkout, Path::new(MAIN));
        assert_eq!(&inst.url, url);
        let holders: Vec<_> = inst.holders.iter().map(|c| c.session.clone()).collect();
        assert_eq!(holders, vec![human_key()]);
    }
    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.kind, HolderKind::Human);
    played.check()
}

#[test]
fn dev_named_profile_starts_only_its_services() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    as_human(&world);
    let played = answer(&world);

    let dev = attach(&world, Some("front"))?;

    assert_eq!(dev.profile, "front");
    let names: Vec<_> = dev.services.iter().map(|(s, ..)| s.clone()).collect();
    assert_eq!(names, vec![name("web")]);
    assert_eq!(world.store().instances()?.len(), 1);
    played.check()
}

#[test]
fn dev_reattach_reuses_claim() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let played = answer(&world);
    let first = attach(&world, None)?;
    let later = world.deps().clock.now().plus(Duration::from_secs(3600));
    world.clock().set(later);

    let second = attach(&world, None)?;

    assert_eq!(second, first);
    let id = &first.services[0].1;
    assert_eq!(world.stored(id)?.holders.len(), 1);
    assert_eq!(world.store().instances()?.len(), 1);
    // The attach renews the 12 hour expiry.
    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, later);
    played.check()
}

#[test]
fn missing_profile_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    as_human(&world);

    let err = expect_err(attach(&world, Some("nope")))?;
    assert_eq!(err, AppError::NotFound("profile 'nope'".into()));
    assert_eq!(err.exit_code(), 17);
    // Once any profile is declared, "default" must be one of them.
    assert_eq!(
        expect_err(attach(&world, None))?,
        AppError::NotFound("profile 'default'".into())
    );
    assert_eq!(world.store().instances()?, Vec::<Instance>::new());
    Ok(())
}

#[test]
fn tail_replays_then_follows() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let id = running(&world, "web", MAIN, 1000)?.id;
    for line in ["one", "two", "three"] {
        world.logs().append(&id, line);
    }
    let deps = world.deps();

    let (replayed, mut tail) = TailLog::replay(&deps, &id, 2)?;
    assert_eq!(replayed, b"two\nthree\n");
    assert_eq!(tail.poll(&deps)?, b"");

    world.logs().append(&id, "four");
    world.logs().append(&id, "\u{1b}[32mfive\u{1b}[0m");
    assert_eq!(tail.poll(&deps)?, b"four\n\x1b[32mfive\x1b[0m\n");
    assert_eq!(tail.poll(&deps)?, b"");
    Ok(())
}

#[test]
fn tail_replay_of_an_empty_log_is_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let id = running(&world, "web", MAIN, 1000)?.id;
    let (replayed, mut tail) = TailLog::replay(&world.deps(), &id, 10)?;
    assert_eq!(replayed, Vec::<u8>::new());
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
    let (_, mut tail) = TailLog::replay(&deps, &id, 3)?;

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
    let run = begin_dev_run(&world.deps(), Path::new(MAIN), Some("front"))?;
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
