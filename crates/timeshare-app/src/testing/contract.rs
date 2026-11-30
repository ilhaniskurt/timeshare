use super::TestResult;
use crate::ports::store::{StateStore, SupervisorRequest};
use std::collections::BTreeSet;
use std::path::PathBuf;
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
