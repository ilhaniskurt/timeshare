//! The JSON state store on a real temp directory.

mod common;

use common::{names, read_json};

use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use timeshare_app::ports::store::{StateStore, StoreError, SupervisorRequest};
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::ids::{
    Generation, InstanceId, InstanceKey, ProjectId, ServiceName, SessionId,
};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::session::{Session, SessionKey};
use timeshare_domain::time::Timestamp;
use timeshare_infra::{JsonStateStore, SchemaPolicy};

fn instance(ordinal: u16) -> Instance {
    let key = InstanceKey {
        project: ProjectId("app-00000000".into()),
        service: ServiceName("web".into()),
        checkout: PathBuf::from("/work/app"),
        ordinal,
        variant: None,
    };
    Instance {
        generation: Generation("g1".into()),
        state: InstanceState::Starting,
        ..testing::instance(key, Timestamp(1))
    }
}

fn session(pid: u32) -> Session {
    let key = SessionKey::Anchor {
        pid,
        start_ticks: 7,
        boot_id: "boot".into(),
    };
    Session {
        session_id: SessionId("s1".into()),
        last_command_at: Timestamp(4),
        ..testing::session(key, Timestamp(3))
    }
}

#[track_caller]
fn store() -> TestResult<(TempDir, JsonStateStore)> {
    let dir = tempfile::tempdir()?;
    let store = JsonStateStore::new(dir.path().to_path_buf());
    Ok((dir, store))
}

#[track_caller]
fn file_name(path: &Path) -> TestResult<String> {
    let name = path.file_name().ok_or("the path has no file name")?;
    Ok(name
        .to_str()
        .ok_or("the file name is not UTF-8")?
        .to_owned())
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

#[test]
fn instance_round_trip_with_schema_version() -> TestResult {
    let (dir, store) = store()?;
    let inst = instance(0);
    assert_eq!(store.instance(&inst.id)?, None);
    assert_eq!(store.instances()?, vec![]);

    store.put_instance(&inst)?;

    assert_eq!(store.instance(&inst.id)?, Some(inst.clone()));
    assert_eq!(store.instances()?, vec![inst.clone()]);
    let raw = read_json(&dir.path().join(format!("instances/{}.json", inst.id.0)))?;
    assert_eq!(raw["schema"], 2);
    assert_eq!(raw["value"]["port"], 20000);

    store.delete_instance(&inst.id)?;
    store.delete_instance(&inst.id)?;
    assert_eq!(store.instance(&inst.id)?, None);
    Ok(())
}

#[test]
fn instances_list_every_file_in_order() -> TestResult {
    let (_dir, store) = store()?;
    store.put_instance(&instance(2))?;
    store.put_instance(&instance(0))?;
    let ordinals: Vec<u16> = store.instances()?.iter().map(|i| i.key.ordinal).collect();
    assert_eq!(ordinals, vec![0, 2]);
    Ok(())
}

#[test]
fn rejects_future_schema() -> TestResult {
    let (dir, store) = store()?;
    let id = instance(0).id;
    fs::create_dir_all(dir.path().join("instances"))?;
    let path = dir.path().join(format!("instances/{}.json", id.0));
    fs::write(&path, r#"{"schema":3,"value":{}}"#)?;

    assert_eq!(
        store.instance(&id),
        Err(StoreError::Schema { found: 3, ours: 2 })
    );
    assert_eq!(
        store.instances(),
        Err(StoreError::Schema { found: 3, ours: 2 })
    );

    fs::write(
        dir.path().join("ports.bad.json"),
        r#"{"schema":9,"value":{}}"#,
    )?;
    // The marks of a newer build read as none, and are never overwritten.
    assert_eq!(store.bad_ports(Timestamp(0))?, BTreeSet::new());
    assert_eq!(
        store.add_bad_port(20001, Timestamp(5)),
        Err(StoreError::Schema { found: 9, ours: 2 })
    );
    Ok(())
}

#[test]
fn put_instance_refuses_to_overwrite_a_newer_schema() -> TestResult {
    let (dir, store) = store()?;
    let inst = instance(0);
    let path = dir.path().join(format!("instances/{}.json", inst.id.0));
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    let newer = r#"{"schema":3,"value":{"future":true}}"#;
    fs::write(&path, newer)?;

    assert_eq!(
        store.put_instance(&inst),
        Err(StoreError::Schema { found: 3, ours: 2 })
    );
    assert_eq!(fs::read_to_string(&path)?, newer);
    assert_eq!(
        names(&dir.path().join("instances"))?.len(),
        1,
        "no temp file"
    );

    // A corrupt file is replaced.
    fs::write(&path, "{broken")?;
    store.put_instance(&inst)?;
    assert_eq!(store.instance(&inst.id)?, Some(inst));
    Ok(())
}

#[test]
fn put_session_refuses_to_overwrite_a_newer_schema() -> TestResult {
    let (dir, store) = store()?;
    let s = session(42);
    store.put_session(&s)?;
    let sessions = dir.path().join("sessions");
    let path = sessions.join(&names(&sessions)?[0]);
    let newer = r#"{"schema":3,"value":{"future":true}}"#;
    fs::write(&path, newer)?;

    assert_eq!(
        store.put_session(&s),
        Err(StoreError::Schema { found: 3, ours: 2 })
    );
    assert_eq!(fs::read_to_string(&path)?, newer);
    assert_eq!(names(&sessions)?.len(), 1, "no temp file");

    // A corrupt file is replaced.
    fs::write(&path, "{broken")?;
    store.put_session(&s)?;
    assert_eq!(store.session(&s.key)?, Some(s));
    Ok(())
}

#[test]
fn a_stop_request_refuses_to_overwrite_a_newer_schema() -> TestResult {
    let (dir, store) = store()?;
    let id = instance(0).id;
    let path = dir.path().join(format!("requests/{}.json", id.0));
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    let newer = r#"{"schema":3,"value":{"future":true}}"#;
    fs::write(&path, newer)?;

    for request in [stop(), restart("r")] {
        assert_eq!(
            store.put_request(&id, &request),
            Err(StoreError::Schema { found: 3, ours: 2 })
        );
        assert_eq!(fs::read_to_string(&path)?, newer);
    }
    Ok(())
}

#[test]
fn corrupt_file_is_an_io_error() -> TestResult {
    let (dir, store) = store()?;
    let id = instance(0).id;
    fs::create_dir_all(dir.path().join("instances"))?;
    fs::write(
        dir.path().join(format!("instances/{}.json", id.0)),
        "{not json",
    )?;
    assert!(matches!(store.instance(&id), Err(StoreError::Io(_))));
    Ok(())
}

/// A good instance, a corrupt one, one with a future schema, and the same for sessions.
#[track_caller]
fn store_with_bad_files() -> TestResult<(TempDir, JsonStateStore, Instance, Session)> {
    let (dir, store) = store()?;
    let good = instance(0);
    store.put_instance(&good)?;
    let inst_dir = dir.path().join("instances");
    fs::write(inst_dir.join("corrupt.json"), "{not json")?;
    fs::write(inst_dir.join("future.json"), r#"{"schema":3,"value":{}}"#)?;
    fs::write(
        inst_dir.join("wrong-shape.json"),
        r#"{"schema":2,"value":[]}"#,
    )?;
    let ok = session(1);
    store.put_session(&ok)?;
    fs::write(dir.path().join("sessions/bad.json"), "")?;
    Ok((dir, store, good, ok))
}

#[test]
fn scans_refuse_a_file_with_another_schema() -> TestResult {
    let (_dir, store, _good, _ok) = store_with_bad_files()?;
    assert_eq!(
        store.instances(),
        Err(StoreError::Schema { found: 3, ours: 2 })
    );
    Ok(())
}

#[test]
fn schema_0_never_existed_and_is_refused() -> TestResult {
    let (dir, store) = store()?;
    store.put_session(&session(1))?;
    fs::write(
        dir.path().join("sessions/old.json"),
        r#"{"schema":0,"value":{}}"#,
    )?;
    assert_eq!(
        store.sessions(),
        Err(StoreError::Schema { found: 0, ours: 2 })
    );
    Ok(())
}

#[test]
fn a_lenient_store_skips_another_schema() -> TestResult {
    let (dir, _store, good, ok) = store_with_bad_files()?;
    let lenient = JsonStateStore::with_policy(dir.path().to_path_buf(), SchemaPolicy::Skip);
    assert_eq!(lenient.instances()?, vec![good]);
    assert_eq!(lenient.sessions()?, vec![ok]);
    assert_eq!(lenient.unreadable()?.len(), 4);
    Ok(())
}

#[test]
fn other_schema_instances_lists_each_file_with_its_schema() -> TestResult {
    let (dir, store, _good, _ok) = store_with_bad_files()?;
    let expected = vec![(dir.path().join("instances/future.json"), 3)];
    assert_eq!(store.other_schema_instances()?, expected);
    let lenient = JsonStateStore::with_policy(dir.path().to_path_buf(), SchemaPolicy::Skip);
    assert_eq!(lenient.other_schema_instances()?, expected);
    let (_clean_dir, clean) = self::store()?;
    assert_eq!(clean.other_schema_instances()?, vec![]);
    Ok(())
}

#[test]
fn scans_skip_hidden_and_non_json_files() -> TestResult {
    let (dir, store) = store()?;
    let good = instance(0);
    store.put_instance(&good)?;
    let inst_dir = dir.path().join("instances");
    let written = inst_dir.join(format!("{}.json", good.id.0));
    fs::copy(&written, inst_dir.join(".copy.json"))?;
    fs::copy(&written, inst_dir.join("copy.json.tmp"))?;
    fs::copy(&written, inst_dir.join("copy.txt"))?;

    assert_eq!(store.instances()?, vec![good]);
    assert_eq!(store.unreadable()?, vec![]);
    Ok(())
}

#[test]
fn scans_skip_corrupt_files() -> TestResult {
    let (dir, store, good, ok) = store_with_bad_files()?;
    fs::remove_file(dir.path().join("instances/future.json"))?;

    assert_eq!(store.instances()?, vec![good]);
    assert_eq!(store.sessions()?, vec![ok]);
    Ok(())
}

#[test]
fn unreadable_lists_skipped_files() -> TestResult {
    let (dir, store, _good, _ok) = store_with_bad_files()?;
    assert_eq!(store.unreadable()?.len(), 4);

    let mut skipped: BTreeMap<String, String> = BTreeMap::new();
    for (path, why) in store.unreadable()? {
        skipped.insert(file_name(&path)?, why);
    }
    assert_eq!(
        skipped["future.json"],
        "state file has unknown schema version 3"
    );
    assert!(
        skipped["corrupt.json"].contains("key must be a string"),
        "{skipped:?}"
    );
    assert!(
        !skipped["corrupt.json"].contains(dir.path().to_str().ok_or("the temp dir is not UTF-8")?)
    );
    assert!(skipped.contains_key("wrong-shape.json"));
    assert!(skipped.contains_key("bad.json"));

    let (_clean_dir, clean) = self::store()?;
    assert_eq!(clean.unreadable()?, vec![]);
    Ok(())
}

#[test]
fn a_single_getter_still_reports_its_own_bad_file() -> TestResult {
    let (dir, store, _good, _ok) = store_with_bad_files()?;
    fs::write(
        dir.path()
            .join(format!("instances/{}.json", instance(5).id.0)),
        r#"{"schema":3,"value":{}}"#,
    )?;
    assert_eq!(
        store.instance(&instance(5).id),
        Err(StoreError::Schema { found: 3, ours: 2 })
    );
    Ok(())
}

#[test]
fn atomic_write_leaves_no_temp_on_success() -> TestResult {
    let (dir, store) = store()?;
    let inst = instance(0);
    store.put_instance(&inst)?;
    store.put_instance(&inst)?;
    store.put_request(&inst.id, &stop())?;
    store.add_bad_port(20001, Timestamp(10))?;

    assert_eq!(
        names(&dir.path().join("instances"))?,
        vec![format!("{}.json", inst.id.0)]
    );
    assert_eq!(names(&dir.path().join("requests"))?.len(), 1);
    assert_eq!(
        names(dir.path())?,
        vec!["instances", "ports.bad.json", "requests"]
    );
    Ok(())
}

#[test]
fn failed_write_removes_its_temp_file() -> TestResult {
    let (dir, store) = store()?;
    let inst = instance(0);
    // A directory where the file belongs makes the final rename fail.
    let target = dir.path().join(format!("instances/{}.json", inst.id.0));
    fs::create_dir_all(target.join("blocker"))?;

    assert!(matches!(store.put_instance(&inst), Err(StoreError::Io(_))));

    assert_eq!(
        names(&dir.path().join("instances"))?,
        vec![format!("{}.json", inst.id.0)]
    );
    Ok(())
}

#[test]
fn session_round_trip_under_hashed_name() -> TestResult {
    let (dir, store) = store()?;
    let s = session(42);
    assert_eq!(store.session(&s.key)?, None);

    store.put_session(&s)?;

    assert_eq!(store.session(&s.key)?, Some(s.clone()));
    assert_eq!(store.sessions()?, vec![s.clone()]);
    let files = names(&dir.path().join("sessions"))?;
    assert_eq!(files.len(), 1);
    let stem = files[0]
        .strip_suffix(".json")
        .ok_or("the session file has no .json suffix")?;
    assert_eq!(stem.len(), 64);
    assert!(stem.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        read_json(&dir.path().join("sessions").join(&files[0]))?["schema"],
        2
    );

    store.delete_session(&s.key)?;
    store.delete_session(&s.key)?;
    assert_eq!(store.sessions()?, vec![]);
    Ok(())
}

#[test]
fn session_file_with_a_removed_field_still_loads() -> TestResult {
    let (dir, store) = store()?;
    let s = session(42);
    store.put_session(&s)?;
    let sessions = dir.path().join("sessions");
    let path = sessions.join(&names(&sessions)?[0]);
    let mut raw = read_json(&path)?;
    for old in [json!(null), json!(1234)] {
        raw["value"]["critical_until"] = old;
        fs::write(&path, raw.to_string())?;
        assert_eq!(store.session(&s.key)?, Some(s.clone()));
    }
    Ok(())
}

#[test]
fn request_take_removes_file() -> TestResult {
    let (dir, store) = store()?;
    let id = instance(0).id;
    assert_eq!(store.take_request(&id)?, None);

    store.put_request(&id, &restart("a"))?;
    let path = dir.path().join(format!("requests/{}.json", id.0));
    assert_eq!(read_json(&path)?["schema"], 2);

    assert_eq!(store.take_request(&id)?, Some(restart("a")));
    assert!(!path.exists());
    assert_eq!(store.take_request(&id)?, None);
    Ok(())
}

#[test]
fn json_store_keeps_the_state_store_contract() -> TestResult {
    let (_dir, store) = store()?;
    testing::state_store_contract(&store)
}

#[test]
fn purge_bad_ports_removes_expired_entries_from_the_file() -> TestResult {
    let (dir, store) = store()?;
    store.purge_bad_ports(Timestamp(0))?;
    assert!(!dir.path().join("ports.bad.json").exists());
    store.add_bad_port(20001, Timestamp(100))?;
    store.add_bad_port(20002, Timestamp(200))?;

    store.purge_bad_ports(Timestamp(100))?;

    let raw = read_json(&dir.path().join("ports.bad.json"))?;
    assert_eq!(raw, json!({"schema": 2, "value": {"20002": 200}}));
    Ok(())
}

#[test]
fn project_dir_is_created_under_projects() -> TestResult {
    let (dir, store) = store()?;
    let p = ProjectId("app-00000000".into());
    let path = store.ensure_project_dir(&p)?;
    assert_eq!(path, dir.path().join("projects/app-00000000"));
    assert!(path.is_dir());
    assert_eq!(store.root(), dir.path());
    Ok(())
}

#[test]
fn ensure_project_dir_reports_a_directory_that_cannot_be_created() -> TestResult {
    let (dir, store) = store()?;
    fs::write(dir.path().join("projects"), "a file, not a directory")?;

    let result = store.ensure_project_dir(&ProjectId("app-00000000".into()));

    assert!(matches!(result, Err(StoreError::Io(_))), "{result:?}");
    Ok(())
}

#[test]
fn ensure_project_dir_rejects_an_id_that_escapes_the_directory() -> TestResult {
    let (dir, store) = store()?;

    let result = store.ensure_project_dir(&ProjectId("../evil".into()));

    assert_eq!(result, Err(StoreError::Io("unsafe id '../evil'".into())));
    assert!(!dir.path().join("projects").exists());
    Ok(())
}

#[test]
fn ids_that_escape_the_directory_are_rejected() -> TestResult {
    let (dir, store) = store()?;
    let bad = InstanceId("../evil".into());
    assert!(matches!(store.instance(&bad), Err(StoreError::Io(_))));
    assert!(matches!(
        store.delete_instance(&bad),
        Err(StoreError::Io(_))
    ));
    assert!(matches!(store.take_request(&bad), Err(StoreError::Io(_))));
    assert!(matches!(
        store.put_request(&InstanceId("a/b".into()), &stop()),
        Err(StoreError::Io(_))
    ));
    assert!(!dir.path().join("evil.json").exists());
    Ok(())
}

#[test]
fn stop_overwrites_corrupt_pending_request() -> TestResult {
    let (dir, store) = store()?;
    let id = instance(0).id;
    fs::create_dir_all(dir.path().join("requests"))?;
    let path = dir.path().join(format!("requests/{}.json", id.0));
    fs::write(&path, "garbage")?;

    store.put_request(&id, &stop())?;

    assert_eq!(store.take_request(&id)?, Some(stop()));
    // A restart also replaces a pending file that holds no readable Stop.
    fs::write(&path, "garbage")?;
    store.put_request(&id, &restart("r"))?;
    assert_eq!(store.take_request(&id)?, Some(restart("r")));
    Ok(())
}

#[test]
fn unreadable_also_covers_requests_ports_and_seq() -> TestResult {
    let (dir, store) = store()?;
    let id = instance(0).id;
    fs::create_dir_all(dir.path().join("requests"))?;
    fs::write(dir.path().join(format!("requests/{}.json", id.0)), "x")?;
    fs::write(dir.path().join("ports.bad.json"), "{")?;
    fs::write(dir.path().join("seq"), r#"{"schema":3,"value":1}"#)?;

    let mut files: Vec<String> = store
        .unreadable()?
        .into_iter()
        .map(|(path, _)| file_name(&path))
        .collect::<TestResult<_>>()?;
    files.sort();

    assert_eq!(
        files,
        vec![
            format!("{}.json", id.0),
            "ports.bad.json".into(),
            "seq".into()
        ]
    );
    Ok(())
}

#[test]
fn corrupt_ports_file_reads_as_empty_and_does_not_block_add_bad_port() -> TestResult {
    let (dir, store) = store()?;
    fs::write(dir.path().join("ports.bad.json"), "not json")?;

    assert_eq!(store.bad_ports(Timestamp(0))?, BTreeSet::new());
    store.purge_bad_ports(Timestamp(0))?;
    store.add_bad_port(20001, Timestamp(100))?;

    assert_eq!(store.bad_ports(Timestamp(0))?, BTreeSet::from([20001]));
    assert_eq!(store.unreadable()?, vec![]);
    Ok(())
}

/// The state schema of the binaries that did not know variants.
const SCHEMA_BEFORE_VARIANTS: u32 = 1;

fn in_testdb(ordinal: u16) -> Instance {
    let mut inst = instance(ordinal);
    inst.key = inst
        .key
        .in_variant(Some(timeshare_domain::ids::VariantName("testdb".into())));
    inst.id = inst.key.id();
    inst
}

#[test]
fn an_instance_in_a_variant_is_stored_next_to_the_default_one() -> TestResult {
    let (dir, store) = store()?;
    let default = instance(0);
    let variant = in_testdb(0);
    assert_ne!(default.id, variant.id);

    store.put_instance(&default)?;
    store.put_instance(&variant)?;

    assert_eq!(store.instance(&variant.id)?, Some(variant.clone()));
    let mut stored = store.instances()?;
    stored.sort_by(|a, b| a.id.cmp(&b.id));
    let mut both = vec![default.clone(), variant.clone()];
    both.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(stored, both);
    let raw = read_json(&dir.path().join(format!("instances/{}.json", variant.id.0)))?;
    assert_eq!(raw["value"]["key"]["variant"], "testdb");
    let raw = read_json(&dir.path().join(format!("instances/{}.json", default.id.0)))?;
    assert_eq!(raw["value"]["key"].get("variant"), None);
    Ok(())
}

#[test]
fn an_older_schema_reader_refuses_a_state_file_of_this_schema() -> TestResult {
    let (dir, store) = store()?;
    let inst = in_testdb(0);
    store.put_instance(&inst)?;
    let path = dir.path().join(format!("instances/{}.json", inst.id.0));

    // This test cannot run a binary of schema 1. It shows the rule that such a binary has
    // in its own code (a store takes no file of a schema above its own): the file of a
    // variant instance has a schema above 1, and this store refuses a file of a schema
    // above ours in the same way. It does not run the old binary.
    let raw = read_json(&path)?;
    assert_eq!(raw["schema"], timeshare_infra::STATE_SCHEMA);
    assert_ne!(raw["schema"], SCHEMA_BEFORE_VARIANTS);
    const { assert!(timeshare_infra::STATE_SCHEMA > SCHEMA_BEFORE_VARIANTS) };

    let above = timeshare_infra::STATE_SCHEMA + 1;
    fs::write(
        &path,
        json!({"schema": above, "value": raw["value"]}).to_string(),
    )?;
    let refused = StoreError::Schema {
        found: above,
        ours: timeshare_infra::STATE_SCHEMA,
    };
    assert_eq!(store.instance(&inst.id), Err(refused.clone()));
    assert_eq!(
        store.put_instance(&inst),
        Err(refused),
        "it never overwrites a file of a newer schema"
    );
    Ok(())
}

/// Rewrites the file as a build of schema 1 wrote it: the same value under schema 1.
#[track_caller]
fn make_schema_1(path: &Path) -> TestResult {
    let raw = read_json(path)?;
    let older = json!({"schema": SCHEMA_BEFORE_VARIANTS, "value": raw["value"]});
    fs::write(path, older.to_string())?;
    Ok(())
}

#[test]
fn a_session_or_marks_file_of_schema_1_is_read_and_upgraded_on_write() -> TestResult {
    let (dir, store) = store()?;
    let s = session(42);
    store.put_session(&s)?;
    store.add_bad_port(20001, Timestamp(10))?;
    let id = instance(0).id;
    store.put_request(&id, &stop())?;
    let sessions = dir.path().join("sessions");
    let session_path = sessions.join(&names(&sessions)?[0]);
    let marks_path = dir.path().join("ports.bad.json");
    let request_path = dir.path().join(format!("requests/{}.json", id.0));
    for path in [&session_path, &marks_path, &request_path] {
        make_schema_1(path)?;
    }

    assert_eq!(store.sessions()?, vec![s.clone()]);
    assert_eq!(store.session(&s.key)?, Some(s.clone()));
    assert_eq!(store.bad_ports(Timestamp(0))?, BTreeSet::from([20001]));
    assert_eq!(store.unreadable()?, vec![]);

    // A write over a file that is no instance upgrades it in place.
    store.put_session(&s)?;
    assert_eq!(
        read_json(&session_path)?["schema"],
        timeshare_infra::STATE_SCHEMA
    );
    store.add_bad_port(20002, Timestamp(10))?;
    assert_eq!(
        read_json(&marks_path)?["schema"],
        timeshare_infra::STATE_SCHEMA
    );
    assert_eq!(
        store.bad_ports(Timestamp(0))?,
        BTreeSet::from([20001, 20002])
    );
    // A pending request of schema 1 is read.
    assert_eq!(store.take_request(&id)?, Some(stop()));
    Ok(())
}

#[test]
fn an_instance_file_of_schema_1_is_read_and_deleted_but_never_overwritten() -> TestResult {
    let (dir, store) = store()?;
    let inst = instance(0);
    store.put_instance(&inst)?;
    let path = dir.path().join(format!("instances/{}.json", inst.id.0));
    make_schema_1(&path)?;
    let before = fs::read_to_string(&path)?;

    assert_eq!(store.instances()?, vec![inst.clone()]);
    assert_eq!(store.instance(&inst.id)?, Some(inst.clone()));
    assert_eq!(store.other_schema_instances()?, vec![]);
    assert_eq!(store.unreadable()?, vec![]);

    // A build of schema 1 may still run this instance and could not read a newer file.
    let refused = StoreError::Schema {
        found: SCHEMA_BEFORE_VARIANTS,
        ours: timeshare_infra::STATE_SCHEMA,
    };
    assert_eq!(store.put_instance(&inst), Err(refused.clone()));
    assert_eq!(store.put_request(&inst.id, &stop()), Err(refused));
    assert_eq!(fs::read_to_string(&path)?, before);
    assert_eq!(
        names(&dir.path().join("instances"))?.len(),
        1,
        "no temp file"
    );
    assert!(
        !dir.path().join("requests").exists(),
        "no request for a supervisor that cannot read it"
    );

    store.delete_instance(&inst.id)?;
    assert_eq!(store.instance(&inst.id)?, None);
    store.put_instance(&inst)?;
    assert_eq!(
        read_json(&path)?["schema"],
        timeshare_infra::STATE_SCHEMA,
        "a new record of the id is of this schema"
    );
    Ok(())
}
