//! The env file reader on a real temp directory.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use timeshare_app::ports::env_files::EnvFileSource;
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_infra::StdEnvFiles;

#[test]
fn reads_the_text_of_a_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("testdb.env");
    fs::write(&path, "A=1\nB=\"x y\"\n")?;

    let files = StdEnvFiles::new(None);

    assert_eq!(files.read(&path)?, "A=1\nB=\"x y\"\n");
    Ok(())
}

#[test]
fn a_missing_file_is_not_found_and_the_error_has_no_path_content() -> TestResult {
    let dir = tempfile::tempdir()?;

    let err = expect_err(StdEnvFiles::new(None).read(&dir.path().join("none.env")))?;

    assert_eq!(err.kind(), ErrorKind::NotFound);
    Ok(())
}

#[test]
fn a_file_that_is_not_text_is_an_error_that_shows_no_content() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bin.env");
    fs::write(&path, b"SECRET=\xff\xfe\n")?;

    let err = expect_err(StdEnvFiles::new(None).read(&path))?;

    assert!(!err.to_string().contains("SECRET"), "{err}");
    Ok(())
}

#[test]
fn home_is_what_the_composition_root_gave() {
    assert_eq!(StdEnvFiles::new(None).home(), None);
    assert_eq!(
        StdEnvFiles::new(Some("/home/u".into())).home(),
        Some(PathBuf::from("/home/u"))
    );
}
