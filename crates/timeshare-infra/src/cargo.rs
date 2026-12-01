//! The cargo install probe and the cargo-based binary updaters.

use crate::tool::{Tool, run_tool};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use timeshare_app::ports::install::{
    Amount, InstallError, InstallObserver, InstallPhase, InstallProbe, InstallProgress,
    SourceUpdater, UpdatedBinary, UserPaths,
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

/// The environment that makes cargo draw its progress bars into a pipe, without color.
const WATCHED_ENV: &[(&str, &str)] = &[
    ("CARGO_TERM_PROGRESS_WHEN", "always"),
    ("CARGO_TERM_PROGRESS_WIDTH", "120"),
    ("CARGO_TERM_COLOR", "never"),
];

/// Runs `program args...` and returns its stdout. A failure carries the last stderr lines,
/// without the lines of a progress bar. A watched run reports what cargo says to `observer`.
fn run(
    program: &Path,
    args: &[&std::ffi::OsStr],
    observer: &dyn InstallObserver,
) -> Result<Vec<u8>, InstallError> {
    let label = program.display().to_string();
    let on_line = |line: &str| {
        if let Some(p) = cargo_progress(line) {
            observer.progress(p);
        }
        is_bar(line)
    };
    let mut tool = Tool::quiet(TOOL, program, &label);
    if observer.watching() {
        tool.env = WATCHED_ENV;
        tool.on_line = Some(&on_line);
    }
    run_tool(&tool, args, |e| format!("cannot run {label}: {e}"))
}

/// The progress that one line of cargo's stderr tells, or `None` for any other line.
pub(crate) fn cargo_progress(line: &str) -> Option<InstallProgress> {
    let line = line.trim();
    if let Some((word, rest)) = bar_of(line) {
        let phase = phase_of(word, "")?;
        let (amount, names) = bar_amount(rest);
        let mut p = InstallProgress::new(phase);
        p.amount = amount;
        p.detail = names;
        return Some(p);
    }
    let (word, rest) = line.split_once(' ')?;
    let rest = rest.trim();
    let phase = phase_of(word, rest)?;
    let p = InstallProgress::new(phase);
    if let Some(amount) = fetch_counts(word, rest) {
        return Some(p.amount(amount));
    }
    // `Compiling x v1.0.0 (/path)` is the crate `x`; the version and the path are noise.
    let detail = if word == "Compiling" {
        rest.split_whitespace().next().unwrap_or_default()
    } else {
        rest
    };
    Some(if detail.is_empty() {
        p
    } else {
        p.detail(detail)
    })
}

/// True for a line that only redraws a progress bar, such as `Building [==>  ] 5/12: a, b`.
pub(crate) fn is_bar(line: &str) -> bool {
    bar_of(line.trim()).is_some_and(|(word, _)| phase_of(word, "").is_some())
}

/// The phase of a cargo line that starts with `word`. Cargo says `Installing <name>` first,
/// before it has resolved anything: only `Installing <absolute path>` (and `Replacing`) puts
/// the binary in place.
fn phase_of(word: &str, rest: &str) -> Option<InstallPhase> {
    match word {
        "Building" | "Compiling" => Some(InstallPhase::Building),
        "Fetch" | "Updating" | "Checkout" => Some(InstallPhase::Fetching),
        "Downloading" | "Downloaded" => Some(InstallPhase::Downloading),
        "Installing" | "Replacing" if rest.starts_with('/') => Some(InstallPhase::Installing),
        _ => None,
    }
}

/// `Fetch 12 complete; 1 pending` as 12 of 13.
fn fetch_counts(word: &str, rest: &str) -> Option<Amount> {
    if word != "Fetch" {
        return None;
    }
    let mut tokens = rest.split_whitespace();
    let done: u64 = tokens.next()?.parse().ok()?;
    let (complete, pending) = (tokens.next()?, tokens.next()?);
    let pending: u64 = pending.parse().ok()?;
    (complete == "complete;").then(|| Amount::items(done, done.saturating_add(pending)))
}

/// Splits `Word [bar] rest` into the word and the text after the bar.
fn bar_of(line: &str) -> Option<(&str, &str)> {
    let (word, after) = line.split_once(" [")?;
    if word.is_empty() || word.contains(char::is_whitespace) {
        return None;
    }
    let (_, rest) = after.split_once(']')?;
    Some((word, rest.trim()))
}

/// The amount and the first name of `5/12: a, b` or `45.20%, 1.2MiB/s`.
fn bar_amount(rest: &str) -> (Option<Amount>, Option<String>) {
    let first = rest.split_whitespace().next().unwrap_or_default();
    if let Some((done, total)) = counts(first) {
        let names = rest
            .split_once(':')
            .and_then(|(_, names)| names.split(',').next())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        return (Some(Amount::items(done.min(total), total)), names);
    }
    let percent = first
        .split_once('%')
        .and_then(|(number, _)| number.split('.').next())
        .and_then(|whole| whole.parse::<u64>().ok());
    (percent.map(Amount::percent), None)
}

/// `5/12:` as `(5, 12)`.
fn counts(token: &str) -> Option<(u64, u64)> {
    let (done, total) = token.trim_end_matches(':').split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

fn os(s: &str) -> &std::ffi::OsStr {
    std::ffi::OsStr::new(s)
}

/// The binary that cargo rebuilt and replaced, even when the version stayed the same.
fn installed_version(
    cargo_home: &Path,
    observer: &dyn InstallObserver,
) -> Result<UpdatedBinary, InstallError> {
    observer.progress(InstallProgress::new(InstallPhase::Checking));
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
        | BinaryStep::Current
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
        | BinaryStep::Current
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
        | BinaryStep::Current
        | BinaryStep::Skip
        | BinaryStep::Refuse(_) => Err(unsupported("crates.io", step)),
    }
}

impl SourceUpdater for CargoPathUpdater {
    fn handles(&self, step: &BinaryStep) -> bool {
        matches!(step, BinaryStep::CargoPath { .. })
    }

    fn new_state_schema(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<Option<u32>, InstallError> {
        let crate_dir = path_checkout(step)?.join("crates").join(CRATE);
        let root = TempRoot::new()?;
        // The probe build is the long part of the check.
        observer.progress(
            InstallProgress::new(InstallPhase::Building).detail("a copy of the new version"),
        );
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
            observer,
        )?;
        observer.progress(InstallProgress::new(InstallPhase::Checking));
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

    fn update(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<UpdatedBinary, InstallError> {
        let crate_dir = path_checkout(step)?.join("crates").join(CRATE);
        observer.progress(InstallProgress::new(InstallPhase::Building));
        run(
            &self.cargo,
            &[
                os("install"),
                os("--path"),
                crate_dir.as_os_str(),
                os("--locked"),
                os("--force"),
            ],
            observer,
        )?;
        installed_version(&self.cargo_home, observer)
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

    fn new_state_schema(
        &self,
        step: &BinaryStep,
        _: &dyn InstallObserver,
    ) -> Result<Option<u32>, InstallError> {
        git_url(step).map(|_| None)
    }

    fn update(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<UpdatedBinary, InstallError> {
        let url = git_url(step)?;
        observer.progress(InstallProgress::new(InstallPhase::Fetching).detail(url));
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
            observer,
        )?;
        installed_version(&self.cargo_home, observer)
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

    fn new_state_schema(
        &self,
        step: &BinaryStep,
        _: &dyn InstallObserver,
    ) -> Result<Option<u32>, InstallError> {
        crates_io(step).map(|()| None)
    }

    fn update(
        &self,
        step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<UpdatedBinary, InstallError> {
        crates_io(step)?;
        observer.progress(InstallProgress::new(InstallPhase::Checking));
        let before = bin_version(&self.cargo_home).ok();
        observer.progress(InstallProgress::new(InstallPhase::Fetching).detail("crates.io"));
        // Without `--force`, cargo keeps the binary when crates.io has no newer version.
        run(
            &self.cargo,
            &[os("install"), os("--locked"), os(CRATE)],
            observer,
        )?;
        observer.progress(InstallProgress::new(InstallPhase::Checking));
        let version = bin_version(&self.cargo_home)?;
        Ok(UpdatedBinary {
            changed: before.as_deref() != Some(version.as_str()),
            version,
        })
    }
}

#[cfg(test)]
mod progress_lines {
    use super::*;
    use timeshare_app::ports::install::Unit;

    #[test]
    fn a_building_bar_gives_counts_and_the_first_name() {
        let p = cargo_progress(
            "    Building [=========>        ] 5/12: zmij, serde_core(build.rs), memchr   ",
        );
        let want = InstallProgress {
            phase: InstallPhase::Building,
            amount: Some(Amount::items(5, 12)),
            detail: Some("zmij".into()),
        };
        assert_eq!(p, Some(want));
    }

    #[test]
    fn an_empty_bar_still_counts() {
        let p = cargo_progress("    Building [                  ] 0/1: demo     ");
        assert_eq!(p.and_then(|p| p.amount), Some(Amount::items(0, 1)));
    }

    #[test]
    fn a_fetch_bar_gives_a_percentage() {
        let p = cargo_progress("   Fetch [==>      ] 45.20%, 1.50MB/s");
        let want = InstallProgress::new(InstallPhase::Fetching).amount(Amount::percent(45));
        assert_eq!(p, Some(want));
    }

    #[test]
    fn plain_lines_give_a_phase_and_a_detail() {
        let cases = [
            (
                "   Compiling foo v1.0.0 (/work/foo)",
                InstallPhase::Building,
                Some("foo"),
            ),
            (
                "    Updating crates.io index",
                InstallPhase::Fetching,
                Some("crates.io index"),
            ),
            (
                "    Updating git repository `https://h/r`",
                InstallPhase::Fetching,
                Some("git repository `https://h/r`"),
            ),
            (
                "  Downloading crates ...",
                InstallPhase::Downloading,
                Some("crates ..."),
            ),
            (
                "   Downloaded x v2 (registry `r`)",
                InstallPhase::Downloading,
                Some("x v2 (registry `r`)"),
            ),
            (
                "  Installing /h/.cargo/bin/timeshare",
                InstallPhase::Installing,
                Some("/h/.cargo/bin/timeshare"),
            ),
            (
                "   Replacing /h/.cargo/bin/timeshare",
                InstallPhase::Installing,
                Some("/h/.cargo/bin/timeshare"),
            ),
        ];
        for (line, phase, detail) in cases {
            let p = cargo_progress(line);
            assert_eq!(
                p,
                Some(InstallProgress {
                    phase,
                    amount: None,
                    detail: detail.map(str::to_owned),
                }),
                "{line}"
            );
        }
    }

    #[test]
    fn installing_a_name_is_not_progress_but_installing_a_path_is() {
        assert_eq!(
            cargo_progress("  Installing hexyl v0.17.0 (https://h/r#abc)"),
            None
        );
        assert_eq!(cargo_progress("   Replacing hexyl v0.17.0"), None);
        assert_eq!(
            cargo_progress("  Installing /h/.cargo/bin/hexyl"),
            Some(InstallProgress::new(InstallPhase::Installing).detail("/h/.cargo/bin/hexyl"))
        );
        assert_eq!(
            cargo_progress("   Installed package `hexyl v0.17.0` (executable `hexyl`)"),
            None
        );
    }

    #[test]
    fn the_redraws_without_a_bar_are_progress() {
        assert_eq!(
            cargo_progress(" Downloading 3 crates, remaining bytes: 1.2MiB   "),
            Some(
                InstallProgress::new(InstallPhase::Downloading)
                    .detail("3 crates, remaining bytes: 1.2MiB")
            )
        );
        assert_eq!(
            cargo_progress("  Fetch 12 complete; 1 pending"),
            Some(InstallProgress::new(InstallPhase::Fetching).amount(Amount::items(12, 13)))
        );
        assert_eq!(
            cargo_progress("Checkout [==>   ] 3/9"),
            Some(InstallProgress::new(InstallPhase::Fetching).amount(Amount::items(3, 9)))
        );
        assert!(is_bar("Checkout [==>   ] 3/9"));
    }

    #[test]
    fn other_lines_are_not_progress() {
        for line in [
            "",
            "error[E0425]: cannot find function `x` in this scope",
            "warning: unused variable [E1]",
            "    Finished `release` profile [optimized] target(s) in 1m",
            "error: could not compile `demo` (lib) due to 1 previous error",
        ] {
            assert_eq!(cargo_progress(line), None, "{line}");
        }
    }

    #[test]
    fn only_a_bar_is_a_bar() {
        assert!(is_bar("    Building [==>   ] 5/12: a   "));
        assert!(is_bar("   Fetch [==>   ] 45.20%"));
        assert!(!is_bar("   Compiling foo v1.0.0"));
        assert!(!is_bar("error[E0425]: no `x` [here]"));
        assert!(!is_bar("Foo [bar] baz"));
    }

    #[test]
    fn a_count_above_the_total_is_clamped() {
        let p = cargo_progress("Building [=] 9/4: a");
        let amount = p.and_then(|p| p.amount);
        assert_eq!(
            amount.map(|a| (a.done, a.total, a.unit)),
            Some((4, Some(4), Unit::Items))
        );
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn any_line_gives_progress_without_panic_and_with_done_below_total(line in "\\PC*") {
            if let Some(Amount { done, total: Some(total), .. }) =
                cargo_progress(&line).and_then(|p| p.amount)
            {
                prop_assert!(done <= total);
            }
        }

        #[test]
        fn a_bar_line_never_gives_done_above_total(
            word in "(Building|Fetch|Downloading)",
            fill in "[=> ]{0,20}",
            done in any::<u64>(),
            total in any::<u64>(),
            names in "[ -~]{0,30}",
        ) {
            let line = format!("{word} [{fill}] {done}/{total}: {names}");
            let amount = cargo_progress(&line).and_then(|p| p.amount);
            prop_assert!(is_bar(&line));
            let amount = amount.ok_or_else(|| TestCaseError::fail("no amount"))?;
            prop_assert_eq!(amount.total, Some(total));
            prop_assert!(amount.done <= total);
        }

        #[test]
        fn a_percentage_never_passes_100(percent in any::<u64>()) {
            let line = format!("Fetch [=>] {percent}.50%, 1MB/s");
            let amount = cargo_progress(&line).and_then(|p| p.amount);
            prop_assert!(amount.is_some_and(|a| a.done <= 100 && a.total == Some(100)));
        }

        #[test]
        fn a_line_that_is_not_a_bar_is_never_dropped_from_the_error_text(
            line in "[ -~]{0,60}",
        ) {
            prop_assume!(bar_of(line.trim()).is_none());
            prop_assert!(!is_bar(&line));
        }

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
