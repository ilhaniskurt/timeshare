#![cfg(feature = "testing")]
//! `events` and the text the hook shows.

mod common;

use common::{MAIN, hold, project, running, running_variant, svc, world};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use timeshare_app::ports::events::EventLog;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{FakeSessions, TestResult, World};
use timeshare_app::usecases::events::{events, events_context, events_text};
use timeshare_domain::event::{Event, EventKind, NewEvent};
use timeshare_domain::ids::{CapabilityName, InstanceId, ProjectId, SessionId};
use timeshare_domain::instance::{Instance, ReadinessOutcome, StopReason};
use timeshare_domain::session::{HolderKind, SessionKey};
use timeshare_domain::time::Timestamp;

fn hint() -> CallerHint {
    CallerHint::default()
}

fn other_key() -> SessionKey {
    SessionKey::Id(SessionId("s-ab12".into()))
}

/// Appends an event on `inst`, by `actor` (a key and label) or by nobody.
#[track_caller]
fn append(
    world: &World,
    inst: &Instance,
    actor: Option<(SessionKey, &str)>,
    kind: EventKind,
) -> TestResult<u64> {
    Ok(world.events().append(NewEvent {
        at: world.deps().clock.now(),
        project: inst.key.project.clone(),
        instance: inst.id.clone(),
        service: inst.key.service.clone(),
        actor: actor.map(|(k, l)| (k, l.to_owned())),
        kind,
    })?)
}

#[track_caller]
fn by_other(world: &World, inst: &Instance, kind: EventKind) -> TestResult<u64> {
    append(world, inst, Some((other_key(), "s-ab12")), kind)
}

/// A running `web` in MAIN that the default caller holds.
#[track_caller]
fn held(world: &World, service: &str, pid: u32) -> TestResult<Instance> {
    let mut inst = running(world, service, MAIN, pid)?;
    hold(world, &mut inst, "sess-test", HolderKind::Agent)?;
    Ok(inst)
}

#[track_caller]
fn cursor(world: &World, inst: &Instance) -> TestResult<u64> {
    let stored = world
        .store()
        .instance(&inst.id)?
        .ok_or("the instance is not stored")?;
    Ok(stored.holders[0].event_cursor)
}

fn seqs(evs: &[Event]) -> Vec<u64> {
    evs.iter().map(|e| e.seq).collect()
}

#[test]
fn events_unseen_advances_cursor_and_is_silent_after() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world, "web", 1000)?;
    let first = by_other(&world, &inst, EventKind::Restarted { note: None })?;
    let second = by_other(&world, &inst, EventKind::Crashed { code: Some(1) })?;
    world.store().require_project_lock(world.lock());

    let got = events(&world.deps(), &hint(), true)?;

    assert_eq!(seqs(&got), vec![first, second]);
    assert_eq!(cursor(&world, &inst)?, second);
    assert_eq!(world.lock().project_count(&project()), 1);

    // A second call finds nothing: no write, no lock (the hook runs after every tool call).
    let puts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&puts);
    world.store().on_put_instance(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(events(&world.deps(), &hint(), true)?, vec![]);
    assert_eq!(puts.load(Ordering::SeqCst), 0);
    assert_eq!(world.lock().project_count(&project()), 1);

    // New events are read from the new cursor.
    let third = by_other(&world, &inst, EventKind::HolderJoined)?;
    assert_eq!(seqs(&events(&world.deps(), &hint(), true)?), vec![third]);
    assert_eq!(cursor(&world, &inst)?, third);
    Ok(())
}

#[test]
fn events_unseen_starts_from_each_claims_cursor() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let mut web = held(&world, "web", 1000)?;
    let api = held(&world, "api", 1010)?;
    by_other(&world, &web, EventKind::Started)?;
    let web_new = by_other(&world, &web, EventKind::Restarted { note: None })?;
    let api_new = by_other(&world, &api, EventKind::Started)?;
    web.holders[0].event_cursor = 1;
    world.store().put_instance(&web)?;

    let got = events(&world.deps(), &hint(), true)?;

    assert_eq!(seqs(&got), vec![web_new, api_new]);
    // The cursors never go back: both claims now sit at the last event read.
    assert_eq!(cursor(&world, &web)?, api_new);
    assert_eq!(cursor(&world, &api)?, api_new);
    Ok(())
}

#[test]
fn events_exclude_own_actions() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world, "web", 1000)?;
    let me = FakeSessions::default_caller().key();
    append(
        &world,
        &inst,
        Some((me, "test")),
        EventKind::NoteChanged { note: None },
    )?;
    let theirs = by_other(&world, &inst, EventKind::HolderLeft)?;
    // An event with no actor (a supervisor's) is shown.
    let system = append(&world, &inst, None, EventKind::Crashed { code: None })?;

    let unseen = events(&world.deps(), &hint(), true)?;

    assert_eq!(seqs(&unseen), vec![theirs, system]);
    Ok(())
}

#[test]
fn events_only_cover_instances_the_caller_holds() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let web = held(&world, "web", 1000)?;
    let api = running(&world, "api", MAIN, 1010)?;
    let mine = by_other(&world, &web, EventKind::Started)?;
    by_other(&world, &api, EventKind::Started)?;

    let got = events(&world.deps(), &hint(), false)?;

    assert_eq!(seqs(&got), vec![mine]);
    Ok(())
}

#[test]
fn events_without_unseen_return_the_last_50_and_keep_cursors() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world, "web", 1000)?;
    for _ in 0..60 {
        by_other(&world, &inst, EventKind::HolderJoined)?;
    }

    let got = events(&world.deps(), &hint(), false)?;

    assert_eq!(got.len(), 50);
    assert_eq!(got[0].seq, 11);
    assert_eq!(got[49].seq, 60);
    assert_eq!(cursor(&world, &inst)?, 0);
    assert_eq!(world.lock().project_count(&project()), 0);
    Ok(())
}

#[test]
fn events_without_claims_do_not_read_the_log() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = running(&world, "web", MAIN, 1000)?;
    by_other(&world, &inst, EventKind::Started)?;
    world
        .events()
        .fail_next(StoreError::Io("must not be read".into()));

    assert_eq!(events(&world.deps(), &hint(), true)?, vec![]);
    assert_eq!(events(&world.deps(), &hint(), false)?, vec![]);
    Ok(())
}

fn urls(inst: &Instance, url: &str) -> BTreeMap<InstanceId, String> {
    BTreeMap::from([(inst.id.clone(), url.to_owned())])
}

fn event(inst: &Instance, seq: u64, actor: Option<&str>, kind: EventKind) -> Event {
    Event {
        seq,
        at: Timestamp(1_700_000_000_000),
        project: inst.key.project.clone(),
        instance: inst.id.clone(),
        service: inst.key.service.clone(),
        actor: actor.map(|l| (other_key(), l.to_owned())),
        kind,
    }
}

#[test]
fn events_context_text_exact() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let api = running(&world, "api", MAIN, 1000)?;
    let evs = vec![
        event(
            &api,
            1,
            Some("s-ab12"),
            EventKind::Restarted {
                note: Some("editing map SSE endpoint".into()),
            },
        ),
        event(&api, 2, None, EventKind::Crashed { code: Some(1) }),
    ];

    let text = events_context(
        &evs,
        &urls(&api, "https://localhost:7078"),
        &BTreeMap::new(),
    )
    .ok_or("no events text")?;

    assert_eq!(
        text,
        "[timeshare] api (https://localhost:7078): restarted by s-ab12 (\"editing map SSE endpoint\"). Wait for \"ready\" before treating failed requests as bugs.\n\
         [timeshare] api crashed (exit 1). Log tail: timeshare logs api -n 50"
    );
    Ok(())
}

#[test]
fn events_context_is_none_when_empty() {
    assert_eq!(
        events_context(&[], &BTreeMap::new(), &BTreeMap::new()),
        None
    );
}

/// One event of every kind, each with its actor.
fn every_kind() -> Vec<(Option<&'static str>, EventKind)> {
    let db = CapabilityName("db".into());
    vec![
        (None, EventKind::Started),
        (
            None,
            EventKind::Ready {
                outcome: ReadinessOutcome::Answered,
            },
        ),
        (
            None,
            EventKind::Ready {
                outcome: ReadinessOutcome::Listening,
            },
        ),
        (
            None,
            EventKind::Ready {
                outcome: ReadinessOutcome::TimedOut,
            },
        ),
        (None, EventKind::Restarted { note: None }),
        (Some("s-ab12"), EventKind::Restarted { note: None }),
        (None, EventKind::Crashed { code: None }),
        (
            None,
            EventKind::Stopped {
                reason: StopReason::LingerEnded,
            },
        ),
        (
            None,
            EventKind::Stopped {
                reason: StopReason::CapabilityEvicted,
            },
        ),
        (None, EventKind::CapabilityGranted { cap: db.clone() }),
        (
            None,
            EventKind::CapabilityTaken {
                cap: db.clone(),
                to: InstanceId("worker.1".into()),
            },
        ),
        (None, EventKind::CapabilitySlotFreed { cap: db }),
        (Some("s-ab12"), EventKind::HolderJoined),
        (Some("s-ab12"), EventKind::HolderLeft),
        (
            Some("s-ab12"),
            EventKind::NoteChanged {
                note: Some("fixing SSE".into()),
            },
        ),
        (Some("s-ab12"), EventKind::NoteChanged { note: None }),
        (
            None,
            EventKind::Lingering {
                until: Timestamp(1_700_000_600_000),
            },
        ),
    ]
}

#[test]
fn events_context_renders_every_kind() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let api = running(&world, "api", MAIN, 1000)?;
    let kinds = every_kind();
    let evs: Vec<Event> = kinds
        .into_iter()
        .enumerate()
        .map(|(i, (actor, kind))| event(&api, i as u64 + 1, actor, kind))
        .collect();

    let text =
        events_context(&evs, &urls(&api, "http://u"), &BTreeMap::new()).ok_or("no events text")?;

    let ready = "Wait for \"ready\" before treating failed requests as bugs.";
    let want = [
        "[timeshare] api (http://u): started.".to_owned(),
        "[timeshare] api (http://u): ready (answered).".to_owned(),
        "[timeshare] api (http://u): listening but not answering.".to_owned(),
        "[timeshare] api (http://u): did not become ready (timed out).".to_owned(),
        format!("[timeshare] api (http://u): restarted. {ready}"),
        format!("[timeshare] api (http://u): restarted by s-ab12. {ready}"),
        "[timeshare] api crashed. Log tail: timeshare logs api -n 50".to_owned(),
        "[timeshare] api (http://u): stopped (linger ended).".to_owned(),
        "[timeshare] api (http://u): stopped (capability evicted).".to_owned(),
        "[timeshare] api (http://u): capability db granted.".to_owned(),
        "[timeshare] api (http://u): capability db taken by worker.1.".to_owned(),
        "[timeshare] api (http://u): capability db slot freed.".to_owned(),
        "[timeshare] api (http://u): s-ab12 joined.".to_owned(),
        "[timeshare] api (http://u): s-ab12 left.".to_owned(),
        "[timeshare] api (http://u): s-ab12 note: \"fixing SSE\".".to_owned(),
        "[timeshare] api (http://u): s-ab12 cleared their note.".to_owned(),
        "[timeshare] api (http://u): no holders; lingering until 22:23 UTC.".to_owned(),
    ]
    .join("\n");
    assert_eq!(text, want);
    Ok(())
}

#[test]
fn events_context_without_a_known_url_omits_it() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let api = running(&world, "api", MAIN, 1000)?;

    let text = events_context(
        &[event(&api, 1, None, EventKind::Started)],
        &BTreeMap::new(),
        &BTreeMap::new(),
    );

    assert_eq!(text.ok_or("no events text")?, "[timeshare] api: started.");
    Ok(())
}

#[test]
fn events_context_keeps_the_most_recent_20_lines() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let api = running(&world, "api", MAIN, 1000)?;
    let evs: Vec<Event> = (1..=25)
        .map(|i| event(&api, i, Some(&format!("s-{i:02}")), EventKind::HolderJoined))
        .collect();

    let text = events_context(&evs, &BTreeMap::new(), &BTreeMap::new()).ok_or("no events text")?;

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 21);
    assert_eq!(lines[0], "[timeshare] … 5 earlier (timeshare events)");
    assert_eq!(lines[1], "[timeshare] api: s-06 joined.");
    assert_eq!(lines[20], "[timeshare] api: s-25 joined.");
    Ok(())
}

#[test]
fn quiet_hook_ignores_unrelated_events() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let web = held(&world, "web", 1000)?;
    let api = running(&world, "api", MAIN, 1010)?;
    let first = by_other(&world, &web, EventKind::Started)?;
    assert_eq!(seqs(&events(&world.deps(), &hint(), true)?), vec![first]);
    assert_eq!(world.lock().project_count(&project()), 1);

    let puts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&puts);
    world.store().on_put_instance(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    // An unheld instance of the same project, and an instance of another project.
    by_other(&world, &api, EventKind::Started)?;
    let mut elsewhere = api;
    elsewhere.key.project = ProjectId("other-00000001".into());
    elsewhere.id = elsewhere.key.id();
    by_other(&world, &elsewhere, EventKind::Started)?;

    for _ in 0..2 {
        assert_eq!(events(&world.deps(), &hint(), true)?, vec![]);
    }

    assert_eq!(puts.load(Ordering::SeqCst), 0);
    assert_eq!(world.lock().project_count(&project()), 1);
    assert_eq!(world.lock().project_count(&elsewhere.key.project), 0);
    Ok(())
}

#[test]
fn events_unseen_returns_200_at_a_time() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let inst = held(&world, "web", 1000)?;
    for _ in 0..450 {
        by_other(&world, &inst, EventKind::HolderJoined)?;
    }

    let one = events(&world.deps(), &hint(), true)?;
    assert_eq!((one.len(), one[0].seq, one[199].seq), (200, 1, 200));
    assert_eq!(cursor(&world, &inst)?, 200);

    let two = events(&world.deps(), &hint(), true)?;
    assert_eq!((two.len(), two[0].seq, two[199].seq), (200, 201, 400));

    let three = events(&world.deps(), &hint(), true)?;
    assert_eq!((three.len(), three[0].seq, three[49].seq), (50, 401, 450));
    assert_eq!(events(&world.deps(), &hint(), true)?, vec![]);
    Ok(())
}

#[test]
fn a_crashed_event_of_a_variant_instance_names_the_variant_in_the_log_command() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let api = running_variant(&world, "api", MAIN, 1000, "testdb")?;
    let evs = vec![event(&api, 1, None, EventKind::Crashed { code: Some(2) })];

    let text = events_text(&world.deps(), &evs).ok_or("no events text")?;

    assert_eq!(
        text,
        "[timeshare] api (variant testdb) crashed (exit 2). Log tail: timeshare logs api --variant testdb -n 50"
    );
    Ok(())
}

#[test]
fn a_crashed_event_of_a_default_instance_has_no_variant_in_events_text() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let api = running(&world, "api", MAIN, 1000)?;
    let evs = vec![event(&api, 1, None, EventKind::Crashed { code: Some(2) })];

    let text = events_text(&world.deps(), &evs).ok_or("no events text")?;

    assert_eq!(
        text,
        "[timeshare] api crashed (exit 2). Log tail: timeshare logs api -n 50"
    );
    Ok(())
}

#[test]
fn unseen_events_of_an_older_schema_instance_are_returned_without_a_cursor_write() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let web = held(&world, "web", 1000)?;
    by_other(&world, &web, EventKind::Started)?;
    world.store().mark_older_schema_record(&web.id);
    let before = world.stored(&web.id)?;

    let out = events(&world.deps(), &hint(), true)?;

    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(
        world.stored(&web.id)?,
        before,
        "the old record is not written"
    );
    Ok(())
}

#[test]
fn another_store_error_on_the_cursor_write_still_fails() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let web = held(&world, "web", 1000)?;
    by_other(&world, &web, EventKind::Started)?;
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    let result = events(&world.deps(), &hint(), true);

    assert!(result.is_err(), "{result:?}");
    Ok(())
}
