//! The cargo install probe and updaters, against a fake `cargo` shell script.

mod common;

use common::write_script;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tempfile::TempDir;
use timeshare_app::ports::install::{
    Amount, InstallError, InstallPhase, InstallProbe, InstallProgress, SourceUpdater, Unobserved,
    UserPaths,
};
use timeshare_app::testing::{RecordingObserver, TestResult, expect_err};
use timeshare_domain::install::{BinaryStep, InstallSource};
use timeshare_infra::{CargoGitUpdater, CargoPathUpdater, CargoProbe, CratesIoUpdater};

/// Tests that run scripts go one at a time. A thread that forks while another thread has
/// a script open for writing hands the child a writable copy of it, and running the script
/// then fails with `Text file busy` until the child has exec'd.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

#[track_caller]
fn script(path: &Path, body: &str) -> TestResult {
    fs::create_dir_all(path.parent().ok_or("the script path has no parent")?)?;
    write_script(path, &format!("#!/bin/sh\n{body}\n"))
}

fn paths(cargo_home: &Path) -> UserPaths {
    UserPaths {
        home: cargo_home.to_path_buf(),
        cargo_home: cargo_home.to_path_buf(),
        config_dir: cargo_home.to_path_buf(),
        state_home: cargo_home.to_path_buf(),
    }
}

/// A cargo home whose `.crates2.json` holds `installs` and whose `bin/timeshare` is the exe.
#[track_caller]
fn cargo_home(installs: &str) -> TestResult<(TempDir, PathBuf)> {
    let dir = TempDir::new()?;
    fs::write(
        dir.path().join(".crates2.json"),
        format!(r#"{{"installs": {installs}}}"#),
    )?;
    let exe = fs::canonicalize(dir.path())?.join("bin/timeshare");
    script(&exe, "exit 0")?;
    Ok((dir, exe))
}

const PATH_INSTALL: &str = r#"{"timeshare-cli 0.1.0 (path+file:///src/ts/crates/timeshare-cli)": {"bins": ["timeshare"]}}"#;
const GIT_INSTALL: &str =
    r#"{"timeshare-cli 0.1.0 (git+https://github.com/o/r#a1b2c3d4e5f6)": {"bins": ["timeshare"]}}"#;
const CRATES_IO_INSTALL: &str = r#"{"timeshare-cli 0.2.1 (registry+https://github.com/rust-lang/crates.io-index)": {"bins": ["timeshare"]}}"#;

#[test]
fn probe_reads_path_install() -> TestResult {
    let (home, exe) = cargo_home(PATH_INSTALL)?;
    let found = CargoProbe.probe(&exe, &paths(home.path()))?;
    assert_eq!(
        found,
        Some(InstallSource::LocalPath {
            checkout: "/src/ts".into()
        })
    );
    Ok(())
}

#[test]
fn probe_reads_git_install() -> TestResult {
    let (home, exe) = cargo_home(GIT_INSTALL)?;
    let found = CargoProbe.probe(&exe, &paths(home.path()))?;
    assert_eq!(
        found,
        Some(InstallSource::CargoGit {
            url: "https://github.com/o/r".into(),
            rev: Some("a1b2c3d4e5f6".into()),
        })
    );
    Ok(())
}

#[test]
fn probe_reads_crates_io_install() -> TestResult {
    let (home, exe) = cargo_home(CRATES_IO_INSTALL)?;
    let found = CargoProbe.probe(&exe, &paths(home.path()))?;
    assert_eq!(
        found,
        Some(InstallSource::CratesIo {
            version: "0.2.1".into()
        })
    );
    Ok(())
}

#[test]
fn probe_ignores_an_install_from_another_registry() -> TestResult {
    let (home, exe) = cargo_home(
        r#"{"timeshare-cli 0.2.1 (sparse+https://registry.example/index/)": {"bins": ["timeshare"]}}"#,
    )?;
    assert_eq!(CargoProbe.probe(&exe, &paths(home.path()))?, None);
    Ok(())
}

#[test]
fn probe_follows_a_symlinked_bin() -> TestResult {
    let (home, _) = cargo_home(PATH_INSTALL)?;
    let real = home.path().join("real-timeshare");
    script(&real, "exit 0")?;
    let link = home.path().join("bin/timeshare");
    fs::remove_file(&link)?;
    std::os::unix::fs::symlink(&real, &link)?;
    let exe = fs::canonicalize(&real)?;
    assert!(CargoProbe.probe(&exe, &paths(home.path()))?.is_some());
    Ok(())
}

#[test]
fn probe_for_other_exe_does_not_match() -> TestResult {
    let (home, _) = cargo_home(PATH_INSTALL)?;
    let other = home.path().join("elsewhere/timeshare");
    script(&other, "exit 0")?;
    assert_eq!(CargoProbe.probe(&other, &paths(home.path()))?, None);
    Ok(())
}

#[test]
fn probe_ignores_other_crates_and_bins() -> TestResult {
    let (home, exe) = cargo_home(
        r#"{"ripgrep 14.0.0 (registry+https://github.com/rust-lang/crates.io-index)": {"bins": ["rg"]},
            "timeshare-cli 0.1.0 (path+file:///src/ts/crates/timeshare-cli)": {"bins": ["other"]}}"#,
    )?;
    assert_eq!(CargoProbe.probe(&exe, &paths(home.path()))?, None);
    Ok(())
}

#[test]
fn probe_without_file_is_none() -> TestResult {
    let dir = TempDir::new()?;
    let exe = dir.path().join("bin/timeshare");
    script(&exe, "exit 0")?;
    assert_eq!(CargoProbe.probe(&exe, &paths(dir.path()))?, None);
    Ok(())
}

#[test]
fn probe_bad_json_is_parse_error() -> TestResult {
    let (home, exe) = cargo_home("{}")?;
    fs::write(home.path().join(".crates2.json"), "not json")?;
    let err = expect_err(CargoProbe.probe(&exe, &paths(home.path())))?;
    assert!(matches!(err, InstallError::Parse(_)), "{err:?}");
    Ok(())
}

/// A fake cargo that logs its argv (one argument per line), then runs `body`.
struct Fake {
    dir: TempDir,
    cargo: PathBuf,
    cargo_home: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl Fake {
    #[track_caller]
    fn new(body: &str) -> TestResult<Self> {
        let serial = serial();
        let dir = TempDir::new()?;
        let cargo = dir.path().join("cargo");
        let log = dir.path().join("argv.log");
        script(
            &cargo,
            &format!(
                "for a in \"$@\"; do echo \"$a\" >> '{}'; done\n{body}",
                log.display()
            ),
        )?;
        let cargo_home = dir.path().join("home");
        script(
            &cargo_home.join("bin/timeshare"),
            "echo 'timeshare 0.3.0 (local a1b2c3d)'",
        )?;
        Ok(Self {
            dir,
            cargo,
            cargo_home,
            _serial: serial,
        })
    }

    #[track_caller]
    fn argv(&self) -> TestResult<Vec<String>> {
        Ok(fs::read_to_string(self.dir.path().join("argv.log"))?
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn path_updater(&self) -> CargoPathUpdater {
        CargoPathUpdater {
            cargo: self.cargo.clone(),
            cargo_home: self.cargo_home.clone(),
        }
    }

    fn git_updater(&self) -> CargoGitUpdater {
        CargoGitUpdater {
            cargo: self.cargo.clone(),
            cargo_home: self.cargo_home.clone(),
        }
    }

    fn crates_io_updater(&self) -> CratesIoUpdater {
        CratesIoUpdater {
            cargo: self.cargo.clone(),
            cargo_home: self.cargo_home.clone(),
        }
    }
}

/// Shell for a fake cargo that "installs" a `timeshare` printing `output` into its `--root`.
fn installs_into_root(output: &str) -> String {
    format!(
        "while [ $# -gt 0 ]; do\n  if [ \"$1\" = \"--root\" ]; then root=\"$2\"; fi\n  shift\ndone\n\
         mkdir -p \"$root/bin\"\n\
         printf '#!/bin/sh\\ncat <<EOF\\n%s\\nEOF\\n' '{output}' > \"$root/bin/timeshare\"\n\
         chmod +x \"$root/bin/timeshare\""
    )
}

fn path_step() -> BinaryStep {
    BinaryStep::CargoPath {
        checkout: "/src/ts".into(),
    }
}

fn git_step() -> BinaryStep {
    BinaryStep::CargoGit {
        url: "https://github.com/o/r".into(),
    }
}

#[test]
fn updaters_handle_only_their_step() -> TestResult {
    let fake = Fake::new("exit 0")?;
    assert!(fake.path_updater().handles(&path_step()));
    assert!(!fake.path_updater().handles(&git_step()));
    assert!(fake.git_updater().handles(&git_step()));
    assert!(!fake.git_updater().handles(&BinaryStep::Release));
    assert!(fake.crates_io_updater().handles(&BinaryStep::CratesIo));
    assert!(!fake.crates_io_updater().handles(&git_step()));
    Ok(())
}

#[test]
fn path_update_runs_cargo_install_force() -> TestResult {
    let fake = Fake::new("exit 0")?;
    let updated = fake.path_updater().update(&path_step(), &Unobserved)?;
    assert_eq!(
        fake.argv()?,
        [
            "install",
            "--path",
            "/src/ts/crates/timeshare-cli",
            "--locked",
            "--force"
        ]
    );
    assert_eq!(updated.version, "0.3.0");
    Ok(())
}

#[test]
fn git_update_runs_cargo_install_git() -> TestResult {
    let fake = Fake::new("exit 0")?;
    let updated = fake.git_updater().update(&git_step(), &Unobserved)?;
    assert_eq!(
        fake.argv()?,
        [
            "install",
            "--git",
            "https://github.com/o/r",
            "--locked",
            "--force",
            "timeshare-cli"
        ]
    );
    assert_eq!(updated.version, "0.3.0");
    Ok(())
}

#[test]
fn crates_io_update_without_a_newer_version_changes_nothing() -> TestResult {
    let fake = Fake::new("exit 0")?;
    let updated = fake
        .crates_io_updater()
        .update(&BinaryStep::CratesIo, &Unobserved)?;
    assert_eq!(fake.argv()?, ["install", "--locked", "timeshare-cli"]);
    assert_eq!(updated.version, "0.3.0");
    assert!(!updated.changed);
    Ok(())
}

#[test]
fn crates_io_update_to_a_newer_version_reports_it() -> TestResult {
    // cargo installs 0.4.0 over the 0.3.0 that the fake cargo home starts with.
    let fake = Fake::new(
        "printf '#!/bin/sh\necho \"timeshare 0.4.0 (crates-io a1b2c3d)\"\n' \
         > \"$(dirname \"$0\")/home/bin/timeshare\"",
    )?;
    let updated = fake
        .crates_io_updater()
        .update(&BinaryStep::CratesIo, &Unobserved)?;
    assert_eq!(updated.version, "0.4.0");
    assert!(updated.changed);
    Ok(())
}

#[test]
fn crates_io_new_state_schema_is_unknown_and_runs_nothing() -> TestResult {
    let fake = Fake::new("exit 0")?;
    let updater = fake.crates_io_updater();
    assert_eq!(
        updater.new_state_schema(&BinaryStep::CratesIo, &Unobserved)?,
        None
    );
    assert!(!fake.dir.path().join("argv.log").exists());
    Ok(())
}

#[test]
fn updater_given_the_wrong_step_is_an_error() -> TestResult {
    let fake = Fake::new("exit 0")?;
    assert!(
        fake.path_updater()
            .update(&git_step(), &Unobserved)
            .is_err()
    );
    assert!(
        fake.git_updater()
            .update(&path_step(), &Unobserved)
            .is_err()
    );
    assert!(
        fake.crates_io_updater()
            .update(&git_step(), &Unobserved)
            .is_err()
    );
    assert!(
        fake.crates_io_updater()
            .new_state_schema(&path_step(), &Unobserved)
            .is_err()
    );
    assert!(
        fake.path_updater()
            .new_state_schema(&git_step(), &Unobserved)
            .is_err()
    );
    Ok(())
}

#[test]
fn cargo_failure_is_tool_error_with_stderr() -> TestResult {
    let fake = Fake::new("echo 'error: could not compile' >&2\nexit 101")?;
    let err = expect_err(fake.path_updater().update(&path_step(), &Unobserved))?;
    assert_eq!(
        err,
        InstallError::Tool {
            tool: "cargo".into(),
            message: "error: could not compile".into()
        }
    );
    Ok(())
}

#[test]
fn cargo_failure_keeps_only_the_last_20_stderr_lines() -> TestResult {
    let fake =
        Fake::new("i=1\nwhile [ $i -le 30 ]; do echo \"line $i\" >&2; i=$((i+1)); done\nexit 101")?;
    let Err(InstallError::Tool { message, .. }) =
        fake.git_updater().update(&git_step(), &Unobserved)
    else {
        return Err("expected a tool error".into());
    };
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 20);
    assert_eq!(lines[0], "line 11");
    assert_eq!(lines[19], "line 30");
    Ok(())
}

#[test]
fn missing_cargo_is_a_tool_error() -> TestResult {
    let fake = Fake::new("exit 0")?;
    let updater = CargoGitUpdater {
        cargo: fake.dir.path().join("no-such-cargo"),
        cargo_home: fake.cargo_home.clone(),
    };
    let err = expect_err(updater.update(&git_step(), &Unobserved))?;
    assert!(
        matches!(&err, InstallError::Tool { tool, .. } if tool == "cargo"),
        "{err:?}"
    );
    Ok(())
}

#[test]
fn path_new_state_schema_builds_into_a_temp_root_and_asks_doctor() -> TestResult {
    let fake = Fake::new(&installs_into_root(
        r#"{"ok":true,"data":{"state_schema":7}}"#,
    ))?;
    let schema = fake
        .path_updater()
        .new_state_schema(&path_step(), &Unobserved)?;
    assert_eq!(schema, Some(7));
    let argv = fake.argv()?;
    assert_eq!(
        &argv[..4],
        [
            "install",
            "--path",
            "/src/ts/crates/timeshare-cli",
            "--locked"
        ]
    );
    assert_eq!(argv[4], "--root");
    assert!(
        !Path::new(&argv[5]).exists(),
        "the temp root is removed afterwards"
    );
    Ok(())
}

#[test]
fn path_new_state_schema_with_bad_doctor_output_is_parse_error() -> TestResult {
    let fake = Fake::new(&installs_into_root("nonsense"))?;
    let err = expect_err(
        fake.path_updater()
            .new_state_schema(&path_step(), &Unobserved),
    )?;
    assert!(matches!(err, InstallError::Parse(_)), "{err:?}");
    Ok(())
}

#[test]
fn git_new_state_schema_is_unknown_and_runs_nothing() -> TestResult {
    let fake = Fake::new("exit 0")?;
    assert_eq!(
        fake.git_updater()
            .new_state_schema(&git_step(), &Unobserved)?,
        None
    );
    assert!(!fake.dir.path().join("argv.log").exists());
    Ok(())
}

/// Progress as cargo prints it into a pipe when `CARGO_TERM_PROGRESS_WHEN=always`: the bar is
/// redrawn with `\r` and has no newline of its own.
const PATH_BUILD: &str = "printf '   Compiling a v1.0.0\\n    Building [==>      ] 1/3: a, b   \\r    Building [=====>   ] 2/3: b, c   \\r' >&2";

fn phase(p: &InstallProgress) -> InstallPhase {
    p.phase
}

#[test]
fn path_update_reports_the_build_and_then_the_check() -> TestResult {
    let fake = Fake::new(PATH_BUILD)?;
    let seen = RecordingObserver::new();
    fake.path_updater().update(&path_step(), &seen)?;
    let all = seen.seen();
    assert_eq!(all.first().map(phase), Some(InstallPhase::Building));
    assert_eq!(all.last().map(phase), Some(InstallPhase::Checking));
    let building = InstallProgress::new(InstallPhase::Building);
    assert!(
        all.contains(&building.clone().detail("a v1.0.0")),
        "{all:?}"
    );
    assert!(
        all.contains(&building.clone().amount(Amount::items(1, 3)).detail("a")),
        "{all:?}"
    );
    assert!(
        all.contains(&building.amount(Amount::items(2, 3)).detail("b")),
        "{all:?}"
    );
    Ok(())
}

#[test]
fn a_watched_cargo_gets_the_progress_environment_and_an_unwatched_one_does_not() -> TestResult {
    let body = "echo \"$CARGO_TERM_PROGRESS_WHEN $CARGO_TERM_PROGRESS_WIDTH $CARGO_TERM_COLOR\" > \"$(dirname \"$0\")/env.log\"";
    let fake = Fake::new(body)?;
    let env_log = fake.dir.path().join("env.log");
    fake.git_updater().update(&git_step(), &Unobserved)?;
    let unwatched = fs::read_to_string(&env_log)?;
    assert_ne!(unwatched.trim(), "always 120 never");
    fake.git_updater()
        .update(&git_step(), &RecordingObserver::unwatched())?;
    assert_eq!(fs::read_to_string(&env_log)?, unwatched);
    fake.git_updater()
        .update(&git_step(), &RecordingObserver::new())?;
    assert_eq!(fs::read_to_string(&env_log)?.trim(), "always 120 never");
    Ok(())
}

#[test]
fn git_update_reports_fetch_build_and_install_in_cargos_real_order() -> TestResult {
    // The first `Installing <name>` comes before cargo has resolved anything; only the
    // `Installing <path>` after the build puts the binary in place.
    let fake = Fake::new(
        "printf '    Updating git repository `https://github.com/o/r`\\n  Installing timeshare-cli v0.4.0 (https://github.com/o/r#abc)\\n' >&2\n\
         printf '   Fetch [==>      ] 45.20%%, 1.5MB/s\\r   Fetch [=====>   ] 80.00%%, 1.5MB/s\\r' >&2\n\
         printf '  Downloading crates ...\\n   Downloaded x v2\\n   Compiling x v2\\n    Building [==>   ] 1/2: x   \\r' >&2\n\
         printf '  Installing /h/.cargo/bin/timeshare\\n   Installed package `timeshare-cli v0.4.0` (executable `timeshare`)\\n' >&2",
    )?;
    let seen = RecordingObserver::new();
    fake.git_updater().update(&git_step(), &seen)?;
    let all = seen.seen();
    assert_eq!(all.first().map(phase), Some(InstallPhase::Fetching));
    let fetching = InstallProgress::new(InstallPhase::Fetching);
    assert!(
        all.contains(&fetching.clone().amount(Amount::percent(45))),
        "{all:?}"
    );
    assert!(
        all.contains(&fetching.amount(Amount::percent(80))),
        "{all:?}"
    );
    let phases: Vec<InstallPhase> = all.iter().map(phase).collect();
    let installing: Vec<usize> = (0..phases.len())
        .filter(|i| phases[*i] == InstallPhase::Installing)
        .collect();
    let building = phases.iter().rposition(|p| *p == InstallPhase::Building);
    assert_eq!(installing.len(), 1, "{all:?}");
    assert!(building < installing.first().copied(), "{all:?}");
    assert!(
        all.iter()
            .any(|p| p.detail.as_deref() == Some("/h/.cargo/bin/timeshare")),
        "{all:?}"
    );
    assert_eq!(phases.last(), Some(&InstallPhase::Checking));
    Ok(())
}

#[test]
fn redraws_that_are_not_bars_stay_out_of_the_error_text_of_a_404() -> TestResult {
    // Cargo redraws these with a bare `\r` and no `[`. They must not push the real lines out
    // of the 20-line tail, and the error that follows a `\r` on the same line must survive.
    let fake = Fake::new(
        "printf 'error: failed to get `x` as a dependency\\n\\nCaused by:\\n  download of x failed\\n' >&2\n\
         i=1\n\
         while [ $i -le 25 ]; do\n\
           printf ' Downloading 3 crates, remaining bytes: 1.2MiB   \\r  Fetch 12 complete; 1 pending\\r Downloading 0 crates\\r' >&2\n\
           i=$((i+1))\n\
         done\n\
         printf '   Checkout [==>  ] 3/9   \\rerror: failed to download from `https://h/x/404`\\n' >&2\n\
         exit 101",
    )?;
    let seen = RecordingObserver::new();
    let Err(InstallError::Tool { message, .. }) = fake.git_updater().update(&git_step(), &seen)
    else {
        return Err("expected a tool error".into());
    };
    assert_eq!(
        message,
        "error: failed to get `x` as a dependency\n\nCaused by:\n  download of x failed\nerror: failed to download from `https://h/x/404`"
    );
    // Every redraw still reaches the observer.
    let all = seen.seen();
    assert!(
        all.contains(
            &InstallProgress::new(InstallPhase::Downloading)
                .detail("3 crates, remaining bytes: 1.2MiB")
        ),
        "{all:?}"
    );
    assert!(
        all.contains(&InstallProgress::new(InstallPhase::Fetching).amount(Amount::items(12, 13))),
        "{all:?}"
    );
    Ok(())
}

#[test]
fn a_watched_and_a_quiet_failure_give_the_same_text() -> TestResult {
    // CRLF line ends, blank lines and trailing blanks go through one tail for both.
    let body = "printf 'one  \\r\\n\\r\\ntwo \\n\\nthree\\r\\n' >&2\nexit 101";
    let fake = Fake::new(body)?;
    let text = |observer: &dyn timeshare_app::ports::install::InstallObserver| match fake
        .git_updater()
        .update(&git_step(), observer)
    {
        Err(InstallError::Tool { message, .. }) => Ok(message),
        other => Err(format!("expected a tool error, got {other:?}")),
    };
    assert_eq!(text(&Unobserved)?, text(&RecordingObserver::new())?);
    assert_eq!(text(&Unobserved)?, "one  \n\ntwo \n\nthree");
    Ok(())
}

#[test]
fn crates_io_update_reports_the_index_and_the_crates() -> TestResult {
    let fake = Fake::new(
        "printf '    Updating crates.io index\\n  Downloading crates ...\\n   Downloaded timeshare-cli v0.4.0\\n' >&2",
    )?;
    let seen = RecordingObserver::new();
    fake.crates_io_updater()
        .update(&BinaryStep::CratesIo, &seen)?;
    let all = seen.seen();
    assert_eq!(all.first().map(phase), Some(InstallPhase::Checking));
    assert!(
        all.contains(&InstallProgress::new(InstallPhase::Fetching).detail("crates.io index")),
        "{all:?}"
    );
    assert!(
        all.contains(
            &InstallProgress::new(InstallPhase::Downloading).detail("timeshare-cli v0.4.0")
        ),
        "{all:?}"
    );
    Ok(())
}

#[test]
fn the_probe_build_is_reported_as_building_then_checking() -> TestResult {
    let fake = Fake::new(&format!(
        "printf '    Building [==>   ] 1/2: a   \\r' >&2\n{}",
        installs_into_root(r#"{"ok":true,"data":{"state_schema":7}}"#)
    ))?;
    let seen = RecordingObserver::new();
    assert_eq!(
        fake.path_updater().new_state_schema(&path_step(), &seen)?,
        Some(7)
    );
    let phases: Vec<InstallPhase> = seen.seen().iter().map(phase).collect();
    assert_eq!(phases.first(), Some(&InstallPhase::Building));
    assert_eq!(phases.last(), Some(&InstallPhase::Checking));
    assert!(
        seen.seen()
            .iter()
            .any(|p| p.amount == Some(Amount::items(1, 2)))
    );
    Ok(())
}

#[test]
fn a_failed_watched_build_keeps_the_compiler_error_and_drops_the_bars() -> TestResult {
    let fake = Fake::new(
        "printf '   Compiling a v1.0.0\\n    Building [==>   ] 0/1: a   \\rerror[E0425]: cannot find `x`\\n --> src/lib.rs:1:1\\n' >&2\n\
         printf '    Building [==>   ] 0/1: a   \\r    Building [===>  ] 0/1: a   \\r' >&2\n\
         printf 'error: could not compile `a`\\n' >&2\nexit 101",
    )?;
    let seen = RecordingObserver::new();
    let Err(InstallError::Tool { tool, message }) = fake.path_updater().update(&path_step(), &seen)
    else {
        return Err("expected a tool error".into());
    };
    assert_eq!(tool, "cargo");
    assert_eq!(
        message,
        "   Compiling a v1.0.0\nerror[E0425]: cannot find `x`\n --> src/lib.rs:1:1\nerror: could not compile `a`"
    );
    Ok(())
}

#[test]
fn a_watched_failure_without_stderr_names_the_command() -> TestResult {
    let fake = Fake::new("exit 3")?;
    let Err(InstallError::Tool { message, .. }) = fake
        .git_updater()
        .update(&git_step(), &RecordingObserver::new())
    else {
        return Err("expected a tool error".into());
    };
    assert!(message.ends_with("exited with exit status: 3"), "{message}");
    Ok(())
}

#[test]
fn a_watched_run_still_waits_for_a_grandchild_that_holds_the_pipe() -> TestResult {
    let fake = Fake::new("sleep 1 &\nexit 0")?;
    let start = std::time::Instant::now();
    fake.git_updater()
        .update(&git_step(), &RecordingObserver::new())?;
    assert!(start.elapsed() >= std::time::Duration::from_millis(900));
    Ok(())
}

#[test]
fn a_long_watched_failure_keeps_the_last_20_lines() -> TestResult {
    let fake =
        Fake::new("i=1\nwhile [ $i -le 30 ]; do echo \"line $i\" >&2; i=$((i+1)); done\nexit 101")?;
    let Err(InstallError::Tool { message, .. }) = fake
        .git_updater()
        .update(&git_step(), &RecordingObserver::new())
    else {
        return Err("expected a tool error".into());
    };
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(
        (lines.len(), lines[0], lines[19]),
        (20, "line 11", "line 30")
    );
    Ok(())
}
