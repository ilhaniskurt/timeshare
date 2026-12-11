//! What the commands do with the terminal: a run that is not for people asks no question about
//! the terminal (no `tput` child), and a run for people on a pty works and leaves no spinner.

mod support;

use std::os::unix::ffi::OsStrExt;
use std::time::Duration;
use support::detached::{Detached, Mode, finish};
use support::pty::Pty;
use support::{host_path, write_script};
use tempfile::TempDir;
use timeshare_app::testing::TestResult;

const CONFIG: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

const NEEDLES: &[&str] = &["http.server"];
const LIMIT: Duration = Duration::from_secs(20);

fn world() -> TestResult<Detached> {
    Detached::new(CONFIG, NEEDLES)
}

/// `tput` that leaves a mark: crossterm runs it when it finds no terminal to ask.
fn fake_tput(bin: &TempDir, mark: &std::path::Path) -> TestResult {
    let script = format!("#!/bin/sh\necho called >> '{}'\necho 80\n", mark.display());
    write_script(&bin.path().join("tput"), &script)
}

/// Runs `args` in a session without a controlling terminal, with the fake `tput` first on
/// `PATH`, and says whether `tput` ran.
fn tput_ran(args: &[&str]) -> TestResult<bool> {
    let world = world()?;
    let bin = TempDir::new()?;
    let mark = bin.path().join("mark");
    fake_tput(&bin, &mark)?;
    let mut path = bin.path().as_os_str().as_bytes().to_vec();
    path.push(b':');
    path.extend_from_slice(host_path().as_bytes());
    let out_dir = TempDir::new_in(world.home.path())?;
    let mut cmd = world.command(Mode::Group, args, out_dir.path());
    cmd.env("PATH", std::ffi::OsStr::from_bytes(&path));
    assert!(cmd.status()?.success());
    finish(out_dir.path(), LIMIT).ok_or("the command did not end")?;
    Ok(mark.exists())
}

#[test]
fn a_plain_run_starts_no_child_to_ask_for_the_size() -> TestResult {
    assert!(!tput_ran(&["doctor"])?);
    assert!(!tput_ran(&["doctor", "--json"])?);
    assert!(!tput_ran(&["ls"])?);
    Ok(())
}

fn bytes_of(
    world: &Detached,
    args: &[&str],
    env: &[(&str, &str)],
) -> TestResult<(String, Vec<u8>)> {
    let pty = Pty::start(world, args, env)?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    Ok((pty.screen(), pty.raw()))
}

#[test]
fn a_human_on_a_terminal_gets_ls_and_doctor() -> TestResult {
    let world = world()?;
    let (ls, _) = bytes_of(&world, &["ls"], &[])?;
    assert!(
        ls.contains("No shared services are running here yet."),
        "{ls}"
    );
    let (doctor, _) = bytes_of(&world, &["doctor"], &[])?;
    assert!(doctor.contains("✔ identity"), "{doctor}");
    // A slow command may draw a spinner, but none may stay on the screen.
    for screen in [ls, doctor] {
        assert!(
            !screen
                .chars()
                .any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)),
            "{screen}"
        );
    }
    Ok(())
}

#[test]
fn an_agent_on_a_terminal_gets_no_styles() -> TestResult {
    let world = world()?;
    let (_, raw) = bytes_of(&world, &["doctor"], &[("TIMESHARE_SESSION", "agent-1")])?;
    let text = String::from_utf8_lossy(&raw);
    assert!(!text.contains('\x1b'), "{text:?}");
    Ok(())
}

#[test]
fn json_on_a_terminal_gets_no_styles() -> TestResult {
    let world = world()?;
    let (screen, raw) = bytes_of(&world, &["doctor", "--json"], &[])?;
    assert!(screen.contains("\"state_dir\""), "{screen}");
    let text = String::from_utf8_lossy(&raw);
    assert!(!text.contains('\x1b'), "{text:?}");
    Ok(())
}
