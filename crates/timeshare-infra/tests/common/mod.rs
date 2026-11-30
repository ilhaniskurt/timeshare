//! Helpers shared by the infra integration tests.
#![allow(
    dead_code,
    reason = "shared by several test binaries; none uses every item"
)]

use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use timeshare_app::testing::TestResult;

pub(crate) const MIB: usize = 1024 * 1024;

/// Runs real `git` in `dir`, isolated from the user's configuration, and returns its trimmed
/// stdout.
#[track_caller]
pub(crate) fn git(dir: &Path, args: &[&str]) -> TestResult<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .map_err(|e| format!("git runs: {e}"))?;
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

#[track_caller]
pub(crate) fn read_json(path: &Path) -> TestResult<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[track_caller]
pub(crate) fn names(dir: &Path) -> TestResult<Vec<String>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name().into_string();
        found.push(name.map_err(|raw| format!("file name is not UTF-8: {}", raw.display()))?);
    }
    found.sort();
    Ok(found)
}

/// Writes an executable script: the file is written and closed under another name, then
/// renamed into place.
#[track_caller]
pub(crate) fn write_script(path: &Path, text: &str) -> TestResult {
    let tmp = path.with_extension("new");
    fs::write(&tmp, text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, path)?;
    Ok(())
}
