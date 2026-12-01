#![cfg(feature = "testing")]
//! `stop_many`: the lingering or every instance of a project, for a human.

mod common;

use common::{
    MAIN, as_human, hold, human_claims, human_key, identity, project, running, running_elsewhere,
    svc, world,
};
use std::collections::BTreeSet;
use std::path::Path;
use timeshare_app::error::AppError;
use timeshare_app::ports::process::SignalError;
use timeshare_app::ports::store::{StateStore, StoreError, SupervisorRequest};
use timeshare_app::testing::{self, TestResult, World, expect_err};
use timeshare_app::usecases::dev::DownReport;
use timeshare_app::usecases::stop_many::{Pick, Preview, StopMany, stop_many, stop_many_preview};
use timeshare_domain::claim::Claim;
use timeshare_domain::ids::{Generation, InstanceId, ServiceName, SessionId};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::session::{HolderKind, Session, SessionKey};

fn req(pick: Pick, owned: bool) -> StopMany {
    StopMany {
        pick,
        owned,
        only: None,
    }
}

fn run(world: &World, req: &StopMany) -> Result<DownReport, AppError> {
    stop_many(&world.deps(), Path::new(MAIN), None, req)
}

/// The services of the stopped instances, sorted.
fn stopped_services(report: &DownReport) -> Vec<String> {
    let mut names: Vec<String> = report.stopped.iter().map(|t| t.service.0.clone()).collect();
    names.sort();
    names
}

fn stopping(reason: StopReason) -> InstanceState {
    InstanceState::Stopping { reason }
}

#[track_caller]
fn set_state(world: &World, inst: &mut Instance, state: InstanceState) -> TestResult {
    inst.state = state;
    world.store().put_instance(inst)?;
    Ok(())
}

#[track_caller]
fn set_starter(world: &World, inst: &mut Instance, starter: Option<SessionKey>) -> TestResult {
    inst.starter = starter;
    world.store().put_instance(inst)?;
    Ok(())
}

#[test]
fn stop_many_refused_in_agent_session_exit_16() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    world.sessions().set_agent_session_detected(true);
    running(&world, "web", MAIN, 1000)?;
    world.store().fail_next(StoreError::Io("boom".into()));

    let err = expect_err(run(&world, &req(Pick::Every, false)))?;

    assert_eq!(
        err,
        AppError::AgentSession {
            instead: "stop <service>"
        }
    );
    assert_eq!(err.exit_code(), 16);
    // The failure is still queued: nothing read the store.
    assert!(world.store().instances().is_err());
    Ok(())
}

#[test]
fn stop_many_refused_for_an_agent_caller() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let web = running(&world, "web", MAIN, 1000)?;
    // The default caller is an agent whose environment the fake does not flag.
    assert_eq!(
        expect_err(run(&world, &req(Pick::Lingering, false)))?,
        AppError::AgentSession {
            instead: "stop <service>"
        }
    );
    assert_eq!(world.stored(&web.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn preview_refused_for_an_agent_caller() -> TestResult {
    let world = world(&[svc("web")], &[]);
    assert_eq!(
        expect_err(stop_many_preview(
            &world.deps(),
            Path::new(MAIN),
            &req(Pick::Every, false)
        ))?,
        AppError::AgentSession {
            instead: "stop <service>"
        }
    );
    Ok(())
}

#[test]
fn lingering_stops_every_instance_without_a_live_holder() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let api = running(&world, "api", MAIN, 1010)?;
    world.store().require_project_lock(world.lock());

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(stopped_services(&report), vec!["api", "web"]);
    assert_eq!(report.warnings, Vec::<String>::new());
    for inst in [&web, &api] {
        assert_eq!(
            world.stored(&inst.id)?.state,
            stopping(StopReason::Requested)
        );
        assert_eq!(
            world.store().pending_request(&inst.id),
            Some(SupervisorRequest::Stop {
                generation: inst.generation.clone(),
                reason: StopReason::Requested,
            })
        );
    }
    Ok(())
}

#[test]
fn lingering_skips_an_instance_an_agent_holds() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    running(&world, "web", MAIN, 1000)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    hold(&world, &mut api, "sess-agent", HolderKind::Agent)?;

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(stopped_services(&report), vec!["web"]);
    assert_eq!(world.stored(&api.id)?.state, InstanceState::Ready);
    assert!(world.store().pending_request(&api.id).is_none());
    assert_eq!(report.kept, Vec::new());
    Ok(())
}

#[test]
fn lingering_skips_an_instance_the_human_holds() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    human_claims(&world, &mut web)?;

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(report, DownReport::default());
    assert_eq!(world.stored(&web.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn owned_skips_an_instance_an_agent_started() -> TestResult {
    let world = world(&[svc("web"), svc("api"), svc("docs")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    set_starter(&world, &mut web, Some(human_key()))?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    let agent = SessionKey::Id(SessionId("sess-agent".into()));
    set_starter(&world, &mut api, Some(agent))?;
    let mut docs = running(&world, "docs", MAIN, 1020)?;
    set_starter(&world, &mut docs, None)?;

    let report = run(&world, &req(Pick::Lingering, true))?;

    assert_eq!(stopped_services(&report), vec!["web"]);
    assert_eq!(world.stored(&api.id)?.state, InstanceState::Ready);
    assert_eq!(world.stored(&docs.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn owned_needs_the_callers_uid() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    set_starter(&world, &mut web, Some(SessionKey::Human { uid: 1001 }))?;

    let report = run(&world, &req(Pick::Every, true))?;

    assert_eq!(report, DownReport::default());
    assert_eq!(world.stored(&web.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn every_stops_held_instances_forced() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    hold(&world, &mut api, "sess-agent", HolderKind::Agent)?;

    let report = run(&world, &req(Pick::Every, false))?;

    assert_eq!(stopped_services(&report), vec!["api", "web"]);
    assert_eq!(world.stored(&api.id)?.state, stopping(StopReason::Forced));
    assert_eq!(
        world.stored(&web.id)?.state,
        stopping(StopReason::Requested)
    );
    // The supervisor deletes the instance; the claims of others stay until then.
    assert_eq!(world.stored(&api.id)?.holders.len(), 1);
    Ok(())
}

#[test]
fn every_with_only_stops_just_those() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let api = running(&world, "api", MAIN, 1010)?;
    let request = StopMany {
        only: Some(BTreeSet::from([(web.id, web.generation)])),
        ..req(Pick::Every, false)
    };

    let report = run(&world, &request)?;

    assert_eq!(stopped_services(&report), vec!["web"]);
    assert_eq!(world.stored(&api.id)?.state, InstanceState::Ready);
    assert!(world.store().pending_request(&api.id).is_none());
    Ok(())
}

#[test]
fn only_skips_a_new_run_in_the_slot_of_a_shown_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let preview = stop_many_preview(&world.deps(), Path::new(MAIN), &req(Pick::Every, false))?;
    let request = StopMany {
        only: Some(preview.iter().map(Preview::run).collect()),
        ..req(Pick::Every, false)
    };
    // While the prompt is open, the shown run stops and an agent starts the same service in
    // the same checkout: the new run has the same id.
    world.processes().add_live(identity(2000));
    world.processes().add_live(identity(2001));
    world.processes().add_group(2001);
    let later = Instance {
        generation: Generation("gen-1".into()),
        supervisor: Some(identity(2000)),
        child: Some(identity(2001)),
        child_pgid: Some(2001),
        ..web.clone()
    };
    world.store().put_instance(&later)?;

    let report = run(&world, &request)?;

    assert_eq!(report, DownReport::default());
    assert_eq!(world.stored(&web.id)?, later);
    assert!(world.store().pending_request(&web.id).is_none());
    Ok(())
}

#[test]
fn stopping_and_stopped_instances_are_not_selected() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", MAIN, 1000)?;
    set_state(&world, &mut web, stopping(StopReason::Requested))?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    let stopped = InstanceState::Stopped {
        reason: StopReason::Requested,
    };
    set_state(&world, &mut api, stopped)?;

    let report = run(&world, &req(Pick::Every, false))?;

    assert_eq!(report, DownReport::default());
    for inst in [&web, &api] {
        assert!(world.store().take_request(&inst.id)?.is_none());
    }
    assert_eq!(world.stored(&api.id)?.state, stopped);
    Ok(())
}

#[test]
fn another_project_is_untouched() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let other = running_elsewhere(&world, "web", 2000)?;

    let report = run(&world, &req(Pick::Every, false))?;

    let ids: Vec<&InstanceId> = report.stopped.iter().map(|t| &t.instance).collect();
    assert_eq!(ids, vec![&web.id]);
    assert_eq!(world.stored(&other.id)?.state, InstanceState::Ready);
    assert!(world.store().pending_request(&other.id).is_none());
    Ok(())
}

#[test]
fn by_project_id_reads_no_config() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;

    let report = stop_many(
        &world.deps(),
        Path::new("/nowhere"),
        Some(&project()),
        &req(Pick::Lingering, false),
    )?;

    assert_eq!(stopped_services(&report), vec!["web"]);
    assert_eq!(
        world.stored(&web.id)?.state,
        stopping(StopReason::Requested)
    );
    Ok(())
}

#[test]
fn preview_lists_targets_with_holders() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    hold(&world, &mut api, "sess-agent", HolderKind::Agent)?;
    let before = world.store().instances()?;
    let puts = world.store().session_puts();

    let mut preview = stop_many_preview(&world.deps(), Path::new(MAIN), &req(Pick::Every, false))?;
    preview.sort_by(|a, b| a.target.service.cmp(&b.target.service));

    assert_eq!(preview.len(), 2);
    let api_shown = &preview[0];
    assert_eq!(
        (&api_shown.target.service, &api_shown.target.instance),
        (&ServiceName("api".into()), &api.id)
    );
    assert_eq!(api_shown.run(), (api.id.clone(), api.generation.clone()));
    assert_eq!(api_shown.holders.len(), 1);
    assert_eq!(api_shown.holders[0].session_id, "sess-agent");
    let web_shown = &preview[1];
    assert_eq!(&web_shown.target.instance, &web.id);
    assert_eq!(web_shown.holders.as_slice(), []);
    assert_eq!(world.store().instances()?, before);
    assert_eq!(world.store().session_puts(), puts);
    Ok(())
}

#[test]
fn preview_of_lingering_skips_held_instances() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    hold(&world, &mut api, "sess-agent", HolderKind::Agent)?;

    let preview = stop_many_preview(&world.deps(), Path::new(MAIN), &req(Pick::Lingering, false))?;

    let ids: Vec<&InstanceId> = preview.iter().map(|p| &p.target.instance).collect();
    assert_eq!(ids, vec![&web.id]);
    Ok(())
}

#[test]
fn notify_failure_is_a_warning() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    world
        .processes()
        .fail_notify_next(SignalError::Io("boom".into()));

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(stopped_services(&report), vec!["web"]);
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
fn a_dead_supervisor_is_reaped_and_counts_as_stopped() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    world.processes().empty_group(1001);

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(stopped_services(&report), vec!["web"]);
    assert!(world.store().instance(&web.id)?.is_none());
    assert_eq!(world.store().take_request(&web.id)?, None);
    Ok(())
}

#[test]
fn a_dead_supervisor_with_a_live_group_is_a_warning() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let web = running(&world, "web", MAIN, 1000)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    world.processes().keep_group(1001);

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(report.stopped, Vec::new());
    assert_eq!(
        report.warnings,
        vec![format!(
            "{} is still stopping; see timeshare doctor",
            web.id.0
        )]
    );
    assert_eq!(world.store().take_request(&web.id)?, None);
    Ok(())
}

#[test]
fn an_error_on_one_instance_is_a_warning() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    running(&world, "web", MAIN, 1000)?;
    running(&world, "api", MAIN, 1010)?;
    let order: Vec<InstanceId> = world
        .store()
        .instances()?
        .into_iter()
        .map(|i| i.id)
        .collect();
    let first = order.first().ok_or("no first instance")?;
    let second = order.get(1).ok_or("no second instance")?;
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    let report = run(&world, &req(Pick::Lingering, false))?;

    let ids: Vec<&InstanceId> = report.stopped.iter().map(|t| &t.instance).collect();
    assert_eq!(ids, vec![second]);
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].starts_with(&format!("{}: ", first.0)));
    assert!(report.warnings[0].contains("disk"));
    assert_eq!(world.stored(first)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn returns_the_error_when_nothing_could_be_processed() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    running(&world, "web", MAIN, 1000)?;
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    let err = expect_err(run(&world, &req(Pick::Lingering, false)))?;

    assert!(err.to_string().contains("disk"), "{err}");
    Ok(())
}

#[test]
fn lingering_stops_an_instance_whose_only_holder_is_dead() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let now = world.deps().clock.now();
    let mut web = running(&world, "web", MAIN, 1000)?;
    // The anchor process of the agent is not live, so its session is dead.
    let anchor = identity(2000);
    let agent_key = SessionKey::Anchor {
        pid: anchor.pid,
        start_ticks: anchor.start_ticks,
        boot_id: anchor.boot_id.clone(),
    };
    world.store().put_session(&Session {
        session_id: SessionId("sess-dead".into()),
        anchor: Some(anchor),
        ..testing::session(agent_key.clone(), now)
    })?;
    web.holders.push(Claim {
        session: agent_key.clone(),
        since: now,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&web)?;

    let report = run(&world, &req(Pick::Lingering, false))?;

    assert_eq!(stopped_services(&report), vec!["web"]);
    let inst = world.stored(&web.id)?;
    assert_eq!(inst.state, stopping(StopReason::Requested));
    let holders: Vec<SessionKey> = inst.holders.into_iter().map(|c| c.session).collect();
    assert_eq!(holders, vec![agent_key]);
    Ok(())
}
