#![cfg(feature = "testing")]
//! A detached `dev up`: begin, execute, follow, and cancel a dev run.

mod common;

use common::{
    MAIN, WT, answer, as_human, human_key, identity, name, project, running, svc, with_profile,
    world,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use timeshare_app::config::ServiceConfig;
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::ports::process::SpawnError;
use timeshare_app::ports::session::{CallerHint, CallerIdentity, IdSourceKind};
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{self, CallbackLog, FakeSessions, TestResult, World, expect_err};
use timeshare_app::usecases::dev_run::{
    DevRun, ProfileView, begin_dev_run, cancel_dev_runs, execute_dev_run, follow_dev_run, profiles,
};
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_domain::dev_run::{
    DevRunEnd, DevRunFailure, DevRunId, DevRunLine, DevRunRecord, DevRunStep, DevRunVerb,
};
use timeshare_domain::ids::{InstanceId, ServiceName, SessionId};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::time::Timestamp;

const STARTER_PID: u32 = 777;

/// A world whose caller is the human `you@pts/0`, and whose process is the starter.
fn human_world(services: &[ServiceConfig]) -> World {
    let world = world(services, &[]);
    as_human(&world);
    world.processes().set_own(identity(STARTER_PID));
    world.processes().add_live(identity(STARTER_PID));
    world
}

fn begin(world: &World, profile: Option<&str>) -> Result<DevRun, AppError> {
    begin_dev_run(&world.deps(), Path::new(MAIN), profile)
}

fn failure_of(e: &AppError) -> DevRunFailure {
    DevRunFailure {
        code: e.code().into(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        text: format!("text of {e}"),
        hint_commands: e.hint_commands(),
    }
}

fn execute(world: &World, run: &DevRun) -> Result<(), AppError> {
    execute_dev_run(&world.deps(), &run.project, &run.id, &failure_of)
}

#[track_caller]
fn stored_run(world: &World, run: &DevRun) -> TestResult<DevRunRecord> {
    let found = world.deps().dev_runs.get(&run.project, &run.id)?;
    Ok(found.ok_or("the run has no record")?)
}

fn put_run(world: &World, id: &str, edit: impl FnOnce(&mut DevRunRecord)) -> TestResult<DevRunId> {
    let mut record = testing::dev_run(id, &project().0, world.deps().clock.now());
    record.checkout = PathBuf::from(MAIN);
    edit(&mut record);
    world.deps().dev_runs.put(&record)?;
    Ok(record.id)
}

fn step_words(record: &DevRunRecord) -> Vec<(String, &'static str)> {
    record
        .history
        .iter()
        .map(|line| {
            let word = match line.step {
                DevRunStep::Planned { .. } => "planned",
                DevRunStep::Committed { .. } => "committed",
                DevRunStep::Ready { .. } => "ready",
            };
            (line.service.0.clone(), word)
        })
        .collect()
}

fn line(service: &str, step: DevRunStep) -> DevRunLine {
    DevRunLine {
        service: name(service),
        step,
    }
}

fn planned(service: &str) -> DevRunLine {
    line(service, DevRunStep::Planned { waits_for: vec![] })
}

fn committed(service: &str) -> DevRunLine {
    let step = DevRunStep::Committed {
        instance: InstanceId(format!("{service}-1")),
        url: "http://localhost:1".into(),
        branch: None,
        verb: DevRunVerb::Started,
        started_by: None,
    };
    line(service, step)
}

fn human_claim_count(world: &World) -> TestResult<usize> {
    let held = world
        .store()
        .instances()?
        .iter()
        .filter(|i| i.held_by(&human_key()))
        .count();
    Ok(held)
}

#[test]
fn begin_refused_in_agent_session_before_the_store() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    world.sessions().set_agent_session_detected(true);
    world.dev_runs().fail_next(StoreError::Io("boom".into()));

    assert_eq!(expect_err(begin(&world, None))?, AppError::AgentSession);

    // The failure is still queued: nothing read the store.
    assert!(world.deps().dev_runs.list_all().is_err());
    assert_eq!(world.spawner().dev_runs(), Vec::<DevRunId>::new());
    Ok(())
}

#[test]
fn begin_refused_for_an_agent_caller() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // The default caller is an agent whose environment the fake does not flag.
    assert_eq!(expect_err(begin(&world, None))?, AppError::AgentSession);
    assert_eq!(world.deps().dev_runs.list_all()?, Vec::new());
    Ok(())
}

#[test]
fn execute_refuses_an_agent_caller() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world
        .sessions()
        .set_caller(Ok(FakeSessions::default_caller()));

    assert_eq!(expect_err(execute(&world, &run))?, AppError::AgentSession);

    let end = stored_run(&world, &run)?
        .end
        .ok_or("the run did not end")?
        .1;
    assert!(matches!(end, DevRunEnd::Failed(f) if f.code == "agent_session"));
    assert_eq!(world.store().instances()?, Vec::new());
    Ok(())
}

#[test]
fn begin_writes_the_record_and_spawns_the_starter() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);

    let run = begin(&world, None)?;

    assert_eq!(run.id, DevRunId("run-1".into()));
    assert_eq!(run.project, project());
    assert_eq!(run.starter, identity(1000));
    assert_eq!(world.spawner().dev_runs(), vec![run.id.clone()]);
    let record = stored_run(&world, &run)?;
    assert_eq!(record.checkout, Path::new(MAIN));
    assert_eq!(record.cwd, Path::new(MAIN));
    assert_eq!(record.profile, "default");
    assert_eq!(record.requested, vec![name("api"), name("web")]);
    assert_eq!(record.label, "you@pts/0");
    assert_eq!(record.created_at, world.deps().clock.now());
    assert_eq!(record.starter, None);
    assert_eq!((record.history, record.end), (Vec::new(), None));
    Ok(())
}

#[test]
fn record_exists_before_the_spawn() -> TestResult {
    let world = human_world(&[svc("web")]);
    let deps = world.deps();
    let seen = CallbackLog::default();
    let log = seen.clone();
    world
        .spawner()
        .on_spawn_dev_run(Box::new(move |project, id| {
            log.record(|| {
                let record = deps
                    .dev_runs
                    .get(project, id)?
                    .ok_or("no record at the spawn")?;
                assert_eq!(record.end, None);
                Ok(())
            });
        }));

    begin(&world, None)?;

    assert_eq!(world.spawner().dev_runs().len(), 1);
    seen.check()
}

#[test]
fn spawn_failure_ends_the_record_as_failed() -> TestResult {
    let world = human_world(&[svc("web")]);
    world
        .spawner()
        .fail_dev_run_next(SpawnError::Io("no executable".into()));

    let err = expect_err(begin(&world, None))?;

    assert_eq!(err, AppError::Internal("no executable".into()));
    let records = world.deps().dev_runs.list(&project())?;
    assert_eq!(records.len(), 1);
    let (at, end) = records[0].end.clone().ok_or("the run did not end")?;
    assert_eq!(at, world.deps().clock.now());
    let DevRunEnd::Failed(failure) = end else {
        return Err(format!("{end:?}").into());
    };
    assert_eq!(failure.code, "internal");
    assert_eq!(failure.exit_code, 1);
    assert!(failure.message.contains("no executable"), "{failure:?}");
    Ok(())
}

#[test]
fn default_profile_here_creates_human_claim() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    let played = answer(&world);

    let run = begin(&world, None)?;
    execute(&world, &run)?;

    let record = stored_run(&world, &run)?;
    assert!(matches!(record.end, Some((_, DevRunEnd::Succeeded))));
    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 2);
    for inst in instances {
        assert_eq!(inst.key.checkout, Path::new(MAIN));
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
fn named_profile_starts_only_its_services() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    let played = answer(&world);

    let run = begin(&world, Some("front"))?;
    execute(&world, &run)?;

    let record = stored_run(&world, &run)?;
    assert_eq!(record.profile, "front");
    assert_eq!(record.requested, vec![name("web")]);
    assert_eq!(world.store().instances()?.len(), 1);
    played.check()
}

#[test]
fn reattach_reuses_the_claim() -> TestResult {
    let world = human_world(&[svc("web")]);
    let played = answer(&world);
    let first = begin(&world, None)?;
    execute(&world, &first)?;
    let later = world.deps().clock.now().plus(Duration::from_secs(3600));
    world.clock().set(later);

    let second = begin(&world, None)?;
    execute(&world, &second)?;

    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].holders.len(), 1);
    // The run renews the 12 hour expiry.
    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, later);
    let joined = stored_run(&world, &second)?;
    let verbs: Vec<DevRunVerb> = joined
        .history
        .iter()
        .filter_map(|l| match &l.step {
            DevRunStep::Committed {
                verb, started_by, ..
            } => {
                assert_eq!(started_by.as_deref(), Some("you@pts/0"));
                Some(*verb)
            }
            DevRunStep::Planned { .. } | DevRunStep::Ready { .. } => None,
        })
        .collect();
    assert_eq!(verbs, vec![DevRunVerb::Joined]);
    played.check()
}

#[test]
fn missing_profile_is_not_found() -> TestResult {
    let world = human_world(&[svc("web")]);
    with_profile(&world, "front", &["web"], Mode::Here)?;

    let err = expect_err(begin(&world, Some("nope")))?;

    assert_eq!(err, AppError::NotFound("profile 'nope'".into()));
    assert_eq!(err.exit_code(), 17);
    // Once any profile is declared, "default" must be one of them.
    assert_eq!(
        expect_err(begin(&world, None))?,
        AppError::NotFound("profile 'default'".into())
    );
    assert_eq!(world.deps().dev_runs.list_all()?, Vec::new());
    assert_eq!(world.spawner().dev_runs(), Vec::<DevRunId>::new());
    Ok(())
}

#[test]
fn execute_writes_its_identity_first() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    // The up fails at once: the checkout has no config.
    world
        .config()
        .set_error(MAIN, ConfigError::message("config gone".into()));

    let err = expect_err(execute(&world, &run))?;

    assert!(matches!(err, AppError::Config(_)), "{err:?}");
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, Some(identity(STARTER_PID)));
    assert_eq!(record.history, Vec::new());
    assert!(matches!(record.end, Some((_, DevRunEnd::Failed(_)))));
    Ok(())
}

#[test]
fn execute_without_an_identity_does_nothing_else() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let run = begin(&world, None)?;

    let err = expect_err(execute(&world, &run))?;

    assert!(matches!(err, AppError::Internal(_)), "{err:?}");
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, None);
    assert_eq!(record.history, Vec::new());
    assert!(matches!(record.end, Some((_, DevRunEnd::Failed(_)))));
    assert_eq!(world.store().instances()?, Vec::new());
    Ok(())
}

#[test]
fn execute_records_every_step() -> TestResult {
    let mut api = svc("api");
    api.depends_on = vec![name("web")];
    let world = human_world(&[svc("web"), api]);
    let played = answer(&world);
    let run = begin(&world, None)?;

    execute(&world, &run)?;

    let record = stored_run(&world, &run)?;
    let words = step_words(&record);
    let expected = [
        ("web", "planned"),
        ("api", "planned"),
        ("web", "committed"),
        ("web", "ready"),
        ("api", "committed"),
        ("api", "ready"),
    ];
    let expected: Vec<(String, &str)> = expected.iter().map(|(s, w)| ((*s).into(), *w)).collect();
    assert_eq!(words, expected);
    assert_eq!(
        record.history[1].step,
        DevRunStep::Planned {
            waits_for: vec![name("web")]
        }
    );
    let web = world
        .store()
        .instances()?
        .into_iter()
        .find(|i| i.key.service == name("web"))
        .ok_or("no web instance")?;
    let DevRunStep::Committed {
        instance,
        url,
        verb,
        started_by,
        ..
    } = &record.history[2].step
    else {
        return Err("the third step is not a commit".into());
    };
    assert_eq!(
        (instance, url, *verb),
        (&web.id, &web.url, DevRunVerb::Started)
    );
    assert_eq!(started_by, &None);
    let DevRunStep::Ready {
        instance, outcome, ..
    } = &record.history[3].step
    else {
        return Err("the fourth step is not a ready".into());
    };
    assert_eq!((instance, *outcome), (&web.id, ReadinessOutcome::Answered));
    let (ended, end) = record.end.ok_or("the run did not end")?;
    assert_eq!(
        (ended, end),
        (world.deps().clock.now(), DevRunEnd::Succeeded)
    );
    played.check()
}

#[test]
fn execute_error_is_recorded_with_code_and_hints() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = human_world(&[svc("api"), web]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    running(&world, "api", MAIN, 100)?;
    let run = begin_dev_run(&world.deps(), Path::new(WT), Some("front"))?;

    let err = expect_err(execute(&world, &run))?;

    assert!(matches!(err, AppError::Unresolved { .. }), "{err:?}");
    let record = stored_run(&world, &run)?;
    let (_, end) = record.end.ok_or("the run did not end")?;
    let DevRunEnd::Failed(failure) = end else {
        return Err(format!("{end:?}").into());
    };
    assert_eq!(failure.exit_code, 10);
    assert_eq!(failure.code, "mismatch");
    assert_eq!(failure.hint_commands, err.hint_commands());
    assert!(
        failure
            .hint_commands
            .contains(&"timeshare up api --here".to_owned())
    );
    assert_eq!(failure.text, format!("text of {err}"));
    Ok(())
}

#[test]
fn execute_returns_the_store_error_when_the_end_cannot_be_written() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world
        .config()
        .set_error(MAIN, ConfigError::message("config gone".into()));
    let fail_the_end = |e: &AppError| {
        world
            .dev_runs()
            .fail_next(StoreError::Io("disk full".into()));
        failure_of(e)
    };

    let err = expect_err(execute_dev_run(
        &world.deps(),
        &run.project,
        &run.id,
        &fail_the_end,
    ))?;

    assert_eq!(err, AppError::Internal("disk full".into()));
    assert_eq!(stored_run(&world, &run)?.end, None);
    Ok(())
}

#[test]
fn execute_keeps_the_label_of_the_caller() -> TestResult {
    let world = human_world(&[svc("web")]);
    let played = answer(&world);
    let at_pts_3 = CallerIdentity {
        session_id: SessionId("user:1000:pts/3".into()),
        label: "you@pts/3".into(),
        kind: HolderKind::Human,
        anchor: None,
        source: IdSourceKind::Human,
    };
    world.sessions().set_caller(Ok(at_pts_3));
    let run = begin(&world, None)?;
    assert_eq!(stored_run(&world, &run)?.label, "you@pts/3");
    // The starter does not run in the terminal of the caller.
    as_human(&world);

    execute(&world, &run)?;

    let session = world
        .store()
        .session(&human_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.label, "you@pts/3");
    let inst = world.store().instances()?;
    assert_eq!(inst[0].starter_label.as_deref(), Some("you@pts/3"));
    played.check()
}

fn failed_run(world: &World, id: &str, checkout: &str) -> TestResult<DevRunId> {
    put_run(world, id, |r| {
        r.checkout = PathBuf::from(checkout);
        r.starter = Some(identity(1));
        r.end = Some((
            Timestamp(5),
            DevRunEnd::Failed(failure_of(&AppError::AgentSession)),
        ));
    })
}

#[test]
fn a_new_run_deletes_failed_runs_of_the_same_checkout() -> TestResult {
    let world = human_world(&[svc("web")]);
    let failed = failed_run(&world, "failed", MAIN)?;
    let cancelled = put_run(&world, "cancelled", |r| {
        r.end = Some((Timestamp(5), DevRunEnd::Cancelled));
    })?;
    // Its starter is gone.
    let dead = put_run(&world, "dead", |r| r.starter = Some(identity(55)))?;
    world.processes().add_live(identity(56));
    let running_run = put_run(&world, "running", |r| r.starter = Some(identity(56)))?;
    let fresh = put_run(&world, "fresh", |_| {})?;
    let succeeded = put_run(&world, "succeeded", |r| {
        r.end = Some((Timestamp(5), DevRunEnd::Succeeded));
    })?;
    let elsewhere = failed_run(&world, "elsewhere", "/w/other")?;

    let run = begin(&world, None)?;

    let left: BTreeSet<DevRunId> = world
        .deps()
        .dev_runs
        .list(&project())?
        .into_iter()
        .map(|r| r.id)
        .collect();
    let kept = BTreeSet::from([running_run, fresh, succeeded, elsewhere, run.id]);
    assert_eq!(left, kept);
    assert!(![failed, cancelled, dead].iter().any(|id| left.contains(id)));
    Ok(())
}

fn writes_into(world: &World, run: &DevRun, edit: impl FnOnce(&mut DevRunRecord)) -> TestResult {
    let mut record = stored_run(world, run)?;
    edit(&mut record);
    world.deps().dev_runs.put(&record)?;
    Ok(())
}

#[test]
fn follow_reports_each_line_once() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web"), committed("web")];
    })?;
    // After the first read: one more step, and the end, in the same write.
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let wrote = CallbackLog::default();
    let log = wrote.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.history.push(line(
                "web",
                DevRunStep::Ready {
                    instance: InstanceId("web-1".into()),
                    outcome: ReadinessOutcome::Answered,
                    after_ms: 3,
                },
            ));
            record.end = Some((Timestamp(9), DevRunEnd::Succeeded));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));

    let mut seen = Vec::new();
    let record = follow_dev_run(&world.deps(), &run, &mut |l| seen.push(l.clone()))?;

    wrote.check()?;
    assert_eq!(seen, record.history);
    assert_eq!(seen.len(), 3);
    assert_eq!(record.end, Some((Timestamp(9), DevRunEnd::Succeeded)));
    Ok(())
}

#[test]
fn follow_of_a_run_that_ended_returns_it_at_once() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.history = vec![planned("web")];
        r.end = Some((Timestamp(9), DevRunEnd::Cancelled));
    })?;
    let before = world.deps().clock.now();

    let mut seen = Vec::new();
    let record = follow_dev_run(&world.deps(), &run, &mut |l| seen.push(l.clone()))?;

    assert_eq!(seen, vec![planned("web")]);
    assert_eq!(record.end, Some((Timestamp(9), DevRunEnd::Cancelled)));
    assert_eq!(world.deps().clock.now(), before);
    Ok(())
}

#[test]
fn dead_starter_ends_the_follow() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web"), committed("web")];
    })?;
    world.processes().kill(1000);

    let mut seen = Vec::new();
    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |l| {
        seen.push(l.clone());
    }))?;

    let AppError::Internal(message) = err else {
        return Err(format!("{err:?}").into());
    };
    for word in ["starter", "web", "committed"] {
        assert!(message.contains(word), "{message}");
    }
    assert_eq!(seen.len(), 2);
    Ok(())
}

#[test]
fn a_starter_gone_before_its_identity_is_dead_at_once() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.processes().kill(1000);
    let begun = world.deps().clock.now();

    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |_| {}))?;

    let AppError::Internal(message) = err else {
        return Err(format!("{err:?}").into());
    };
    assert!(message.contains("starter"), "{message}");
    // Not after the 10 second grace of a record without an identity.
    assert!(world.deps().clock.now().since(begun) < Duration::from_secs(10));
    Ok(())
}

#[test]
fn a_live_starter_that_has_not_written_yet_is_waited_for() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let wrote = CallbackLog::default();
    let log = wrote.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.end = Some((Timestamp(9), DevRunEnd::Succeeded));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));

    let record = follow_dev_run(&world.deps(), &run, &mut |_| {})?;

    wrote.check()?;
    assert!(record.end.is_some());
    Ok(())
}

#[test]
fn follow_reads_the_record_again_after_a_dead_probe() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    writes_into(&world, &run, |r| {
        r.starter = Some(identity(1000));
        r.history = vec![planned("web")];
    })?;
    // The starter ends the run and exits right after the follower read the record.
    let deps = world.deps();
    let (project, id) = (run.project.clone(), run.id.clone());
    let processes_dead = CallbackLog::default();
    let log = processes_dead.clone();
    world.dev_runs().on_next_get(Box::new(move || {
        log.record(|| {
            let mut record = deps.dev_runs.get(&project, &id)?.ok_or("no record")?;
            record.history.push(committed("web"));
            record.end = Some((Timestamp(9), DevRunEnd::Succeeded));
            deps.dev_runs.put(&record)?;
            Ok(())
        });
    }));
    world.processes().kill(1000);

    let mut seen = Vec::new();
    let record = follow_dev_run(&world.deps(), &run, &mut |l| seen.push(l.clone()))?;

    processes_dead.check()?;
    assert_eq!(record.end, Some((Timestamp(9), DevRunEnd::Succeeded)));
    assert_eq!(seen, vec![planned("web"), committed("web")]);
    Ok(())
}

#[test]
fn follow_of_a_vanished_record_is_an_internal_error() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    world.deps().dev_runs.delete(&run.project, &run.id)?;

    let err = expect_err(follow_dev_run(&world.deps(), &run, &mut |_| {}))?;

    assert!(matches!(err, AppError::Internal(_)), "{err:?}");
    Ok(())
}

#[test]
fn cancel_scope_matches_services() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    let only_web = put_run(&world, "only-web", |r| r.requested = vec![name("web")])?;
    let planned_api = put_run(&world, "planned-api", |r| {
        r.requested = vec![name("web")];
        r.history = vec![planned("api")];
    })?;
    let deps = world.deps();
    let ask = |services: Option<&[&str]>| -> TestResult<Vec<DevRunId>> {
        let set: Option<BTreeSet<ServiceName>> =
            services.map(|names| names.iter().map(|n| name(n)).collect());
        Ok(cancel_dev_runs(&deps, &project(), set.as_ref())?)
    };
    let marked = |id: &DevRunId| deps.dev_runs.cancel_requested(&project(), id);

    assert_eq!(ask(Some(&["docs"]))?, Vec::new());
    assert!(!marked(&only_web)? && !marked(&planned_api)?);

    assert_eq!(ask(Some(&["api"]))?, vec![planned_api.clone()]);
    assert!(!marked(&only_web)? && marked(&planned_api)?);

    assert_eq!(ask(None)?, vec![only_web.clone(), planned_api]);
    assert!(marked(&only_web)?);
    Ok(())
}

#[test]
fn cancel_skips_finished_and_dead_runs() -> TestResult {
    let world = human_world(&[svc("web")]);
    let done = put_run(&world, "done", |r| {
        r.end = Some((Timestamp(5), DevRunEnd::Succeeded));
    })?;
    let dead = put_run(&world, "dead", |r| r.starter = Some(identity(55)))?;
    world.processes().add_live(identity(56));
    let alive = put_run(&world, "alive", |r| r.starter = Some(identity(56)))?;

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(asked, vec![alive.clone()]);
    for id in [done, dead] {
        assert!(!world.deps().dev_runs.cancel_requested(&project(), &id)?);
    }
    assert!(world.deps().dev_runs.cancel_requested(&project(), &alive)?);
    Ok(())
}

#[test]
fn cancel_does_not_take_the_project_lock() -> TestResult {
    let world = human_world(&[svc("web")]);
    put_run(&world, "r", |_| {})?;
    let _held = world.deps().lock.project(&project())?;

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(asked.len(), 1);
    Ok(())
}

/// Waits until `n` threads wait for the project lock.
#[track_caller]
fn wait_for_lock_waiters(world: &World, n: usize) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    while world.lock().project_waiters(&project()) < n {
        if Instant::now() > deadline {
            return Err("nobody waits for the project lock".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
fn cancel_then_leave_leaves_no_claim() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    let held = world.deps().lock.project(&project())?;
    let (deps, run_for_thread) = (world.deps(), run.clone());
    // The starter waits for the lock, before its first layer.
    let starter = std::thread::spawn(move || {
        execute_dev_run(
            &deps,
            &run_for_thread.project,
            &run_for_thread.id,
            &failure_of,
        )
    });
    wait_for_lock_waiters(&world, 1)?;

    let asked = cancel_dev_runs(&world.deps(), &project(), None)?;
    drop(held);
    let result = starter.join().map_err(|_| "the starter panicked")?;
    let left = leave(
        &world.deps(),
        Path::new(MAIN),
        &CallerHint::default(),
        Target::All,
    )?;

    assert_eq!(asked, vec![run.id.clone()]);
    assert_eq!(result, Err(AppError::Cancelled));
    assert_eq!(left, Vec::<InstanceId>::new());
    let record = stored_run(&world, &run)?;
    assert!(matches!(record.end, Some((_, DevRunEnd::Cancelled))));
    assert_eq!(world.store().instances()?, Vec::new());
    assert_eq!(human_claim_count(&world)?, 0);
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn a_cancel_mark_before_the_run_starts_stops_it_before_any_claim() -> TestResult {
    let world = human_world(&[svc("web")]);
    let run = begin(&world, None)?;
    cancel_dev_runs(&world.deps(), &project(), None)?;

    assert_eq!(expect_err(execute(&world, &run))?, AppError::Cancelled);

    assert_eq!(human_claim_count(&world)?, 0);
    let record = stored_run(&world, &run)?;
    assert_eq!(record.starter, Some(identity(STARTER_PID)));
    assert!(matches!(record.end, Some((_, DevRunEnd::Cancelled))));
    Ok(())
}

#[test]
fn profiles_list_default_first_then_by_name() -> TestResult {
    let world = human_world(&[svc("web"), svc("api")]);
    with_profile(&world, "zeta", &["web"], Mode::Shared)?;
    with_profile(&world, "default", &[], Mode::Here)?;
    with_profile(&world, "alpha", &["api", "web"], Mode::Here)?;
    let deps = world.deps();
    let loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config")?;

    let views = profiles(&loaded);

    let view = |n: &str, s: &[&str], mode| ProfileView {
        name: n.into(),
        services: s.iter().map(|x| name(x)).collect(),
        mode,
    };
    assert_eq!(
        views,
        vec![
            view("default", &["api", "web"], Mode::Here),
            view("alpha", &["api", "web"], Mode::Here),
            view("zeta", &["web"], Mode::Shared),
        ]
    );
    Ok(())
}

#[test]
fn profiles_of_a_config_without_any_has_the_implicit_default() -> TestResult {
    let mut off = svc("off");
    off.enabled = false;
    let world = human_world(&[svc("web"), off]);
    let deps = world.deps();
    let loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config")?;

    assert_eq!(
        profiles(&loaded),
        vec![ProfileView {
            name: "default".into(),
            services: vec![name("web")],
            mode: Mode::Here,
        }]
    );
    Ok(())
}

#[test]
fn profiles_without_a_default_do_not_invent_one() -> TestResult {
    let world = human_world(&[svc("web")]);
    with_profile(&world, "front", &["web"], Mode::Here)?;
    let deps = world.deps();
    let loaded = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config")?;

    let names: Vec<String> = profiles(&loaded).into_iter().map(|p| p.name).collect();

    assert_eq!(names, vec!["front".to_owned()]);
    Ok(())
}
