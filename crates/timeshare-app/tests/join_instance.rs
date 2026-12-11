#![cfg(feature = "testing")]
//! `join_instance` claims exactly one running instance for the human, and nothing else.

mod common;

use common::{
    MAIN, WT, as_human, hold, human_key, name, other_project, project, running, running_elsewhere,
    running_variant, svc, with_variant, world,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use timeshare_app::config::VariantService;
use timeshare_app::error::AppError;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{CallbackLog, TestResult, World, expect_err};
use timeshare_app::usecases::join_instance::join_instance;
use timeshare_domain::claim::Claim;
use timeshare_domain::event::EventKind;
use timeshare_domain::fingerprint::{Fingerprint, ReloadMode};
use timeshare_domain::ids::{Generation, InstanceId};
use timeshare_domain::instance::{InstanceEvent, InstanceState, StopReason};
use timeshare_domain::session::HolderKind;

/// The human's claim on the stored `id`, if any.
#[track_caller]
fn claim_of(world: &World, id: &InstanceId) -> TestResult<Option<Claim>> {
    let inst = world.stored(id)?;
    Ok(inst.holders.into_iter().find(|c| c.session == human_key()))
}

#[track_caller]
fn claim_count(world: &World, id: &InstanceId) -> TestResult<usize> {
    Ok(world.stored(id)?.holders.len())
}

#[test]
fn join_claims_only_that_instance() -> TestResult {
    let mut web = svc("web");
    web.depends_on = vec![name("api")];
    let world = world(&[svc("api"), web], &[("pay", 1)]);
    as_human(&world);
    let api = running(&world, "api", WT, 100)?;
    let mut web = running(&world, "web", WT, 200)?;
    web.capabilities.clear();
    world.store().put_instance(&web)?;
    world.store().require_project_lock(world.lock());

    join_instance(&world.deps(), MAIN.as_ref(), &web.id)?;

    assert!(claim_of(&world, &web.id)?.is_some());
    assert_eq!(claim_of(&world, &api.id)?, None);
    assert_eq!(world.spawner().supervisors(), Vec::<InstanceId>::new());
    assert_eq!(world.event_kinds(&web.id), vec![EventKind::HolderJoined]);
    assert_eq!(world.event_kinds(&api.id), Vec::<EventKind>::new());
    let after = world.stored(&web.id)?;
    assert_eq!(after.capabilities, web.capabilities);
    assert_eq!(after.state, InstanceState::Ready);
    let session = world
        .store()
        .session(&human_key())?
        .ok_or("the join stored no session")?;
    assert_eq!(session.work_dir, None);
    assert_eq!(world.lock().project_count(&project()), 1);
    Ok(())
}

#[test]
fn join_records_the_mismatch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;

    // The default prints of the two checkouts differ.
    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, Some(vec!["other".to_owned()]));
    Ok(())
}

#[test]
fn join_of_an_equal_checkout_records_no_mismatch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;
    world
        .fingerprinter()
        .set(MAIN, wt.fingerprint_at_start.clone());

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, None);
    Ok(())
}

#[test]
fn join_records_a_launch_config_mismatch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.config_hash = Some("an-older-launch-config".into());
    world.store().put_instance(&wt)?;
    world
        .fingerprinter()
        .set(MAIN, wt.fingerprint_at_start.clone());

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, Some(vec!["config".to_owned()]));
    Ok(())
}

#[test]
fn join_of_a_service_the_viewer_config_lacks_records_config() -> TestResult {
    let world = world(&[svc("api")], &[]);
    as_human(&world);
    // `web` runs in WT, whose branch has it; the viewer's config does not list it.
    let wt = running(&world, "web", WT, 100)?;
    world
        .fingerprinter()
        .set(MAIN, wt.fingerprint_at_start.clone());

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, Some(vec!["config".to_owned()]));
    Ok(())
}

#[test]
fn join_fails_before_the_lock_when_a_fingerprint_fails() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;
    world.fingerprinter().fail(MAIN);

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

    assert!(
        matches!(&err, AppError::Internal(m) if m.contains("cannot read")),
        "{err:?}"
    );
    assert_eq!(claim_count(&world, &wt.id)?, 0);
    assert!(!world.event_kinds(&wt.id).contains(&EventKind::HolderJoined));
    assert_eq!(world.lock().project_count(&project()), 0);
    Ok(())
}

#[test]
fn join_of_a_stopping_instance_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.apply(
        InstanceEvent::StopRequested(StopReason::Requested),
        world.deps().clock.now(),
    )?;
    world.store().put_instance(&wt)?;

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

    let AppError::Busy(text) = &err else {
        return Err(format!("expected Busy, got {err:?}").into());
    };
    assert!(text.contains("stopping"), "{text}");
    assert_eq!(claim_count(&world, &wt.id)?, 0);
    assert!(!world.event_kinds(&wt.id).contains(&EventKind::HolderJoined));
    Ok(())
}

#[test]
fn join_of_a_crashed_instance_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.state = InstanceState::Crashed;
    world.store().put_instance(&wt)?;

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

    let AppError::Busy(text) = &err else {
        return Err(format!("expected Busy, got {err:?}").into());
    };
    assert!(text.contains("crashed"), "{text}");
    assert_eq!(claim_count(&world, &wt.id)?, 0);
    assert!(!world.event_kinds(&wt.id).contains(&EventKind::HolderJoined));
    Ok(())
}

#[test]
fn join_of_a_starting_or_restarting_instance_works() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    as_human(&world);
    let mut web = running(&world, "web", WT, 100)?;
    web.state = InstanceState::Starting;
    world.store().put_instance(&web)?;
    let mut api = running(&world, "api", WT, 200)?;
    api.state = InstanceState::Restarting;
    world.store().put_instance(&api)?;

    join_instance(&world.deps(), MAIN.as_ref(), &web.id)?;
    join_instance(&world.deps(), MAIN.as_ref(), &api.id)?;

    assert_eq!(claim_count(&world, &web.id)?, 1);
    assert_eq!(claim_count(&world, &api.id)?, 1);
    Ok(())
}

#[test]
fn join_of_a_gone_instance_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut stopped = running(&world, "web", WT, 100)?;
    stopped.state = InstanceState::Stopped {
        reason: StopReason::Requested,
    };
    world.store().put_instance(&stopped)?;
    let missing = InstanceId("web@missing".into());

    for id in [&stopped.id, &missing] {
        let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), id))?;
        assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    }
    assert_eq!(claim_count(&world, &stopped.id)?, 0);
    Ok(())
}

#[test]
fn join_of_another_project_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let other = running_elsewhere(&world, "web", 100)?;
    assert_eq!(other.key.project, other_project());

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &other.id))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(claim_count(&world, &other.id)?, 0);
    Ok(())
}

#[test]
fn join_by_an_agent_is_refused() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let wt = running(&world, "web", WT, 100)?;
    let refused = AppError::AgentSession { instead: "up" };

    // The default caller is an agent.
    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;
    assert_eq!(err, refused);
    assert_eq!(err.exit_code(), 16);

    // A human in an agent session is refused before anything is read: nowhere has no config.
    as_human(&world);
    world.sessions().set_agent_session_detected(true);
    let err = expect_err(join_instance(&world.deps(), "/nowhere".as_ref(), &wt.id))?;
    assert_eq!(err, refused);
    assert_eq!(claim_count(&world, &wt.id)?, 0);
    assert!(!world.event_kinds(&wt.id).contains(&EventKind::HolderJoined));
    assert_eq!(world.store().sessions()?, vec![]);
    Ok(())
}

#[test]
fn join_twice_keeps_one_claim() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;
    let first = claim_of(&world, &wt.id)?;
    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    assert_eq!(claim_count(&world, &wt.id)?, 1);
    assert_eq!(claim_of(&world, &wt.id)?, first);
    assert_eq!(world.event_kinds(&wt.id), vec![EventKind::HolderJoined]);
    Ok(())
}

#[test]
fn join_keeps_the_other_holders() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    hold(&world, &mut wt, "other", HolderKind::Agent)?;

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    assert_eq!(claim_count(&world, &wt.id)?, 2);
    Ok(())
}

#[test]
fn join_of_a_dead_supervisor_with_a_live_group_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().keep_group(101);

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    assert_eq!(claim_count(&world, &wt.id)?, 0);
    assert!(!world.event_kinds(&wt.id).contains(&EventKind::HolderJoined));
    Ok(())
}

#[test]
fn join_records_the_joined_fact() -> TestResult {
    let world = world(&[svc("web")], &[]).with_telemetry();
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let tally = world
        .telemetry()
        .projects
        .get(&project())
        .cloned()
        .unwrap_or_default();
    assert_eq!(tally.get("saved.joins"), 1);
    Ok(())
}

#[test]
fn join_returns_the_config_error_of_the_viewer() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running(&world, "web", WT, 100)?;

    let err = expect_err(join_instance(&world.deps(), "/nowhere".as_ref(), &wt.id))?;

    assert_eq!(err.exit_code(), 3);
    Ok(())
}

/// The print that `MAIN` has by default.
fn main_print() -> Fingerprint {
    let full = format!("fp-{MAIN}");
    Fingerprint {
        groups: BTreeMap::from([("other".to_owned(), full.clone())]),
        full,
    }
}

/// From the first fingerprint call on (up to `times` calls), replaces the instance by a new
/// run with the same id: a new generation (when asked), and as its print the print of `MAIN`.
fn replace_while_comparing(
    world: &World,
    id: &InstanceId,
    times: usize,
    new_generation: bool,
) -> CallbackLog {
    let deps = world.deps();
    let id = id.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let log = CallbackLog::default();
    let seen = log.clone();
    world.fingerprinter().on_fingerprint(move |_| {
        let n = calls.fetch_add(1, Ordering::SeqCst);
        if n >= times {
            return;
        }
        seen.record(|| {
            let mut inst = deps.store.instance(&id)?.ok_or("the instance is gone")?;
            if new_generation {
                inst.generation = Generation(format!("gen-new-{n}"));
            }
            inst.fingerprint_at_start = main_print();
            deps.store.put_instance(&inst)?;
            Ok(())
        });
    });
    log
}

#[test]
fn join_stores_the_mismatch_of_the_run_it_joins() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.reload = ReloadMode::NoReload;
    world.store().put_instance(&wt)?;
    // The first run differs from MAIN; the run that replaces it while the join compares has
    // the print of MAIN.
    let log = replace_while_comparing(&world, &wt.id, 1, true);

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    log.check()?;
    let after = world.stored(&wt.id)?;
    assert_eq!(after.generation, Generation("gen-new-0".into()));
    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, None);
    Ok(())
}

#[test]
fn join_of_an_instance_replaced_on_every_attempt_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.reload = ReloadMode::NoReload;
    world.store().put_instance(&wt)?;
    let log = replace_while_comparing(&world, &wt.id, usize::MAX, true);

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

    log.check()?;
    assert!(matches!(err, AppError::Busy(_)), "{err:?}");
    assert_eq!(claim_count(&world, &wt.id)?, 0);
    assert!(!world.event_kinds(&wt.id).contains(&EventKind::HolderJoined));
    Ok(())
}

#[test]
fn join_of_a_dead_stopping_or_crashed_instance_is_not_found() -> TestResult {
    for state in [
        InstanceState::Stopping {
            reason: StopReason::Requested,
        },
        InstanceState::Crashed,
    ] {
        let world = world(&[svc("web")], &[]);
        as_human(&world);
        let mut wt = running(&world, "web", WT, 100)?;
        wt.state = state;
        world.store().put_instance(&wt)?;
        world.processes().kill(100);
        world.processes().kill(101);
        world.processes().empty_group(101);

        let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

        assert!(matches!(err, AppError::NotFound(_)), "{state:?}: {err:?}");
    }
    Ok(())
}

#[test]
fn join_of_an_unsettled_stopping_instance_names_the_group() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    world.store().put_instance(&wt)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().keep_group(101);

    let err = expect_err(join_instance(&world.deps(), MAIN.as_ref(), &wt.id))?;

    assert_eq!(
        err,
        AppError::Busy("web is waiting for process group 101 to exit; see timeshare doctor".into())
    );
    Ok(())
}

#[test]
fn join_notices_a_replaced_print_under_the_same_generation() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let mut wt = running(&world, "web", WT, 100)?;
    wt.reload = ReloadMode::NoReload;
    world.store().put_instance(&wt)?;
    let log = replace_while_comparing(&world, &wt.id, 1, false);

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    log.check()?;
    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, None);
    Ok(())
}

#[test]
fn join_of_a_variant_instance_compares_the_launch_config_of_its_variant() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let settings = VariantService {
        args: vec!["--vflag".into()],
        ..VariantService::default()
    };
    with_variant(&world, "testdb", None, &[("web", settings.clone())])?;
    let mut wt = running_variant(&world, "web", WT, 100, "testdb")?;
    wt.config_hash = Some(svc("web").in_variant(Some(&settings)).launch_hash());
    world.store().put_instance(&wt)?;
    world
        .fingerprinter()
        .set(MAIN, wt.fingerprint_at_start.clone());

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, None);
    Ok(())
}

#[test]
fn join_of_a_variant_instance_that_the_viewer_config_lacks_records_config() -> TestResult {
    let world = world(&[svc("web")], &[]);
    as_human(&world);
    let wt = running_variant(&world, "web", WT, 100, "testdb")?;
    world
        .fingerprinter()
        .set(MAIN, wt.fingerprint_at_start.clone());

    join_instance(&world.deps(), MAIN.as_ref(), &wt.id)?;

    let claim = claim_of(&world, &wt.id)?.ok_or("no claim")?;
    assert_eq!(claim.mismatch, Some(vec!["config".to_owned()]));
    Ok(())
}
