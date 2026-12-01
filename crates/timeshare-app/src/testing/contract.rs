use super::TestResult;
use crate::ports::dev_runs::DevRunStore;
use crate::ports::logs::{LogPart, LogSink};
use crate::ports::store::{StateStore, StoreError, SupervisorRequest};
use std::collections::BTreeSet;
use std::path::PathBuf;
use timeshare_domain::dev_run::{DevRunEnd, DevRunId, DevRunLine, DevRunRecord, DevRunStep};
use timeshare_domain::ids::{Generation, InstanceId, InstanceKey, ProjectId, ServiceName};
use timeshare_domain::instance::StopReason;
use timeshare_domain::time::Timestamp;

/// The rules that every [`StateStore`] keeps for supervisor requests and bad ports.
/// `store` must be empty.
#[track_caller]
pub fn state_store_contract(store: &dyn StateStore) -> TestResult {
    requests_keep_a_pending_stop(store)?;
    bad_ports_expire(store)
}

fn stop() -> SupervisorRequest {
    SupervisorRequest::Stop {
        generation: Generation("g1".into()),
        reason: StopReason::Requested,
    }
}

fn restart(note: &str) -> SupervisorRequest {
    SupervisorRequest::Restart {
        generation: Generation("g1".into()),
        caps_off: BTreeSet::new(),
        by: None,
        note: Some(note.into()),
    }
}

#[track_caller]
fn requests_keep_a_pending_stop(store: &dyn StateStore) -> TestResult {
    let id: InstanceId = InstanceKey::new(
        ProjectId("app-00000000".into()),
        ServiceName("web".into()),
        PathBuf::from("/work/app"),
        0,
    )
    .id();

    store.put_request(&id, &stop())?;
    store.put_request(&id, &restart("late"))?;
    assert_eq!(store.take_request(&id)?, Some(stop()));
    assert_eq!(store.take_request(&id)?, None);

    store.put_request(&id, &restart("one"))?;
    store.put_request(&id, &restart("two"))?;
    assert_eq!(store.take_request(&id)?, Some(restart("two")));

    store.put_request(&id, &restart("three"))?;
    store.put_request(&id, &stop())?;
    assert_eq!(store.take_request(&id)?, Some(stop()));
    Ok(())
}

#[track_caller]
fn bad_ports_expire(store: &dyn StateStore) -> TestResult {
    assert_eq!(store.bad_ports(Timestamp(0))?, BTreeSet::new());
    store.add_bad_port(20001, Timestamp(100))?;
    store.add_bad_port(20002, Timestamp(200))?;

    assert_eq!(
        store.bad_ports(Timestamp(99))?,
        BTreeSet::from([20001, 20002])
    );
    assert_eq!(store.bad_ports(Timestamp(100))?, BTreeSet::from([20002]));
    assert_eq!(store.bad_ports(Timestamp(200))?, BTreeSet::new());
    Ok(())
}

const PROJECT: &str = "app-00000000";

fn run(id: &str, project: &str, created: u64) -> DevRunRecord {
    super::dev_run(id, project, Timestamp(created))
}

fn run_id(id: &str) -> DevRunId {
    DevRunId(id.into())
}

/// The rules that every [`DevRunStore`] keeps. `store` must be empty.
#[track_caller]
pub fn dev_run_store_contract(store: &dyn DevRunStore) -> TestResult {
    put_then_get(store)?;
    list_is_oldest_first(store)?;
    cancel_survives_a_put(store)?;
    cancel_needs_a_record(store)?;
    delete_is_idempotent(store)?;
    bad_ids_are_refused(store)
}

#[track_caller]
fn put_then_get(store: &dyn DevRunStore) -> TestResult {
    let project = ProjectId(PROJECT.into());
    assert_eq!(store.get(&project, &run_id("get-1"))?, None);

    let first = run("get-1", PROJECT, 5);
    store.put(&first)?;
    assert_eq!(store.get(&project, &first.id)?, Some(first.clone()));
    assert_eq!(store.get(&ProjectId("other-1".into()), &first.id)?, None);

    let next = DevRunRecord {
        history: vec![DevRunLine {
            service: ServiceName("web".into()),
            step: DevRunStep::Planned { waits_for: vec![] },
        }],
        end: Some((Timestamp(9), DevRunEnd::Cancelled)),
        ..first
    };
    store.put(&next)?;
    assert_eq!(store.get(&project, &next.id)?, Some(next));
    store.delete(&project, &run_id("get-1"))?;
    Ok(())
}

#[track_caller]
fn list_is_oldest_first(store: &dyn DevRunStore) -> TestResult {
    let project = ProjectId(PROJECT.into());
    let (c, a, b, tie) = (
        run("list-c", PROJECT, 30),
        run("list-a", PROJECT, 10),
        run("list-b", PROJECT, 20),
        run("list-aa", PROJECT, 20),
    );
    let elsewhere = run("list-z", "other-1", 1);
    for r in [&c, &a, &b, &tie, &elsewhere] {
        store.put(r)?;
    }

    assert_eq!(
        store.list(&project)?,
        vec![a.clone(), tie.clone(), b.clone(), c.clone()]
    );
    assert_eq!(store.list(&elsewhere.project)?, vec![elsewhere.clone()]);
    assert_eq!(store.list(&ProjectId("none-1".into()))?, vec![]);
    assert_eq!(
        store.list_all()?,
        vec![
            elsewhere.clone(),
            a.clone(),
            tie.clone(),
            b.clone(),
            c.clone()
        ]
    );
    for r in [&a, &b, &c, &tie, &elsewhere] {
        store.delete(&r.project, &r.id)?;
    }
    assert_eq!(store.list_all()?, vec![]);
    Ok(())
}

#[track_caller]
fn cancel_survives_a_put(store: &dyn DevRunStore) -> TestResult {
    let project = ProjectId(PROJECT.into());
    let record = run("cancel-1", PROJECT, 1);
    store.put(&record)?;
    assert!(!store.cancel_requested(&project, &record.id)?);

    store.request_cancel(&project, &record.id)?;
    store.put(&DevRunRecord {
        end: Some((Timestamp(2), DevRunEnd::Succeeded)),
        ..record.clone()
    })?;

    assert!(store.cancel_requested(&project, &record.id)?);
    assert!(!store.cancel_requested(&project, &run_id("cancel-2"))?);
    assert!(!store.cancel_requested(&ProjectId("other-1".into()), &record.id)?);
    store.request_cancel(&project, &record.id)?;
    assert!(store.cancel_requested(&project, &record.id)?);
    store.delete(&project, &record.id)?;
    Ok(())
}

#[track_caller]
fn delete_is_idempotent(store: &dyn DevRunStore) -> TestResult {
    let project = ProjectId(PROJECT.into());
    let keep = run("del-keep", PROJECT, 1);
    let gone = run("del-gone", PROJECT, 2);
    store.put(&keep)?;
    store.put(&gone)?;
    store.request_cancel(&project, &gone.id)?;
    store.request_cancel(&project, &keep.id)?;

    store.delete(&project, &gone.id)?;
    store.delete(&project, &gone.id)?;
    store.delete(&project, &run_id("never-existed"))?;

    assert_eq!(store.get(&project, &gone.id)?, None);
    assert!(!store.cancel_requested(&project, &gone.id)?);
    assert_eq!(store.get(&project, &keep.id)?, Some(keep.clone()));
    assert!(store.cancel_requested(&project, &keep.id)?);
    store.delete(&project, &keep.id)?;
    Ok(())
}

#[track_caller]
fn cancel_needs_a_record(store: &dyn DevRunStore) -> TestResult {
    let project = ProjectId(PROJECT.into());
    let id = run_id("early");

    store.request_cancel(&project, &id)?;
    assert!(!store.cancel_requested(&project, &id)?);

    store.put(&run("early", PROJECT, 1))?;
    assert!(
        !store.cancel_requested(&project, &id)?,
        "the early mark is gone"
    );
    store.request_cancel(&project, &id)?;
    assert!(store.cancel_requested(&project, &id)?);
    store.delete(&project, &id)?;
    Ok(())
}

#[track_caller]
fn bad_ids_are_refused(store: &dyn DevRunStore) -> TestResult {
    let refused = |result: Result<(), StoreError>, what: &str| {
        assert!(
            matches!(result, Err(StoreError::Io(_))),
            "{what}: {result:?}"
        );
    };
    let bad_projects = ["", ".", "..", "../x", "a/b", "a..b"];
    let bad_ids = ["", ".", "..", "../x", "a/b", "a..b", ".hidden"];
    for bad in bad_projects {
        let project = ProjectId(bad.into());
        let ok = run_id("ok");
        let what = format!("project {bad:?}");
        refused(store.put(&run("ok", bad, 1)), &what);
        refused(store.get(&project, &ok).map(drop), &what);
        refused(store.list(&project).map(drop), &what);
        refused(store.request_cancel(&project, &ok), &what);
        refused(store.cancel_requested(&project, &ok).map(drop), &what);
        refused(store.delete(&project, &ok), &what);
    }
    let project = ProjectId(PROJECT.into());
    for bad in bad_ids {
        let id = run_id(bad);
        let what = format!("id {bad:?}");
        refused(store.put(&run(bad, PROJECT, 1)), &what);
        refused(store.get(&project, &id).map(drop), &what);
        refused(store.request_cancel(&project, &id), &what);
        refused(store.cancel_requested(&project, &id).map(drop), &what);
        refused(store.delete(&project, &id), &what);
    }
    assert_eq!(store.list_all()?, vec![]);
    Ok(())
}

const MIB: usize = 1024 * 1024;

fn log_id(name: &str) -> InstanceId {
    InstanceId(name.into())
}

/// A log that was never written has two empty parts, and reading them is not an error.
#[track_caller]
pub fn log_parts_of_a_missing_log_are_empty(sink: &dyn LogSink) -> TestResult {
    let id = log_id("missing-log");
    for part in [LogPart::Rotated, LogPart::Current] {
        assert_eq!(sink.part_len(&id, part)?, 0);
        assert_eq!(sink.read_part(&id, part, 0, 100)?, Vec::<u8>::new());
        assert_eq!(sink.read_part(&id, part, 50, 100)?, Vec::<u8>::new());
    }
    Ok(())
}

/// After a rotation the old bytes are the rotated part and the current part starts again.
/// `rotate` makes the sink rotate the log of the given id, whatever that takes.
#[track_caller]
pub fn log_rotated_part_is_readable_after_rotation(
    sink: &dyn LogSink,
    rotate: &dyn Fn(&InstanceId) -> TestResult,
) -> TestResult {
    let id = log_id("rotating-log");
    sink.mark(&id, "one")?;
    sink.mark(&id, "two")?;
    assert_eq!(sink.part_len(&id, LogPart::Current)?, 8);
    assert_eq!(sink.part_len(&id, LogPart::Rotated)?, 0);

    rotate(&id)?;
    let rotated = sink.part_len(&id, LogPart::Rotated)?;
    assert!(rotated >= 8, "the rotated part holds the old log");
    assert_eq!(sink.part_len(&id, LogPart::Current)?, 0);
    assert_eq!(
        sink.read_part(&id, LogPart::Rotated, 0, 8)?,
        b"one\ntwo\n".to_vec()
    );
    assert_eq!(
        sink.read_part(&id, LogPart::Rotated, 4, 4)?,
        b"two\n".to_vec()
    );

    sink.mark(&id, "three")?;
    assert_eq!(sink.part_len(&id, LogPart::Current)?, 6);
    assert_eq!(
        sink.read_part(&id, LogPart::Current, 0, 100)?,
        b"three\n".to_vec()
    );
    assert_eq!(sink.part_len(&id, LogPart::Rotated)?, rotated);
    Ok(())
}

/// One read returns at most 1 MiB and at most `max` bytes; past the end it is empty.
#[track_caller]
pub fn log_read_part_caps_at_one_mib(sink: &dyn LogSink) -> TestResult {
    let id = log_id("big-log");
    sink.mark(&id, &"z".repeat(MIB + 9))?;
    let len = MIB as u64 + 10;
    assert_eq!(sink.part_len(&id, LogPart::Current)?, len);

    let first = sink.read_part(&id, LogPart::Current, 0, 2 * MIB)?;
    assert_eq!(first.len(), MIB);
    assert!(first.iter().all(|b| *b == b'z'));
    let rest = sink.read_part(&id, LogPart::Current, MIB as u64, 2 * MIB)?;
    assert_eq!(rest.len(), 10);
    assert_eq!(rest.last(), Some(&b'\n'));
    assert_eq!(
        sink.read_part(&id, LogPart::Current, 0, 5)?,
        b"zzzzz".to_vec()
    );
    assert_eq!(
        sink.read_part(&id, LogPart::Current, len, 10)?,
        Vec::<u8>::new()
    );
    assert_eq!(
        sink.read_part(&id, LogPart::Current, len + 99, 10)?,
        Vec::<u8>::new()
    );
    assert_eq!(
        sink.read_part(&id, LogPart::Current, 0, 0)?,
        Vec::<u8>::new()
    );
    Ok(())
}
