#![cfg(feature = "testing")]
//! `up --no-deps`: only the named services, and the reconnect of a later plain `up`.

mod common;

use common::{MAIN, answer, name, project, req, running, svc, world};
use std::sync::{Mutex, PoisonError};
use timeshare_app::config::ServiceConfig;
use timeshare_app::error::AppError;
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{PlayedSupervisor, TestResult, World, expect_err};
use timeshare_app::usecases::up::{UpAction, UpRequest, up, up_with};
use timeshare_app::usecases::up_observer::{CommittedStep, UpObserver, UpOptions};
use timeshare_domain::ids::{InstanceId, InstanceKey, ServiceName};
use timeshare_domain::instance::{Instance, InstanceEvent, InstanceState, ReadinessOutcome};
use timeshare_domain::resolution::Mode;

fn id_of(service: &str) -> InstanceId {
    InstanceKey::new(project(), name(service), MAIN.into(), 0).id()
}

fn web_needing_api() -> ServiceConfig {
    ServiceConfig {
        depends_on: vec![name("api")],
        ..svc("web")
    }
}

fn no_deps(services: &[&str]) -> UpRequest {
    UpRequest {
        no_deps: true,
        ..req(MAIN, services, Mode::Auto)
    }
}

#[test]
fn no_deps_starts_only_the_named_service() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    let played = answer(&world);

    let report = up(&world.deps(), &no_deps(&["web"]))?;

    let services: Vec<_> = report.services.iter().map(|s| s.service.clone()).collect();
    assert_eq!(services, [name("web")]);
    assert!(world.store().instance(&id_of("api"))?.is_none());
    assert!(world.stored(&id_of("web"))?.no_deps);
    played.check()
}

#[test]
fn no_deps_needs_a_service_name() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);

    let err = expect_err(up(&world.deps(), &no_deps(&[])))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(world.store().instances()?.len(), 0);
    Ok(())
}

/// web runs without api: stored with `no_deps` and `missing_deps == [api]`.
#[track_caller]
fn web_without_api(world: &World) -> TestResult {
    let mut web = running(world, "web", MAIN, 700)?;
    web.no_deps = true;
    web.missing_deps = vec![name("api")];
    world.store().put_instance(&web)?;
    Ok(())
}

/// Plays the supervisor of `web` from the moment its layer is committed (its restart
/// request is queued by then), so that the sleeps are held for the readiness wait of web
/// only, not for the wait of the layer before.
struct PlayWeb<'a> {
    world: &'a World,
    web: Instance,
    played: Mutex<Option<PlayedSupervisor>>,
}

impl UpObserver for PlayWeb<'_> {
    fn planned(&self, _: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        Ok(())
    }
    fn committed(&self, step: &CommittedStep) -> Result<(), AppError> {
        if step.service == self.web.key.service {
            let ready = InstanceEvent::Readiness(ReadinessOutcome::Answered);
            let events = vec![InstanceEvent::RestartRequested, ready];
            let played = self.world.restart_on_request(&self.web, events);
            *self.played.lock().unwrap_or_else(PoisonError::into_inner) = Some(played);
        }
        Ok(())
    }
    fn ready(&self, _: &ServiceName, _: ReadinessOutcome) -> Result<(), AppError> {
        Ok(())
    }
    fn waiting(&self, _: &ServiceName, _: &[ServiceName]) -> Result<(), AppError> {
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}

#[test]
fn up_with_deps_reconnects_a_service_that_runs_without_them() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    web_without_api(&world)?;
    let before = world.stored(&id_of("web"))?;
    let played = answer(&world);
    let observer = PlayWeb {
        world: &world,
        web: before.clone(),
        played: Mutex::new(None),
    };
    let options = UpOptions {
        observer: &observer,
        wait_on_join: false,
    };

    let report = up_with(&world.deps(), &req(MAIN, &["web"], Mode::Auto), &options)?;

    let actions: Vec<_> = report
        .services
        .iter()
        .map(|s| (s.service.clone(), s.action.clone()))
        .collect();
    assert_eq!(
        actions,
        [
            (name("api"), UpAction::Started),
            (name("web"), UpAction::Reconnected { despite: None })
        ]
    );
    assert_eq!(
        report.services[1].readiness,
        Some(ReadinessOutcome::Answered)
    );
    let supervisor = observer
        .played
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or("web was never committed")?;
    let SupervisorRequest::Restart { generation, .. } = supervisor.join()?.request else {
        return Err("the request is not a restart".into());
    };
    assert_eq!(generation, before.generation);
    assert!(!world.stored(&id_of("web"))?.no_deps);
    played.check()
}

#[test]
fn up_of_the_dependency_alone_changes_nothing() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    web_without_api(&world)?;
    let before = world.stored(&id_of("web"))?;
    let played = answer(&world);

    up(&world.deps(), &req(MAIN, &["api"], Mode::Auto))?;

    assert_eq!(world.stored(&id_of("web"))?, before);
    assert_eq!(world.store().take_request(&before.id)?, None);
    played.check()
}

#[test]
fn a_no_deps_join_changes_nothing() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    web_without_api(&world)?;
    let before = world.stored(&id_of("web"))?;
    let played = answer(&world);

    let report = up(&world.deps(), &no_deps(&["web"]))?;

    assert_eq!(report.services.len(), 1);
    assert_eq!(report.services[0].action, UpAction::Joined);
    assert_eq!(report.services[0].without, [name("api")]);
    let after = world.stored(&id_of("web"))?;
    assert!(after.no_deps);
    assert_eq!(after.missing_deps, before.missing_deps);
    assert_eq!(after.generation, before.generation);
    assert_eq!(world.store().take_request(&before.id)?, None);
    played.check()
}

/// web crashed: `missing_deps` as the supervisor left them, `no_deps` as given.
#[track_caller]
fn crashed_web(world: &World, no_deps: bool) -> TestResult<Instance> {
    let mut web = running(world, "web", MAIN, 700)?;
    web.state = InstanceState::Crashed;
    web.readiness = Some(ReadinessOutcome::Exited { code: Some(1) });
    web.no_deps = no_deps;
    world.store().put_instance(&web)?;
    Ok(web)
}

#[test]
fn up_no_deps_restarts_a_crashed_instance_without_dependencies() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    let web = crashed_web(&world, false)?;
    let supervisor = world.restart_on_request(
        &web,
        vec![
            InstanceEvent::RestartRequested,
            InstanceEvent::Readiness(ReadinessOutcome::Answered),
        ],
    );

    let report = up(&world.deps(), &no_deps(&["web"]))?;

    supervisor.join()?;
    assert_eq!(report.services[0].action, UpAction::RestartedCrashed);
    assert!(world.stored(&web.id)?.no_deps);
    assert_eq!(world.store().instance(&id_of("api"))?, None);
    Ok(())
}

#[test]
fn a_plain_up_restarts_a_crashed_no_deps_instance_with_dependencies() -> TestResult {
    let world = world(&[web_needing_api(), svc("api")], &[]);
    let web = crashed_web(&world, true)?;
    let played = answer(&world);
    let observer = PlayWeb {
        world: &world,
        web: web.clone(),
        played: Mutex::new(None),
    };
    let options = UpOptions {
        observer: &observer,
        wait_on_join: false,
    };

    let report = up_with(&world.deps(), &req(MAIN, &["web"], Mode::Auto), &options)?;

    assert_eq!(report.services[1].action, UpAction::RestartedCrashed);
    assert!(!world.stored(&web.id)?.no_deps);
    played.check()
}
