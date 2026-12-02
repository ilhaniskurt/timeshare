//! `update` and `setup` on a terminal: the steps move while the work runs, a bar shows
//! counts, and the screen ends calm. The binary runs against a fake `cargo` that draws a
//! progress bar and a fake `claude`, in a temp HOME and `CARGO_HOME` (see `cli_update`).
//!
//! SAFETY: never run `timeshare update` or `setup` by hand outside such a world.

mod support;

use std::fs;
use support::install::{FAKE_CLAUDE, InstallWorld, PROGRESS_CARGO, SLOW_CLAUDE};
use support::pty::Pty;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::fingerprint::{Fingerprint, ReloadMode};
use timeshare_domain::ids::{InstanceKey, ProjectId, ServiceName};
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::time::Timestamp;
use timeshare_infra::JsonStateStore;

const FAKES: &[(&str, &str)] = &[("cargo", PROGRESS_CARGO), ("claude", FAKE_CLAUDE)];
const SLOW_FAKES: &[(&str, &str)] = &[("cargo", PROGRESS_CARGO), ("claude", SLOW_CLAUDE)];
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SIZE: (u16, u16) = (100, 30);

fn has_spinner(s: &str) -> bool {
    s.chars().any(|c| SPINNER.contains(&c))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The screen after a good end: no spinner, no step that waits, no bar.
#[track_caller]
fn assert_calm(pty: &Pty) {
    let screen = pty.screen();
    assert!(!has_spinner(&screen), "{screen}");
    for gone in [
        "○ Installing",
        "○ Building",
        "○ Downloading",
        "○ Reinstalling plugin",
        "○ Updating plugin",
        "━",
        "╸",
        "building timeshare",
        "Building the new version",
    ] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
}

/// The screen after the work of a source: the bar was in the raw bytes with its counts.
#[track_caller]
fn assert_a_bar_with_counts(pty: &Pty) {
    let raw = text(&pty.raw());
    assert!(raw.contains('━'), "{raw:?}");
    assert!(raw.contains("3/6"), "{raw:?}");
}

#[test]
fn update_of_a_local_checkout_shows_the_probe_then_the_install_and_ends_calm() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    pty.wait_until("the probe with a bar", support::pty::SHOW, |s| {
        s.contains("Building the new version") && s.contains("━") && s.contains("/6")
    })?;
    pty.wait_until("the install row", support::pty::SHOW, |s| {
        s.contains("✔ Building the new version") && s.contains("Installing")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    assert_a_bar_with_counts(&pty);
    assert_calm(&pty);
    let screen = pty.screen();
    assert!(
        screen.contains(concat!("✔ binary   ", env!("CARGO_PKG_VERSION"), " ("))
            && screen.contains(concat!(" → ", env!("CARGO_PKG_VERSION"), " (")),
        "{screen}"
    );
    assert!(screen.contains("restart Claude Code"), "{screen}");
    Ok(())
}

#[test]
fn update_from_cargo_git_shows_the_fetch_then_the_build() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_by_cargo_from("git+https://github.com/o/r#a1b2c3d4e5f6")?;
    world.cargo_prints(
        "    Updating git repository `https://github.com/o/r`\n   Fetch [==>      ] 45.20%, 1.5MB/s\r   Fetch [=====>   ] 80.00%, 1.5MB/s\r\n",
    )?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    pty.wait_until("the build bar", support::pty::SHOW, |s| {
        s.contains("Building") && s.contains("/6")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    assert_a_bar_with_counts(&pty);
    assert_calm(&pty);
    Ok(())
}

#[test]
fn update_from_crates_io_shows_the_build() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_by_cargo_from("registry+https://github.com/rust-lang/crates.io-index")?;
    world.cargo_prints("    Updating crates.io index\n  Downloading crates ...\n   Downloaded timeshare-cli v0.4.0\n")?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    pty.wait_until("the build bar", support::pty::SHOW, |s| {
        s.contains("Building") && s.contains("/6")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    assert_a_bar_with_counts(&pty);
    assert_calm(&pty);
    Ok(())
}

#[test]
fn the_plugin_step_shows_the_claude_command() -> TestResult {
    let world = InstallWorld::new(SLOW_FAKES)?;
    world.installed_from(&world.checkout())?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    pty.wait_until("the plugin step", support::pty::SHOW, |s| {
        s.contains("Reinstalling plugin") && s.contains("claude plugin")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    assert_calm(&pty);
    assert!(
        text(&pty.raw()).contains("claude plugin"),
        "the command was shown"
    );
    Ok(())
}

#[test]
fn a_failed_build_leaves_the_finished_steps_above_the_error_and_no_bar() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.flag("cargo_fail")?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    assert_ne!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(!has_spinner(&screen), "{screen}");
    for gone in ["○ Installing", "○ Reinstalling", "━", "╸"] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
    assert!(screen.contains("✖"), "{screen}");
    assert!(
        screen.contains("could not compile timeshare-cli"),
        "{screen}"
    );
    assert!(
        !screen.contains("Building ["),
        "no progress line in the error: {screen}"
    );
    assert!(
        !screen.contains("✔ Installing"),
        "a failed step is not done: {screen}"
    );
    let done = screen.find("✔ Building the new version");
    let error = screen.find("✖");
    assert!(
        done.is_some() && done < error,
        "the finished step is above: {screen}"
    );
    Ok(())
}

#[test]
fn a_failed_probe_build_is_not_shown_as_done() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.flag("probe_fail")?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    assert_ne!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(!has_spinner(&screen), "{screen}");
    assert!(screen.contains("✖"), "{screen}");
    assert!(screen.contains("could not compile the probe"), "{screen}");
    for gone in [
        "✔ Building the new version",
        "✔ Installing",
        "━",
        "○ Installing",
    ] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
    Ok(())
}

#[test]
fn a_failed_plugin_command_of_setup_is_not_shown_as_done() -> TestResult {
    let world = InstallWorld::new(SLOW_FAKES)?;
    world.flag("claude_fail")?;
    let pty = world.pty(&["setup", "cc", "--yes"], SIZE)?;
    let code = pty.exit_code(support::pty::SHOW)?;
    let screen = pty.screen();
    assert_ne!(code, 0, "{screen}");
    assert!(!screen.contains("✔ Setting up plugin"), "{screen}");
    assert!(!has_spinner(&screen), "{screen}");
    Ok(())
}

#[test]
fn the_prompt_is_answered_in_the_pty_and_the_steps_start_after_it() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let pty = world.pty(&["update"], SIZE)?;
    pty.wait_text("Continue? [y/N]")?;
    assert!(!has_spinner(&pty.screen()), "{}", pty.screen());
    pty.send(b"y\r")?;
    pty.wait_until("the probe", support::pty::SHOW, |s| {
        s.contains("Building the new version")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    assert_calm(&pty);
    Ok(())
}

/// A running instance in the state dir, so that a new state schema asks to stop it.
fn running_instance(world: &InstallWorld) -> TestResult {
    let root = fs::canonicalize(world.repo.path())?;
    let key = InstanceKey {
        project: ProjectId::derive("demo", &root.join(".git")),
        service: ServiceName("web".into()),
        checkout: root,
        ordinal: 0,
        variant: None,
    };
    let id = key.id();
    let inst = Instance {
        state: InstanceState::Ready,
        port: 20500,
        url: "http://localhost:20500".into(),
        fingerprint_at_start: Fingerprint {
            full: "f".into(),
            groups: std::collections::BTreeMap::new(),
        },
        reload: ReloadMode::NoReload,
        log_path: world
            .state
            .path()
            .join("logs")
            .join(format!("{}.log", id.0)),
        ..testing::instance(key, Timestamp(1))
    };
    JsonStateStore::new(world.state.path().to_path_buf()).put_instance(&inst)?;
    Ok(())
}

#[test]
fn the_area_is_gone_before_the_question_about_the_running_instances() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.new_schema(3)?;
    running_instance(&world)?;
    let pty = world.pty(&["update"], SIZE)?;
    pty.wait_text("Continue? [y/N]")?;
    pty.send(b"y\r")?;
    pty.wait_until("the question", support::pty::SHOW, |s| {
        s.contains("state schema 3")
    })?;
    let screen = pty.screen();
    assert!(!has_spinner(&screen), "{screen}");
    assert!(!screen.contains('━'), "{screen}");
    assert!(!screen.contains("○ Installing"), "{screen}");
    assert!(!screen.contains("Building the new version"), "{screen}");
    pty.send(b"n\r")?;
    assert_ne!(pty.exit_code(support::pty::SHOW)?, 100, "{}", pty.screen());
    assert!(
        pty.screen().contains("update cancelled"),
        "{}",
        pty.screen()
    );
    Ok(())
}

#[test]
fn setup_shows_its_step_with_the_claude_command_and_ends_calm() -> TestResult {
    let world = InstallWorld::new(SLOW_FAKES)?;
    let pty = world.pty(&["setup", "cc", "--yes"], SIZE)?;
    pty.wait_until("the setup step", support::pty::SHOW, |s| {
        s.contains("Setting up plugin") && s.contains("claude plugin")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(!has_spinner(&screen), "{screen}");
    assert!(!screen.contains("Setting up plugin"), "{screen}");
    assert!(
        screen.contains("restart Claude Code to load the plugin"),
        "{screen}"
    );
    Ok(())
}

#[test]
fn setup_remove_shows_its_step() -> TestResult {
    let world = InstallWorld::new(SLOW_FAKES)?;
    world.installed_from(&world.checkout())?;
    let pty = world.pty(&["setup", "cc", "--remove", "--yes"], SIZE)?;
    pty.wait_until("the remove step", support::pty::SHOW, |s| {
        s.contains("Removing plugin")
    })?;
    assert_eq!(pty.exit_code(support::pty::SHOW)?, 0, "{}", pty.screen());
    assert!(!has_spinner(&pty.screen()), "{}", pty.screen());
    Ok(())
}

#[test]
fn a_piped_stderr_gets_the_plain_lines_and_no_steps() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = world
        .command(&world.fakes_first(), &["update", "--yes"])
        .output()?;
    assert_eq!(out.status.code(), Some(0));
    let err = text(&out.stderr);
    assert!(
        err.contains("building timeshare with cargo; this can take a minute\n"),
        "{err:?}"
    );
    assert!(!err.contains('\x1b') && !has_spinner(&err), "{err:?}");
    Ok(())
}

#[test]
fn only_the_checkout_path_is_needed_for_the_probe_row() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_by_cargo_from("registry+https://github.com/rust-lang/crates.io-index")?;
    let pty = world.pty(&["update", "--yes"], SIZE)?;
    pty.exit_code(support::pty::SHOW)?;
    assert!(!pty.screen().contains("Building the new version"));
    assert!(
        !text(&pty.raw()).contains("Building the new version"),
        "no probe row"
    );
    Ok(())
}
