#![cfg(feature = "testing")]
//! `leave`, `hold`, `note` and `stop`: the commands that change who holds an instance.

mod common;

use common::{MAIN, WT, hold, identity, name, project, running, running_variant, svc, world};
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::ports::process::SignalError;
use timeshare_app::ports::session::{CallerHint, CallerIdentity, IdSourceKind};
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::testing::{FakeSessions, TestResult, World, expect_err};
use timeshare_app::usecases::hold::hold as hold_for;
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_app::usecases::note::{NoteRequest, note};
use timeshare_app::usecases::stop::{StopRequest, stop};
use timeshare_domain::claim::Claim;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{
    Generation, InstanceId, ProjectId, ServiceName, SessionId, VariantName,
};
use timeshare_domain::instance::{Instance, InstanceState, StopReason, VariantOrigin};
use timeshare_domain::session::{HolderKind, SessionKey};

fn caller_key() -> SessionKey {
    FakeSessions::default_caller().key()
}

fn hint() -> CallerHint {
    CallerHint::default()
}

/// A running `web` in MAIN held by the default caller and by `other`.
#[track_caller]
fn held_by_caller_and(world: &World, other: Option<(&str, HolderKind)>) -> TestResult<Instance> {
    let mut inst = running(world, "web", MAIN, 1000)?;
    hold(world, &mut inst, "sess-test", HolderKind::Agent)?;
    if let Some((id, kind)) = other {
        hold(world, &mut inst, id, kind)?;
    }
    Ok(inst)
}

fn stop_req(cwd: &str, service: &str, variant: Option<&VariantName>, force: bool) -> StopRequest {
    StopRequest {
        cwd: cwd.into(),
        hint: hint(),
        service: name(service),
        variant: variant.cloned(),
        force,
    }
}

fn note_req(
    cwd: &str,
    services: &[ServiceName],
    variant: Option<&VariantName>,
    text: Option<&str>,
) -> NoteRequest {
    NoteRequest {
        cwd: cwd.into(),
        hint: hint(),
        services: services.to_vec(),
        variant: variant.cloned(),
        text: text.map(str::to_owned),
    }
}

fn holder_ids(inst: &Instance) -> Vec<SessionKey> {
    inst.holders.iter().map(|c| c.session.clone()).collect()
}

fn id_key(id: &str) -> SessionKey {
    SessionKey::Id(SessionId(id.into()))
}

fn human_caller(world: &World) {
    world.sessions().set_caller(Ok(CallerIdentity {
        session_id: SessionId("human-1".into()),
        label: "me".into(),
        kind: HolderKind::Human,
        anchor: None,
        source: IdSourceKind::Human,
    }));
}

fn anchored(world: &World, id: &str, label: &str, source: IdSourceKind) {
    world.sessions().set_caller(Ok(CallerIdentity {
        session_id: SessionId(id.into()),
        label: label.into(),
        kind: HolderKind::Agent,
        anchor: Some(identity(4242)),
        source,
    }));
}

/// The id and the label of the one stored session.
#[track_caller]
fn stored_id(world: &World) -> TestResult<(String, String)> {
    let s = world.store().sessions()?;
    assert_eq!(s.len(), 1, "{s:?}");
    Ok((s[0].session_id.0.clone(), s[0].label.clone()))
}

#[test]
fn only_hooks_rename_an_anchor_session() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // A new record takes the caller's id, whatever its source.
    anchored(&world, "first", "one", IdSourceKind::AnchorRegistry);
    leave(&world.deps(), MAIN.as_ref(), &hint(), Target::All)?;
    assert_eq!(stored_id(&world)?, ("first".into(), "one".into()));

    for source in [
        IdSourceKind::EnvClaudeSessionId,
        IdSourceKind::EnvTimeshareSession,
        IdSourceKind::Flag,
        IdSourceKind::AnchorRegistry,
    ] {
        anchored(&world, "stale", "old", source);
        leave(&world.deps(), MAIN.as_ref(), &hint(), Target::All)?;
        assert_eq!(
            stored_id(&world)?,
            ("first".into(), "one".into()),
            "{source:?}"
        );
    }
    anchored(&world, "after-clear", "two", IdSourceKind::HookStdin);
    leave(&world.deps(), MAIN.as_ref(), &hint(), Target::All)?;
    assert_eq!(stored_id(&world)?, ("after-clear".into(), "two".into()));
    Ok(())
}

/// A copy of `inst` as an instance of another project, held by the same sessions.
#[track_caller]
fn in_other_project(world: &World, inst: &Instance) -> TestResult<Instance> {
    let mut other = inst.clone();
    other.key.project = ProjectId("other-00000001".into());
    other.id = other.key.id();
    world.store().put_instance(&other)?;
    Ok(other)
}

#[test]
fn leave_removes_claim_only() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("other", HolderKind::Agent)))?;
    world.store().require_project_lock(world.lock());

    let left = leave(
        &world.deps(),
        MAIN.as_ref(),
        &hint(),
        Target::Services {
            names: vec![name("web")],
            variant: None,
        },
    )?;

    assert_eq!(left, vec![inst.id.clone()]);
    let after = world.stored(&inst.id)?;
    assert_eq!(holder_ids(&after), vec![id_key("other")]);
    assert_eq!(after.state, InstanceState::Ready);
    assert_eq!(world.store().pending_request(&inst.id), None);
    assert_eq!(
        world.processes().notified(),
        Vec::<timeshare_domain::process::ProcessIdentity>::new()
    );
    assert_eq!(world.event_kinds(&inst.id), vec![EventKind::HolderLeft]);
    assert_eq!(world.lock().project_count(&project()), 1);
    Ok(())
}

#[test]
fn leave_all_spans_projects() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    let other = in_other_project(&world, &inst)?;
    world.store().require_project_lock(world.lock());

    // `cwd` is in neither project: `--all` does not need a config.
    let mut left = leave(&world.deps(), "/nowhere".as_ref(), &hint(), Target::All)?;

    left.sort();
    let mut want = vec![inst.id.clone(), other.id.clone()];
    want.sort();
    assert_eq!(left, want);
    assert_eq!(world.stored(&inst.id)?.holders, Vec::<Claim>::new());
    assert_eq!(world.stored(&other.id)?.holders, Vec::<Claim>::new());
    assert_eq!(world.lock().project_count(&project()), 1);
    assert_eq!(world.lock().project_count(&other.key.project), 1);
    assert_eq!(world.event_kinds(&other.id), vec![EventKind::HolderLeft]);
    assert_eq!(world.processes().notified(), vec![]);
    Ok(())
}

#[test]
fn leave_without_claim_is_ok_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let services = Target::Services {
        names: vec![name("web")],
        variant: None,
    };
    let left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    assert_eq!(left, Vec::<InstanceId>::new());
    assert_eq!(holder_ids(&world.stored(&inst.id)?), vec![id_key("other")]);
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    let all = leave(&world.deps(), MAIN.as_ref(), &hint(), Target::All)?;
    assert_eq!(all, Vec::<InstanceId>::new());
    Ok(())
}

#[test]
fn leave_unknown_service_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let services = Target::Services {
        names: vec![name("nope")],
        variant: None,
    };
    let err = expect_err(leave(&world.deps(), MAIN.as_ref(), &hint(), services))?;
    assert_eq!(err.exit_code(), 17);
    Ok(())
}

#[test]
fn leave_works_for_a_service_removed_from_the_config() -> TestResult {
    // `web` is held, but the config now lists only `api`.
    let world = world(&[svc("api")], &[]);
    let inst = held_by_caller_and(&world, None)?;

    let services = Target::Services {
        names: vec![name("web"), name("nope")],
        variant: None,
    };
    let err = expect_err(leave(&world.deps(), MAIN.as_ref(), &hint(), services))?;
    assert_eq!(
        err.to_string(),
        AppError::NotFound("service 'nope'".into()).to_string()
    );
    assert_eq!(world.stored(&inst.id)?.holders.len(), 1, "nothing left yet");

    let services = Target::Services {
        names: vec![name("web")],
        variant: None,
    };
    let left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    assert_eq!(left, vec![inst.id.clone()]);
    assert_eq!(world.stored(&inst.id)?.holders, Vec::<Claim>::new());
    Ok(())
}

#[test]
fn leave_services_spans_checkouts_of_the_project() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", WT, 1000)?;
    hold(&world, &mut inst, "sess-test", HolderKind::Agent)?;

    let services = Target::Services {
        names: vec![name("web")],
        variant: None,
    };
    let left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    assert_eq!(left, vec![inst.id]);
    Ok(())
}

#[test]
fn hold_sets_until_and_rejects_61m() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let now = deps.clock.now();

    let until = hold_for(&deps, &hint(), Duration::from_mins(30))?;

    assert_eq!(until, now.plus(Duration::from_mins(30)));
    let session = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.hold_until, Some(until));
    assert_eq!(session.kind, HolderKind::Agent);
    assert_eq!(session.last_command_at, now);

    let err = expect_err(hold_for(&deps, &hint(), Duration::from_mins(61)))?;
    assert_eq!(err, AppError::Usage("hold is limited to 60 minutes".into()));
    assert_eq!(err.exit_code(), 2);
    let session = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.hold_until, Some(until));
    Ok(())
}

#[test]
fn hold_survives_concurrent_up_touch() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    world.store().require_project_lock(world.lock());
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    // Another command holds the sessions lock for its read-modify-write.
    let sessions = deps.lock.sessions()?;
    let other = deps;
    let holder = std::thread::spawn(move || -> TestResult {
        let until = hold_for(&other, &CallerHint::default(), Duration::from_secs(600))?;
        done_tx.send(until)?;
        Ok(())
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "hold must wait for the sessions lock"
    );
    assert!(world.store().session(&caller_key())?.is_none());
    drop(sessions);
    let until = done_rx.recv_timeout(Duration::from_secs(5))?;
    holder.join().map_err(|_| "worker thread panicked")??;
    let session = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.hold_until, Some(until));
    Ok(())
}

#[test]
fn hold_without_identity_fails() -> TestResult {
    let world = world(&[svc("web")], &[]);
    world
        .sessions()
        .set_caller(Err(timeshare_app::ports::session::IdentityError::NotFound(
            "no id".into(),
        )));
    let err = expect_err(hold_for(&world.deps(), &hint(), Duration::from_secs(60)))?;
    assert_eq!(err.exit_code(), 15);
    Ok(())
}

#[test]
fn note_sets_and_clears_and_emits_event() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("other", HolderKind::Agent)))?;
    world.store().require_project_lock(world.lock());
    let deps = world.deps();

    note(&deps, &note_req(MAIN, &[], None, Some("  fixing pay ")))?;

    let after = world.stored(&inst.id)?;
    let mine = after.holders.iter().find(|c| c.session == caller_key());
    assert_eq!(
        mine.and_then(|c| c.note.as_ref())
            .map(timeshare_domain::claim::Note::as_str),
        Some("fixing pay")
    );
    let theirs = after.holders.iter().find(|c| c.session == id_key("other"));
    assert!(theirs.ok_or("their claim is missing")?.note.is_none());

    note(&deps, &note_req(MAIN, &[name("web")], None, None))?;

    let after = world.stored(&inst.id)?;
    assert!(after.holders.iter().all(|c| c.note.is_none()));
    assert_eq!(
        world.event_kinds(&inst.id),
        vec![
            EventKind::NoteChanged {
                note: Some("fixing pay".into())
            },
            EventKind::NoteChanged { note: None },
        ]
    );
    let session = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, deps.clock.now());
    Ok(())
}

#[test]
fn note_over_120_rejected() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;

    let long = "x".repeat(121);
    let err = expect_err(note(&world.deps(), &note_req(MAIN, &[], None, Some(&long))))?;

    assert_eq!(
        err,
        AppError::Usage("note is 121 chars; the limit is 120".into())
    );
    assert!(
        world
            .stored(&inst.id)?
            .holders
            .iter()
            .all(|c| c.note.is_none())
    );
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    let empty = note(&world.deps(), &note_req(MAIN, &[], None, Some("  ")));
    assert_eq!(expect_err(empty)?.exit_code(), 2);
    Ok(())
}

#[test]
fn note_without_claim_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "other", HolderKind::Agent)?;

    let err = expect_err(note(&world.deps(), &note_req(MAIN, &[], None, Some("hi"))))?;

    assert_eq!(err, AppError::NotFound("no claim to annotate".into()));
    Ok(())
}

#[test]
fn note_named_services_only() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let mut web = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    let mut api = running(&world, "api", MAIN, 2000)?;
    hold(&world, &mut api, "sess-test", HolderKind::Agent)?;

    note(
        &world.deps(),
        &note_req(MAIN, &[name("api")], None, Some("mine")),
    )?;

    assert!(world.stored(&web.id)?.holders[0].note.is_none());
    assert!(world.stored(&api.id)?.holders[0].note.is_some());
    Ok(())
}

#[test]
fn stop_last_holder_stops_without_linger() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    world.store().require_project_lock(world.lock());

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert!(report.kept.is_empty() && report.warnings.is_empty());
    let after = world.stored(&inst.id)?;
    assert_eq!(after.holders, Vec::<Claim>::new());
    assert_eq!(
        after.state,
        InstanceState::Stopping {
            reason: StopReason::Requested
        }
    );
    assert_eq!(after.linger_since, None);
    assert_eq!(
        world.store().pending_request(&inst.id),
        Some(SupervisorRequest::Stop {
            generation: Generation("gen-0".into()),
            reason: StopReason::Requested,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(1000)]);
    assert_eq!(world.event_kinds(&inst.id), vec![EventKind::HolderLeft]);
    Ok(())
}

#[test]
fn stop_with_other_holders_only_leaves() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("other", HolderKind::Agent)))?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, Vec::<InstanceId>::new());
    assert_eq!(report.kept.len(), 1);
    assert_eq!(report.kept[0].0, inst.id);
    let lines = &report.kept[0].1;
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].session_id, "other");
    assert!(!lines[0].is_caller);
    let after = world.stored(&inst.id)?;
    assert_eq!(holder_ids(&after), vec![id_key("other")]);
    assert_eq!(after.state, InstanceState::Ready);
    assert_eq!(world.store().take_request(&inst.id)?, None);
    assert_eq!(
        world.processes().notified(),
        Vec::<timeshare_domain::process::ProcessIdentity>::new()
    );
    assert_eq!(world.event_kinds(&inst.id), vec![EventKind::HolderLeft]);
    Ok(())
}

#[test]
fn stop_ignores_parked_and_released_holders() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("gone", HolderKind::Human)))?;
    // The human has been idle past the 12 hour expiry.
    world.clock().advance(Duration::from_hours(13));
    let mut me = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    me.last_command_at = world.deps().clock.now();
    world.store().put_session(&me)?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![inst.id]);
    Ok(())
}

#[test]
fn stop_resolves_checkout_ordinal_zero_when_caller_holds_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let main = running(&world, "web", MAIN, 1000)?;
    let wt = running(&world, "web", WT, 2000)?;

    let report = stop(&world.deps(), &stop_req(WT, "web", None, false))?;

    assert_eq!(report.stopped, vec![wt.id]);
    assert_eq!(world.stored(&main.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn stop_prefers_the_instance_the_caller_holds() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut main = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut main, "sess-test", HolderKind::Agent)?;
    let wt = running(&world, "web", WT, 2000)?;

    let report = stop(&world.deps(), &stop_req(WT, "web", None, false))?;

    assert_eq!(report.stopped, vec![main.id]);
    assert_eq!(world.stored(&wt.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn stop_works_for_a_service_removed_from_the_config() -> TestResult {
    // `web` runs, but the config now lists only `api`.
    let world = world(&[svc("api")], &[]);
    let inst = held_by_caller_and(&world, None)?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(
        world.stored(&inst.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Requested
        }
    );
    let err = expect_err(stop(&world.deps(), &stop_req(MAIN, "nope", None, false)))?;
    assert_eq!(
        err.to_string(),
        AppError::NotFound("service 'nope'".into()).to_string()
    );
    Ok(())
}

#[test]
fn stop_without_instance_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let err = expect_err(stop(&world.deps(), &stop_req(MAIN, "web", None, false)))?;
    assert_eq!(err.exit_code(), 17);
    let err = expect_err(stop(&world.deps(), &stop_req(MAIN, "nope", None, false)))?;
    assert_eq!(err.exit_code(), 17);
    Ok(())
}

#[test]
fn stop_with_dead_supervisor_is_reaped() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    // The group is proven empty; a group with members would stay pending.
    world.processes().empty_group(1001);

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert!(world.store().instance(&inst.id)?.is_none());
    assert_eq!(world.store().take_request(&inst.id)?, None);
    Ok(())
}

#[test]
fn stop_on_dead_supervisor_with_live_group_is_busy() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    // The leader is gone but other members of its group live on.
    world.processes().keep_group(1001);
    let first = world.deps().clock.now();
    let busy = AppError::Busy(
        "web in this checkout is waiting for process group 1001 to exit; see timeshare doctor"
            .into(),
    );
    // Only the orphan stamp differs from the record as it was.
    let mut expected = world.stored(&inst.id)?;
    expected.orphan_since = Some(first);

    for _ in 0..2 {
        let err = expect_err(stop(&world.deps(), &stop_req(MAIN, "web", None, false)))?;

        assert_eq!(err, busy);
        assert_eq!(err.exit_code(), 18);
        assert_eq!(world.stored(&inst.id)?, expected);
        assert_eq!(world.store().take_request(&inst.id)?, None);
        assert_eq!(
            world.events().all(),
            Vec::<timeshare_domain::event::Event>::new()
        );
        world.clock().advance(Duration::from_secs(60));
    }
    Ok(())
}

#[test]
fn stop_busy_text_leaves_out_this_checkout_for_another_checkout() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    world.processes().kill(1000);
    world.processes().kill(1001);
    world.processes().keep_group(1001);

    // The caller's claim picks the instance in MAIN, though the command runs in WT.
    let err = expect_err(stop(&world.deps(), &stop_req(WT, "web", None, false)))?;

    assert_eq!(
        err,
        AppError::Busy(
            "web is waiting for process group 1001 to exit; see timeshare doctor".into()
        )
    );
    assert_eq!(world.stored(&inst.id)?.holders.len(), 1);
    Ok(())
}

#[test]
fn agent_force_stop_refused_for_human_held() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("human", HolderKind::Human)))?;

    let err = expect_err(stop(&world.deps(), &stop_req(MAIN, "web", None, true)))?;

    assert_eq!(
        err,
        AppError::Forbidden("web is held by a human; agents cannot force-stop it".into())
    );
    assert_eq!(err.exit_code(), 13);
    let after = world.stored(&inst.id)?;
    assert_eq!(after.holders.len(), 2);
    assert_eq!(after.state, InstanceState::Ready);
    assert_eq!(world.store().take_request(&inst.id)?, None);
    assert_eq!(world.event_kinds(&inst.id), Vec::<EventKind>::new());
    Ok(())
}

#[test]
fn agent_force_stop_allowed_when_only_agents_hold() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("other", HolderKind::Agent)))?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, true))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(
        world.stored(&inst.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Forced
        }
    );
    Ok(())
}

#[test]
fn human_force_stop_allowed() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "agent-1", HolderKind::Agent)?;
    hold(&world, &mut inst, "human-1", HolderKind::Human)?;
    hold(&world, &mut inst, "human-2", HolderKind::Human)?;
    // An id that is not `user:<uid>:<tty>` keys by id, so the claims above can be set up.
    human_caller(&world);
    world.store().require_project_lock(world.lock());

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, true))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    let after = world.stored(&inst.id)?;
    assert_eq!(
        after.state,
        InstanceState::Stopping {
            reason: StopReason::Forced
        }
    );
    // Only the caller's claim goes; the supervisor deletes the instance later.
    assert_eq!(
        holder_ids(&after),
        vec![id_key("agent-1"), id_key("human-2")]
    );
    assert_eq!(
        world.store().pending_request(&inst.id),
        Some(SupervisorRequest::Stop {
            generation: Generation("gen-0".into()),
            reason: StopReason::Forced,
        })
    );
    assert_eq!(world.processes().notified(), vec![identity(1000)]);
    assert_eq!(world.event_kinds(&inst.id), vec![EventKind::HolderLeft]);
    Ok(())
}

#[test]
fn agent_force_refused_when_holder_session_unreadable() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, Some(("ghost", HolderKind::Agent)))?;
    // The session of the other holder cannot be read: it may be a human.
    world.store().make_session_unreadable(id_key("ghost"));

    let err = expect_err(stop(&world.deps(), &stop_req(MAIN, "web", None, true)))?;

    assert_eq!(err.exit_code(), 13);
    let after = world.stored(&inst.id)?;
    assert_eq!(after.holders.len(), 2);
    assert_eq!(after.state, InstanceState::Ready);
    assert_eq!(world.store().take_request(&inst.id)?, None);
    // Without force, the unreadable holder still counts as live.
    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;
    assert_eq!(report.stopped, Vec::<InstanceId>::new());
    assert_eq!(report.kept.len(), 1);
    Ok(())
}

#[test]
fn refused_hold_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);

    let err = expect_err(hold_for(&world.deps(), &hint(), Duration::from_mins(61)))?;

    assert_eq!(err.exit_code(), 2);
    assert_eq!(
        world.store().sessions()?,
        Vec::<timeshare_domain::session::Session>::new()
    );
    Ok(())
}

#[test]
fn stop_notify_failure_is_a_warning() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    world
        .processes()
        .fail_notify_next(SignalError::Io("boom".into()));

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![inst.id.clone()]);
    assert_eq!(
        report.warnings,
        vec![format!(
            "could not notify the supervisor of {}: boom",
            inst.id.0
        )]
    );
    assert_eq!(
        world.processes().notified(),
        Vec::<timeshare_domain::process::ProcessIdentity>::new()
    );
    assert_eq!(
        world.stored(&inst.id)?.state,
        InstanceState::Stopping {
            reason: StopReason::Requested
        }
    );
    assert!(world.store().take_request(&inst.id)?.is_some());
    Ok(())
}

#[test]
fn leave_renews_the_session() -> TestResult {
    let world = world(&[svc("web")], &[]);
    held_by_caller_and(&world, None)?;
    world.store().require_project_lock(world.lock());
    world.clock().advance(Duration::from_secs(600));

    leave(&world.deps(), MAIN.as_ref(), &hint(), Target::All)?;

    let session = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, world.deps().clock.now());
    Ok(())
}

#[test]
fn stop_renews_the_session() -> TestResult {
    let world = world(&[svc("web")], &[]);
    held_by_caller_and(&world, Some(("other", HolderKind::Agent)))?;
    world.store().require_project_lock(world.lock());
    world.clock().advance(Duration::from_secs(600));

    stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    let session = world
        .store()
        .session(&caller_key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, world.deps().clock.now());
    Ok(())
}

#[test]
fn leave_project_id_needs_no_config_and_keeps_other_projects() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held_by_caller_and(&world, None)?;
    let other = in_other_project(&world, &inst)?;
    world.store().require_project_lock(world.lock());

    // `/nowhere` has no config: the id alone says which project.
    let left = leave(
        &world.deps(),
        "/nowhere".as_ref(),
        &hint(),
        Target::ProjectId(project()),
    )?;

    assert_eq!(left, vec![inst.id.clone()]);
    assert_eq!(world.stored(&inst.id)?.holders.len(), 0);
    assert_eq!(holder_ids(&world.stored(&other.id)?), vec![caller_key()]);
    assert_eq!(world.event_kinds(&inst.id), vec![EventKind::HolderLeft]);
    assert_eq!(world.event_kinds(&other.id), Vec::<EventKind>::new());
    assert_eq!(world.lock().project_count(&project()), 1);
    assert_eq!(world.lock().project_count(&other.key.project), 0);
    Ok(())
}

#[test]
fn leave_project_id_spans_checkouts_and_unlisted_services() -> TestResult {
    // `web` is held in WT, but the config now lists only `api`.
    let world = world(&[svc("api")], &[]);
    let mut web = running(&world, "web", WT, 1000)?;
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    let mut api = running(&world, "api", MAIN, 2000)?;
    hold(&world, &mut api, "sess-test", HolderKind::Agent)?;
    hold(&world, &mut api, "other", HolderKind::Agent)?;

    let mut left = leave(
        &world.deps(),
        MAIN.as_ref(),
        &hint(),
        Target::ProjectId(project()),
    )?;

    left.sort();
    let mut want = vec![web.id.clone(), api.id.clone()];
    want.sort();
    assert_eq!(left, want);
    assert_eq!(holder_ids(&world.stored(&api.id)?), vec![id_key("other")]);
    Ok(())
}

fn testdb() -> VariantName {
    VariantName("testdb".into())
}

/// A running `web` in MAIN, in variant `testdb`, held by the default caller.
#[track_caller]
fn variant_held_by_caller(world: &World, pid: u32) -> TestResult<Instance> {
    let mut inst = running_variant(world, "web", MAIN, pid, "testdb")?;
    hold(world, &mut inst, "sess-test", HolderKind::Agent)?;
    Ok(inst)
}

fn stopping(world: &World, inst: &Instance) -> TestResult<bool> {
    Ok(matches!(
        world.stored(&inst.id)?.state,
        InstanceState::Stopping { .. }
    ))
}

#[test]
fn stop_without_flag_takes_the_held_variant_instance() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = running(&world, "web", MAIN, 1000)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![in_testdb.id.clone()]);
    assert!(stopping(&world, &in_testdb)?);
    assert_eq!(world.stored(&default.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn stop_without_flag_and_no_hold_takes_the_default_slot_not_the_variant() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let in_testdb = running_variant(&world, "web", MAIN, 1000, "testdb")?;
    let default = running(&world, "web", MAIN, 2000)?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![default.id]);
    assert_eq!(world.stored(&in_testdb.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn stop_without_flag_takes_the_default_before_a_variant_when_the_caller_holds_both() -> TestResult {
    let world = world(&[svc("web")], &[]);
    // The variant instance is put first, so the store returns it first.
    let in_testdb = variant_held_by_caller(&world, 1000)?;
    let default = held_by_caller_and(&world, None)?;

    let report = stop(&world.deps(), &stop_req(MAIN, "web", None, false))?;

    assert_eq!(report.stopped, vec![default.id]);
    assert_eq!(world.stored(&in_testdb.id)?.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn stop_with_variant_takes_that_variant() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = running_variant(&world, "web", MAIN, 2000, "testdb")?;

    let report = stop(
        &world.deps(),
        &stop_req(MAIN, "web", Some(&testdb()), false),
    )?;

    assert_eq!(report.stopped, vec![in_testdb.id]);
    assert_eq!(
        world.stored(&default.id)?,
        default,
        "the held default instance is left as it is"
    );
    Ok(())
}

#[test]
fn stop_with_variant_finds_an_instance_whose_variant_is_not_in_the_config() -> TestResult {
    // The config has no variants at all: the instance is ad hoc.
    let world = world(&[svc("web")], &[]);
    let mut adhoc = variant_held_by_caller(&world, 1000)?;
    adhoc.variant_origin = VariantOrigin::AdHoc;
    world.store().put_instance(&adhoc)?;

    let report = stop(
        &world.deps(),
        &stop_req(MAIN, "web", Some(&testdb()), false),
    )?;

    assert_eq!(report.stopped, vec![adhoc.id]);
    Ok(())
}

#[test]
fn stop_with_unknown_variant_is_not_found() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    let err = expect_err(stop(
        &world.deps(),
        &stop_req(MAIN, "web", Some(&VariantName("nope".into())), false),
    ))?;

    assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    assert_eq!(err.exit_code(), 17);
    assert_eq!(world.stored(&default.id)?, default);
    assert_eq!(world.stored(&in_testdb.id)?, in_testdb);
    Ok(())
}

#[test]
fn leave_without_flag_drops_default_and_variant_claims_of_the_service() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;
    let mut api = running(&world, "api", MAIN, 3000)?;
    hold(&world, &mut api, "sess-test", HolderKind::Agent)?;

    let services = Target::Services {
        names: vec![name("web")],
        variant: None,
    };
    let mut left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    left.sort();
    let mut want = vec![default.id.clone(), in_testdb.id.clone()];
    want.sort();
    assert_eq!(left, want);
    assert_eq!(world.stored(&default.id)?.holders, Vec::<Claim>::new());
    assert_eq!(world.stored(&in_testdb.id)?.holders, Vec::<Claim>::new());
    assert_eq!(world.stored(&api.id)?.holders.len(), 1);
    Ok(())
}

#[test]
fn leave_with_variant_drops_only_that_claim() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    let services = Target::Services {
        names: vec![name("web")],
        variant: Some(testdb()),
    };
    let left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    assert_eq!(left, vec![in_testdb.id.clone()]);
    assert_eq!(world.stored(&in_testdb.id)?.holders, Vec::<Claim>::new());
    assert_eq!(world.stored(&default.id)?, default);
    Ok(())
}

#[test]
fn leave_with_unknown_variant_leaves_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    let services = Target::Services {
        names: vec![name("web")],
        variant: Some(VariantName("nope".into())),
    };
    let left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    assert_eq!(left, Vec::<InstanceId>::new());
    assert_eq!(world.stored(&default.id)?, default);
    assert_eq!(world.stored(&in_testdb.id)?, in_testdb);
    Ok(())
}

#[test]
fn leave_with_variant_works_for_an_ad_hoc_variant_that_the_config_lacks() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut adhoc = variant_held_by_caller(&world, 1000)?;
    adhoc.variant_origin = VariantOrigin::AdHoc;
    world.store().put_instance(&adhoc)?;

    let services = Target::Services {
        names: vec![name("web")],
        variant: Some(testdb()),
    };
    let left = leave(&world.deps(), MAIN.as_ref(), &hint(), services)?;

    assert_eq!(left, vec![adhoc.id]);
    Ok(())
}

fn note_text(inst: &Instance) -> Option<&str> {
    inst.holders
        .first()
        .and_then(|c| c.note.as_ref())
        .map(timeshare_domain::claim::Note::as_str)
}

#[test]
fn note_with_variant_sets_only_that_note() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    note(
        &world.deps(),
        &note_req(MAIN, &[name("web")], Some(&testdb()), Some("on testdb")),
    )?;

    assert_eq!(note_text(&world.stored(&in_testdb.id)?), Some("on testdb"));
    assert_eq!(note_text(&world.stored(&default.id)?), None);
    Ok(())
}

#[test]
fn note_without_flag_sets_the_note_on_every_instance_of_the_named_service() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let default = held_by_caller_and(&world, None)?;
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    note(
        &world.deps(),
        &note_req(MAIN, &[name("web")], None, Some("both")),
    )?;

    assert_eq!(note_text(&world.stored(&in_testdb.id)?), Some("both"));
    assert_eq!(note_text(&world.stored(&default.id)?), Some("both"));
    Ok(())
}

#[test]
fn note_with_unknown_variant_has_no_claim_to_annotate() -> TestResult {
    let world = world(&[svc("web")], &[]);
    variant_held_by_caller(&world, 2000)?;

    let err = expect_err(note(
        &world.deps(),
        &note_req(
            MAIN,
            &[name("web")],
            Some(&VariantName("nope".into())),
            Some("x"),
        ),
    ))?;

    assert_eq!(err, AppError::NotFound("no claim to annotate".into()));
    Ok(())
}

#[test]
fn note_with_variant_and_no_service_is_a_usage_error() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let in_testdb = variant_held_by_caller(&world, 2000)?;

    let err = expect_err(note(
        &world.deps(),
        &note_req(MAIN, &[], Some(&testdb()), Some("x")),
    ))?;

    assert!(matches!(err, AppError::Usage(_)), "{err:?}");
    assert_eq!(world.stored(&in_testdb.id)?, in_testdb);
    Ok(())
}
