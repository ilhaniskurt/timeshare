//! The text of the commands for a human at a terminal: a table, marks, an error, and the same
//! output byte for byte when stdout is a pipe.

mod support;

use std::time::Duration;
use support::detached::Detached;
use support::pty::Pty;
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

/// A `web` instance that a human started and holds.
fn with_web() -> TestResult<Detached> {
    let world = world()?;
    let out = world.run(None, &["up", "web"])?;
    assert!(out.status.success(), "{out:?}");
    Ok(world)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn ls_on_a_terminal_is_a_table_with_a_state_dot_and_a_cyan_url() -> TestResult {
    let world = with_web()?;
    let pty = Pty::start(&world, &["ls"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    let rows: Vec<&str> = screen.lines().collect();
    assert!(rows[0].starts_with("  SERVICE"), "{screen}");
    for word in ["STATE", "URL", "HELD BY", "CHECKOUT"] {
        assert!(rows[0].contains(word), "{screen}");
    }
    assert!(rows[1].starts_with("  web"), "{screen}");
    assert!(rows[1].contains("● ready"), "{screen}");
    assert!(rows[1].contains("http://localhost:"), "{screen}");
    let raw = text(&pty.raw());
    assert!(raw.contains("\x1b[38;5;2m●"), "{raw:?}");
    assert!(raw.contains("\x1b[38;5;6mhttp://localhost:"), "{raw:?}");
    assert!(raw.contains("\x1b[2mSERVICE"), "{raw:?}");
    Ok(())
}

#[test]
fn doctor_on_a_terminal_has_sections_and_a_mark_for_each_check() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["doctor"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    for row in ["  Session", "  Project", "  Install", "  State"] {
        assert!(screen.lines().any(|r| r == row), "{row}: {screen}");
    }
    assert!(screen.contains("✔ identity"), "{screen}");
    assert!(screen.contains("✔ config"), "{screen}");
    assert!(screen.contains("demo (1 services)"), "{screen}");
    Ok(())
}

#[test]
fn an_error_on_a_terminal_is_a_red_cross_and_its_message() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["logs", "nope"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 17, "{}", pty.screen());
    let screen = pty.screen();
    assert!(screen.starts_with("  ✖ "), "{screen}");
    assert!(!screen.contains("timeshare:"), "{screen}");
    assert!(
        text(&pty.raw()).contains("\x1b[38;5;1m✖"),
        "{:?}",
        pty.raw()
    );
    Ok(())
}

#[test]
fn no_color_keeps_the_layout_and_the_marks_but_writes_no_escape() -> TestResult {
    let world = with_web()?;
    for args in [&["ls"][..], &["doctor"], &["logs", "nope"]] {
        let pty = Pty::start(&world, args, &[("NO_COLOR", "1")])?;
        pty.exit_code(LIMIT)?;
        let raw = text(&pty.raw());
        assert!(!raw.contains('\x1b'), "{args:?}: {raw:?}");
    }
    let pty = Pty::start(&world, &["ls"], &[("NO_COLOR", "1")])?;
    pty.exit_code(LIMIT)?;
    assert!(pty.screen().contains("● ready"), "{}", pty.screen());
    let pty = Pty::start(&world, &["logs", "nope"], &[("NO_COLOR", "1")])?;
    pty.exit_code(LIMIT)?;
    assert!(pty.screen().contains("✖"), "{}", pty.screen());
    Ok(())
}

#[test]
fn a_piped_stdout_gets_the_plain_text_while_stderr_is_a_terminal() -> TestResult {
    let world = with_web()?;
    let plain = world.run(None, &["ls"])?;
    assert!(plain.status.success());
    let pty = Pty::start_piped(&world, &["ls"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert_eq!(pty.piped_stdout()?, plain.stdout);
    let screen = pty.screen();
    assert_eq!(
        screen.trim(),
        "",
        "nothing is left on the terminal: {screen:?}"
    );
    Ok(())
}

#[test]
fn an_error_with_a_piped_stdout_is_still_styled_on_stderr() -> TestResult {
    let world = world()?;
    let pty = Pty::start_piped(&world, &["logs", "nope"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 17, "{}", pty.screen());
    assert_eq!(pty.piped_stdout()?, b"");
    assert!(pty.screen().starts_with("  ✖ "), "{}", pty.screen());
    Ok(())
}

#[test]
fn help_is_colored_on_a_terminal_and_plain_in_a_pipe() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["--help"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert!(text(&pty.raw()).contains("\x1b[32m"), "{:?}", pty.raw());
    let piped = world.run(None, &["--help"])?;
    assert!(!text(&piped.stdout).contains('\x1b'));
    let pty = Pty::start_piped(&world, &["--help"], &[])?;
    pty.exit_code(LIMIT)?;
    assert_eq!(pty.piped_stdout()?, piped.stdout);
    Ok(())
}
