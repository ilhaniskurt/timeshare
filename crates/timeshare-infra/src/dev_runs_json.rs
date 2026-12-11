//! The dev run store as JSON files: `<root>/projects/<project>/dev-runs/<id>.json`.
//!
//! A cancel request is its own empty file `<id>.cancel` beside the record, so that no write
//! of the record can undo it. The store takes no locks: a write goes to a temp file and is
//! renamed over the target, so a reader never sees a torn record.
//!
//! `list` and `list_all` skip every record they cannot use (corrupt, a schema above ours, not
//! matching its path), so one bad file never hides the others. `get` reports it.

use crate::fsx::{
    PROJECTS_DIR, create_private_dirs, io_err, read_dir_or_empty, read_file, remove_file, safe_id,
    scan_dir, write_guarded,
};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::store::StoreError;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord, oldest_first};
use timeshare_domain::ids::ProjectId;

const RUNS_DIR: &str = "dev-runs";

/// The dev run store of one state root.
pub struct JsonDevRunStore {
    root: PathBuf,
}

impl JsonDevRunStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn dir(&self, p: &ProjectId) -> Result<PathBuf, StoreError> {
        Ok(self
            .root
            .join(PROJECTS_DIR)
            .join(safe_id(&p.0)?)
            .join(RUNS_DIR))
    }

    /// A hidden id is refused: a scan skips hidden files, so its record would be lost.
    fn file(&self, p: &ProjectId, id: &DevRunId, ext: &str) -> Result<PathBuf, StoreError> {
        let name = safe_id(&id.0)?;
        if name.starts_with('.') {
            return Err(StoreError::Io(format!("unsafe id '{name}'")));
        }
        Ok(self.dir(p)?.join(format!("{name}.{ext}")))
    }

    /// The records of `dir` that can be used.
    fn scan(dir: &Path) -> Result<Vec<DevRunRecord>, StoreError> {
        let (found, _skipped) = scan_dir::<DevRunRecord>(dir)?;
        Ok(found
            .into_iter()
            .filter(|(path, run)| matches_path(path, run))
            .map(|(_, run)| run)
            .collect())
    }
}

/// Whether the record is where its project and id say: `.../<project>/dev-runs/<id>.json`.
fn matches_path(path: &Path, run: &DevRunRecord) -> bool {
    let project = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(OsStr::to_str);
    path.file_stem().and_then(OsStr::to_str) == Some(run.id.0.as_str())
        && project == Some(run.project.0.as_str())
}

impl DevRunStore for JsonDevRunStore {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        let path = self.file(&r.project, &r.id, "json")?;
        if let Some(dir) = path.parent() {
            create_private_dirs(dir)?;
        }
        write_guarded(&path, r)
    }

    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        Ok(read_file(&self.file(p, id, "json")?)?)
    }

    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        Ok(oldest_first(Self::scan(&self.dir(p)?)?))
    }

    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        let mut runs = Vec::new();
        let projects = self.root.join(PROJECTS_DIR);
        for entry in read_dir_or_empty(&projects)? {
            let project = entry.path();
            if project.is_dir() {
                runs.extend(Self::scan(&project.join(RUNS_DIR))?);
            }
        }
        Ok(oldest_first(runs))
    }

    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        let record = self.file(p, id, "json")?;
        if !record.try_exists().map_err(|e| io_err(&record, e))? {
            return Ok(());
        }
        let path = self.file(p, id, "cancel")?;
        fs::write(&path, b"").map_err(|e| io_err(&path, e))
    }

    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        let path = self.file(p, id, "cancel")?;
        path.try_exists().map_err(|e| io_err(&path, e))
    }

    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        let record = remove_file(&self.file(p, id, "json")?);
        let cancel = remove_file(&self.file(p, id, "cancel")?);
        record.and(cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;
    use timeshare_app::testing::{self, TestResult, dev_run_store_contract, expect_err};
    use timeshare_domain::dev_run::DevRunEnd;
    use timeshare_domain::time::Timestamp;

    const PROJECT: &str = "app-00000000";

    fn project() -> ProjectId {
        ProjectId(PROJECT.into())
    }

    fn run(id: &str, created: u64) -> DevRunRecord {
        testing::dev_run(id, PROJECT, Timestamp(created))
    }

    #[track_caller]
    fn store() -> TestResult<(TempDir, JsonDevRunStore)> {
        let dir = tempfile::tempdir()?;
        let store = JsonDevRunStore::new(dir.path().to_path_buf());
        Ok((dir, store))
    }

    fn runs_dir(dir: &TempDir) -> PathBuf {
        dir.path().join("projects").join(PROJECT).join("dev-runs")
    }

    #[test]
    fn json_dev_runs_keep_the_contract() -> TestResult {
        let (_dir, store) = store()?;
        dev_run_store_contract(&store)
    }

    #[test]
    fn a_record_is_an_envelope_in_its_project_directory() -> TestResult {
        let (dir, store) = store()?;
        let record = run("r1", 5);
        store.put(&record)?;

        let text = fs::read_to_string(runs_dir(&dir).join("r1.json"))?;
        let value: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(value["schema"], 2);
        assert_eq!(value["value"]["id"], "r1");
        assert_eq!(value["value"]["created_at"], 5);
        Ok(())
    }

    #[test]
    fn two_writers_do_not_mix() -> TestResult {
        let (dir, store) = store()?;
        let record = run("r1", 5);
        store.put(&record)?;
        let before = fs::read(runs_dir(&dir).join("r1.json"))?;

        store.request_cancel(&project(), &record.id)?;

        assert_eq!(fs::read(runs_dir(&dir).join("r1.json"))?, before);
        assert_eq!(fs::read(runs_dir(&dir).join("r1.cancel"))?, b"");
        store.put(&DevRunRecord {
            end: Some((Timestamp(6), DevRunEnd::Cancelled)),
            ..record
        })?;
        assert_eq!(fs::read(runs_dir(&dir).join("r1.cancel"))?, b"");
        assert_eq!(store.list(&project())?.len(), 1, "the mark is no record");
        Ok(())
    }

    #[test]
    fn a_cancel_without_a_record_writes_nothing() -> TestResult {
        let (dir, store) = store()?;
        store.request_cancel(&project(), &DevRunId("early".into()))?;
        assert!(!store.cancel_requested(&project(), &DevRunId("early".into()))?);
        assert_eq!(fs::read_dir(dir.path())?.count(), 0, "no file or directory");
        Ok(())
    }

    #[test]
    fn a_corrupt_record_can_still_be_cancelled() -> TestResult {
        let (dir, store) = store()?;
        fs::create_dir_all(runs_dir(&dir))?;
        fs::write(runs_dir(&dir).join("bad.json"), "{not json")?;
        let id = DevRunId("bad".into());

        store.request_cancel(&project(), &id)?;

        assert!(store.cancel_requested(&project(), &id)?);
        Ok(())
    }

    #[test]
    fn a_corrupt_record_is_skipped_by_list() -> TestResult {
        let (dir, store) = store()?;
        let good = run("good", 1);
        store.put(&good)?;
        let other = DevRunRecord {
            project: ProjectId("lib-00000001".into()),
            ..run("other", 2)
        };
        store.put(&other)?;
        let bad = runs_dir(&dir);
        fs::write(bad.join("corrupt.json"), "{not json")?;
        fs::write(bad.join("empty.json"), "")?;
        fs::write(bad.join("wrong-shape.json"), r#"{"schema":2,"value":[]}"#)?;
        fs::copy(bad.join("good.json"), bad.join(".hidden.json"))?;
        fs::copy(bad.join("good.json"), bad.join(".good.json.1.tmp"))?;

        assert_eq!(store.list(&project())?, vec![good.clone()]);
        assert_eq!(store.list_all()?, vec![good, other]);
        let corrupt = DevRunId("corrupt".into());
        assert!(matches!(
            store.get(&project(), &corrupt),
            Err(StoreError::Io(_))
        ));
        Ok(())
    }

    #[test]
    fn list_all_ignores_a_stray_file_in_the_projects_directory() -> TestResult {
        let (dir, store) = store()?;
        store.put(&run("r1", 1))?;
        fs::write(dir.path().join("projects").join("stray"), "x")?;
        assert_eq!(store.list_all()?.len(), 1);
        Ok(())
    }

    #[test]
    fn another_schema_is_skipped_by_lists_and_an_error_for_get() -> TestResult {
        let (dir, store) = store()?;
        let good = run("good", 1);
        store.put(&good)?;
        let future = runs_dir(&dir).join("future.json");
        fs::write(&future, json!({"schema": 3, "value": {}}).to_string())?;

        assert_eq!(store.list(&project())?, vec![good.clone()]);
        assert_eq!(store.list_all()?, vec![good]);
        assert_eq!(
            store.get(&project(), &DevRunId("future".into())),
            Err(StoreError::Schema { found: 3, ours: 2 })
        );
        Ok(())
    }

    #[test]
    fn a_record_that_does_not_match_its_path_is_skipped_by_lists() -> TestResult {
        let (dir, store) = store()?;
        store.put(&run("a", 1))?;
        let own = runs_dir(&dir);
        fs::copy(own.join("a.json"), own.join("b.json"))?;
        let elsewhere = dir.path().join("projects/other-1/dev-runs");
        fs::create_dir_all(&elsewhere)?;
        fs::copy(own.join("a.json"), elsewhere.join("a.json"))?;

        let ids = |runs: Vec<DevRunRecord>| runs.into_iter().map(|r| r.id.0).collect::<Vec<_>>();
        assert_eq!(ids(store.list(&project())?), ["a"]);
        assert_eq!(
            ids(store.list(&ProjectId("other-1".into()))?),
            Vec::<String>::new()
        );
        assert_eq!(ids(store.list_all()?), ["a"]);
        Ok(())
    }

    #[test]
    fn put_creates_private_directories() -> TestResult {
        let parent = tempfile::tempdir()?;
        let root = parent.path().join("state");
        let store = JsonDevRunStore::new(root.clone());

        store.put(&run("r1", 1))?;

        let runs = root.join("projects").join(PROJECT).join("dev-runs");
        for dir in [
            &root,
            &root.join("projects"),
            &root.join("projects").join(PROJECT),
            &runs,
        ] {
            let mode = fs::metadata(dir)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", dir.display());
        }
        Ok(())
    }

    #[test]
    fn a_put_never_replaces_a_record_of_a_newer_build() -> TestResult {
        let (dir, store) = store()?;
        let path = runs_dir(&dir).join("r1.json");
        fs::create_dir_all(runs_dir(&dir))?;
        let future = json!({"schema": 3, "value": {}}).to_string();
        fs::write(&path, &future)?;

        let error = expect_err(store.put(&run("r1", 1)))?;

        assert_eq!(error, StoreError::Schema { found: 3, ours: 2 });
        assert_eq!(fs::read_to_string(&path)?, future);
        Ok(())
    }

    #[test]
    fn an_id_with_a_slash_is_refused() -> TestResult {
        let (dir, store) = store()?;
        let evil = DevRunId("../../evil".into());
        let slash = DevRunId("a/b".into());
        let bad_project = ProjectId("../x".into());
        let dotted = DevRunId(".hidden".into());

        for id in [&evil, &slash, &dotted] {
            assert!(matches!(
                store.put(&DevRunRecord {
                    id: id.clone(),
                    ..run("x", 1)
                }),
                Err(StoreError::Io(_))
            ));
            assert!(matches!(store.get(&project(), id), Err(StoreError::Io(_))));
            assert!(matches!(
                store.request_cancel(&project(), id),
                Err(StoreError::Io(_))
            ));
            assert!(matches!(
                store.cancel_requested(&project(), id),
                Err(StoreError::Io(_))
            ));
            assert!(matches!(
                store.delete(&project(), id),
                Err(StoreError::Io(_))
            ));
        }
        let ok = DevRunId("ok".into());
        assert!(matches!(
            store.get(&bad_project, &ok),
            Err(StoreError::Io(_))
        ));
        assert!(matches!(store.list(&bad_project), Err(StoreError::Io(_))));
        assert!(matches!(
            store.put(&DevRunRecord {
                project: bad_project,
                ..run("x", 1)
            }),
            Err(StoreError::Io(_))
        ));
        assert_eq!(fs::read_dir(dir.path())?.count(), 0, "nothing was written");
        Ok(())
    }
}
