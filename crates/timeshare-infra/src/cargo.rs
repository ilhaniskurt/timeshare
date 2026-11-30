//! The cargo install probe and the cargo-based binary updaters.

use crate::tool::run_tool;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use timeshare_app::ports::install::{
    InstallError, InstallProbe, SourceUpdater, UpdatedBinary, UserPaths,
};
use timeshare_domain::install::{BinaryStep, InstallSource};

const TOOL: &str = "cargo";
const CRATE: &str = "timeshare-cli";
const BIN: &str = "timeshare";
/// How cargo names crates.io in an install key, also when it fetched over the sparse index.
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// Finds installs made by `cargo install`, from `<cargo_home>/.crates2.json`.
pub struct CargoProbe;

impl InstallProbe for CargoProbe {
    fn name(&self) -> &'static str {
        "cargo"
    }

    fn probe(&self, exe: &Path, paths: &UserPaths) -> Result<Option<InstallSource>, InstallError> {
        let file = paths.cargo_home.join(".crates2.json");
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(InstallError::Io(format!(
                    "cannot read {}: {e}",
                    file.display()
                )));
            }
        };
        let doc: Value = serde_json::from_str(&text)
            .map_err(|e| InstallError::Parse(format!("{}: {e}", file.display())))?;
        let installs = doc
            .get("installs")
            .and_then(Value::as_object)
            .ok_or_else(|| InstallError::Parse(format!("{}: no `installs` map", file.display())))?;

        let prefix = format!("{CRATE} ");
        let found = installs.iter().find_map(|(key, entry)| {
            let source = key.strip_prefix(&prefix)?;
            let has_bin = entry
                .get("bins")
                .and_then(Value::as_array)
                .is_some_and(|bins| bins.iter().any(|b| b.as_str() == Some(BIN)));
            if !has_bin {
                return None;
            }
            parse_source(source)
        });
        let Some(source) = found else {
            return Ok(None);
        };
        Ok(owns_exe(&paths.cargo_home, exe).then_some(source))
    }
}

/// True when `<cargo_home>/bin/timeshare` is the same file as `exe`.
fn owns_exe(cargo_home: &Path, exe: &Path) -> bool {
    let bin = cargo_home.join("bin").join(BIN);
    match (std::fs::canonicalize(bin), std::fs::canonicalize(exe)) {
        (Ok(bin), Ok(exe)) => bin == exe,
        _ => false,
    }
}

/// Reads `<version> (<source>)` as cargo writes it after the crate name in a key.
fn parse_source(rest: &str) -> Option<InstallSource> {
    let (version, source) = rest.split_once(" (")?;
    let source = source.strip_suffix(')')?;
    if source == CRATES_IO {
        return Some(InstallSource::CratesIo {
            version: version.to_owned(),
        });
    }
    if let Some(dir) = source.strip_prefix("path+file://") {
        // The key names `<checkout>/crates/timeshare-cli`.
        let checkout = Path::new(dir).parent()?.parent()?;
        return Some(InstallSource::LocalPath {
            checkout: checkout.to_path_buf(),
        });
    }
    let git = source.strip_prefix("git+")?;
    let (url, rev) = match git.split_once('#') {
        Some((url, rev)) => (url, Some(rev.to_owned())),
        None => (git, None),
    };
    let url = url.split('?').next().unwrap_or(url);
    Some(InstallSource::CargoGit {
        url: url.to_owned(),
        rev: rev.filter(|r| !r.is_empty()),
    })
}

/// Runs `program args...` and returns its stdout. A failure carries the last stderr lines.
fn run(program: &Path, args: &[&std::ffi::OsStr]) -> Result<Vec<u8>, InstallError> {
    let label = program.display().to_string();
    run_tool(TOOL, program, args, &label, |e| {
        format!("cannot run {label}: {e}")
    })
}

fn os(s: &str) -> &std::ffi::OsStr {
    std::ffi::OsStr::new(s)
}

/// The binary that cargo rebuilt and replaced, even when the version stayed the same.
fn installed_version(cargo_home: &Path) -> Result<UpdatedBinary, InstallError> {
    Ok(UpdatedBinary {
        version: bin_version(cargo_home)?,
        changed: true,
    })
}

/// The version of the installed binary, from the first token after `timeshare ` in its
/// `--version` line.
fn bin_version(cargo_home: &Path) -> Result<String, InstallError> {
    let bin = cargo_home.join("bin").join(BIN);
    let out = Command::new(&bin)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| InstallError::Io(format!("cannot run {}: {e}", bin.display())))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("timeshare "))
        .and_then(|rest| rest.split_whitespace().next());
    match version {
        Some(version) if out.status.success() => Ok(version.to_owned()),
        _ => Err(InstallError::Parse(format!(
            "{} --version printed {:?}",
            bin.display(),
            text.trim()
        ))),
    }
}

/// A scratch directory that is removed when dropped.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Result<Self, InstallError> {
        let dir = std::env::temp_dir().join(format!("timeshare-schema-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| InstallError::Io(format!("cannot create {}: {e}", dir.display())))?;
        Ok(Self(dir))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a temp directory that cannot be removed is left for the system's temp cleanup; `drop` cannot report"
        )]
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Reinstalls the binary from a local checkout with `cargo install --path`.
pub struct CargoPathUpdater {
    /// The cargo program.
    pub cargo: PathBuf,
    /// Where `cargo install` puts `bin/timeshare`.
    pub cargo_home: PathBuf,
}

fn unsupported(updater: &str, step: &BinaryStep) -> InstallError {
    InstallError::Io(format!("cargo {updater} updater cannot do {step:?}"))
}

fn path_checkout(step: &BinaryStep) -> Result<&Path, InstallError> {
    match step {
        BinaryStep::CargoPath { checkout } => Ok(checkout),
        BinaryStep::CargoGit { .. }
        | BinaryStep::CratesIo
        | BinaryStep::Release
        | BinaryStep::Skip
        | BinaryStep::Refuse(_) => Err(unsupported("path", step)),
    }
}

fn git_url(step: &BinaryStep) -> Result<&str, InstallError> {
    match step {
        BinaryStep::CargoGit { url } => Ok(url),
        BinaryStep::CargoPath { .. }
        | BinaryStep::CratesIo
        | BinaryStep::Release
        | BinaryStep::Skip
        | BinaryStep::Refuse(_) => Err(unsupported("git", step)),
    }
}

fn crates_io(step: &BinaryStep) -> Result<(), InstallError> {
    match step {
        BinaryStep::CratesIo => Ok(()),
        BinaryStep::CargoPath { .. }
        | BinaryStep::CargoGit { .. }
        | BinaryStep::Release
        | BinaryStep::Skip
        | BinaryStep::Refuse(_) => Err(unsupported("crates.io", step)),
    }
}

impl SourceUpdater for CargoPathUpdater {
    fn handles(&self, step: &BinaryStep) -> bool {
        matches!(step, BinaryStep::CargoPath { .. })
    }

    fn new_state_schema(&self, step: &BinaryStep) -> Result<Option<u32>, InstallError> {
        let crate_dir = path_checkout(step)?.join("crates").join(CRATE);
        let root = TempRoot::new()?;
        run(
            &self.cargo,
            &[
                os("install"),
                os("--path"),
                crate_dir.as_os_str(),
                os("--locked"),
                os("--root"),
                root.0.as_os_str(),
            ],
        )?;
        let bin = root.0.join("bin").join(BIN);
        let out = Command::new(&bin)
            .args(["doctor", "--json"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| InstallError::Io(format!("cannot run {}: {e}", bin.display())))?;
        // doctor exits non-zero for warnings too: only its JSON counts.
        let doc: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| InstallError::Parse(format!("doctor --json output: {e}")))?;
        let schema = doc
            .pointer("/data/state_schema")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| InstallError::Parse("doctor --json has no data.state_schema".into()))?;
        Ok(Some(schema))
    }

    fn update(&self, step: &BinaryStep) -> Result<UpdatedBinary, InstallError> {
        let crate_dir = path_checkout(step)?.join("crates").join(CRATE);
        run(
            &self.cargo,
            &[
                os("install"),
                os("--path"),
                crate_dir.as_os_str(),
                os("--locked"),
                os("--force"),
            ],
        )?;
        installed_version(&self.cargo_home)
    }
}

/// Reinstalls the binary from a git repository with `cargo install --git`.
pub struct CargoGitUpdater {
    /// The cargo program.
    pub cargo: PathBuf,
    /// Where `cargo install` puts `bin/timeshare`.
    pub cargo_home: PathBuf,
}

impl SourceUpdater for CargoGitUpdater {
    fn handles(&self, step: &BinaryStep) -> bool {
        matches!(step, BinaryStep::CargoGit { .. })
    }

    fn new_state_schema(&self, step: &BinaryStep) -> Result<Option<u32>, InstallError> {
        git_url(step).map(|_| None)
    }

    fn update(&self, step: &BinaryStep) -> Result<UpdatedBinary, InstallError> {
        let url = git_url(step)?;
        run(
            &self.cargo,
            &[
                os("install"),
                os("--git"),
                os(url),
                os("--locked"),
                os("--force"),
                os(CRATE),
            ],
        )?;
        installed_version(&self.cargo_home)
    }
}

/// Installs the newest crates.io release with `cargo install`.
pub struct CratesIoUpdater {
    /// The cargo program.
    pub cargo: PathBuf,
    /// Where `cargo install` puts `bin/timeshare`.
    pub cargo_home: PathBuf,
}

impl SourceUpdater for CratesIoUpdater {
    fn handles(&self, step: &BinaryStep) -> bool {
        matches!(step, BinaryStep::CratesIo)
    }

    fn new_state_schema(&self, step: &BinaryStep) -> Result<Option<u32>, InstallError> {
        crates_io(step).map(|()| None)
    }

    fn update(&self, step: &BinaryStep) -> Result<UpdatedBinary, InstallError> {
        crates_io(step)?;
        let before = bin_version(&self.cargo_home).ok();
        // Without `--force`, cargo keeps the binary when crates.io has no newer version.
        run(&self.cargo, &[os("install"), os("--locked"), os(CRATE)])?;
        let version = bin_version(&self.cargo_home)?;
        Ok(UpdatedBinary {
            changed: before.as_deref() != Some(version.as_str()),
            version,
        })
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn text_without_a_source_part_never_parses(rest in ".*") {
            prop_assert!(parse_source(&rest).is_none() || rest.contains(" ("));
        }

        #[test]
        fn a_path_key_gives_its_checkout(checkout in "(/[a-z0-9 ._-]{1,8}){1,3}") {
            let rest = format!("0.1.0 (path+file://{checkout}/crates/timeshare-cli)");
            let want = InstallSource::LocalPath { checkout: PathBuf::from(&checkout) };
            prop_assert_eq!(parse_source(&rest), Some(want));
        }

        #[test]
        fn a_crates_io_key_gives_its_version(version in "[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}") {
            let rest = format!("{version} ({CRATES_IO})");
            prop_assert_eq!(parse_source(&rest), Some(InstallSource::CratesIo { version }));
        }

        #[test]
        fn another_registry_never_parses(index in "(registry|sparse)\\+https://[a-z]{1,8}\\.example/[a-z/]{0,8}") {
            prop_assert_eq!(parse_source(&format!("0.1.0 ({index})")), None);
        }

        #[test]
        fn a_git_key_gives_its_url_and_rev(
            url in "https://[a-z]{1,8}\\.example/[a-z]{1,8}",
            query in prop::option::of("(branch|tag|rev)=[a-z0-9]{1,8}"),
            rev in prop::option::of("[0-9a-f]{1,40}"),
        ) {
            let query = query.map_or_else(String::new, |q| format!("?{q}"));
            let fragment = rev.as_ref().map_or_else(String::new, |r| format!("#{r}"));
            let rest = format!("0.1.0 (git+{url}{query}{fragment})");
            let want = InstallSource::CargoGit { url, rev };
            prop_assert_eq!(parse_source(&rest), Some(want));
        }
    }
}
