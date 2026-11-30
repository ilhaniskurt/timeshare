use super::TestResult;
use crate::ports::dev_runs::DevRunStore;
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
