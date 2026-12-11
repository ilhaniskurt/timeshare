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

/// Whether the bytes set a color or a style (an SGR sequence). A cursor move is not one.
fn sets_a_style(raw: &str) -> bool {
    raw.split("\x1b[").skip(1).any(|rest| {
        rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';' || c == ':')
            .starts_with('m')
    })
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
fn no_color_keeps_the_layout_and_the_marks_but_writes_no_color() -> TestResult {
    let world = with_web()?;
    for args in [&["ls"][..], &["doctor"], &["logs", "nope"]] {
        let pty = Pty::start(&world, args, &[("NO_COLOR", "1")])?;
        pty.exit_code(LIMIT)?;
        let raw = text(&pty.raw());
        // A slow command draws a spinner, which moves the cursor.
        assert!(!sets_a_style(&raw), "{args:?}: {raw:?}");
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

const FAILING: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sh", "-c", "echo boom; echo second; exit 3"]
ready = { http = "/" }
linger = "1s"
"#;

/// What a run printed, stdout and then stderr.
fn printed(out: &std::process::Output) -> String {
    format!("{}{}", text(&out.stdout), text(&out.stderr))
}

/// What a terminal shows of `raw`: the pty turns each newline into a carriage return and one.
fn untty(raw: &[u8]) -> String {
    text(raw).replace("\r\n", "\n")
}

/// The same run of `args` on a terminal (with `env`) and in a pipe must print the same bytes.
fn assert_same_as_plain(
    world: &Detached,
    session: Option<&str>,
    env: &[(&str, &str)],
    args: &[&str],
) -> TestResult {
    let plain = world.run(session, args)?;
    let pty = Pty::start(world, args, env)?;
    pty.exit_code(LIMIT)?;
    let shown = untty(&pty.raw());
    assert!(!shown.contains('\x1b'), "{args:?}: {shown:?}");
    assert_eq!(shown, printed(&plain), "{args:?}");
    Ok(())
}

#[test]
fn an_agent_on_a_terminal_gets_the_plain_text_byte_for_byte() -> TestResult {
    let world = with_web()?;
    let env = [("TIMESHARE_SESSION", "agent-1")];
    for args in [&["ls"][..], &["doctor"], &["logs", "nope"], &["events"]] {
        assert_same_as_plain(&world, Some("agent-1"), &env, args)?;
    }
    Ok(())
}

#[test]
fn a_dumb_terminal_gets_the_plain_text_byte_for_byte() -> TestResult {
    let world = with_web()?;
    let env = [("TERM", "dumb")];
    for args in [
        &["ls"][..],
        &["logs", "nope"],
        &["sweep"],
        &["update", "--check"],
    ] {
        assert_same_as_plain(&world, None, &env, args)?;
    }
    Ok(())
}

/// `doctor` names the terminal in the identity of a human: the line is left out.
fn without_identity(text: &str) -> String {
    text.lines()
        .filter(|l| !l.starts_with("identity:"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn doctor_on_a_dumb_terminal_is_the_plain_text() -> TestResult {
    let world = world()?;
    let plain = world.run(None, &["doctor"])?;
    let pty = Pty::start(&world, &["doctor"], &[("TERM", "dumb")])?;
    pty.exit_code(LIMIT)?;
    let shown = untty(&pty.raw());
    assert!(!shown.contains('\x1b'), "{shown:?}");
    assert_eq!(without_identity(&shown), without_identity(&printed(&plain)));
    Ok(())
}

#[test]
fn a_failed_up_prints_the_same_error_on_a_dumb_terminal_and_in_a_pipe() -> TestResult {
    // Two worlds: the log of the service grows with each run.
    let piped = Detached::new(FAILING, &["boom"])?;
    let plain = piped.run(None, &["up"])?;
    assert_eq!(plain.status.code(), Some(14), "{plain:?}");
    let world = Detached::new(FAILING, &["boom"])?;
    let pty = Pty::start(&world, &["up"], &[("TERM", "dumb")])?;
    assert_eq!(pty.exit_code(LIMIT)?, 14, "{}", pty.screen());
    let shown = untty(&pty.raw());
    assert!(!shown.contains('\x1b'), "{shown:?}");
    assert_eq!(shown, printed(&plain));
    Ok(())
}

#[test]
fn a_failed_up_on_a_terminal_has_the_log_tail_behind_a_gutter() -> TestResult {
    let world = Detached::new(FAILING, &["boom"])?;
    let pty = Pty::start(&world, &["up"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 14, "{}", pty.screen());
    let screen = pty.screen();
    assert!(
        screen.starts_with("  ✖ web did not become ready: exited with code 3"),
        "{screen}"
    );
    assert!(screen.contains("    │ boom"), "{screen}");
    assert!(screen.contains("    │ second"), "{screen}");
    Ok(())
}

#[test]
fn an_agent_or_a_dumb_terminal_gets_a_help_and_a_usage_error_without_styles() -> TestResult {
    let world = world()?;
    for env in [&[("TIMESHARE_SESSION", "agent-1")][..], &[("TERM", "dumb")]] {
        for args in [&["--help"][..], &["ls", "--help"], &["no-such-command"]] {
            let pty = Pty::start(&world, args, env)?;
            pty.exit_code(LIMIT)?;
            let raw = text(&pty.raw());
            assert!(!raw.contains('\x1b'), "{env:?} {args:?}: {raw:?}");
        }
    }
    Ok(())
}

#[test]
fn a_quiet_sweep_shows_nothing_at_all_on_a_terminal() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["sweep", "--quiet"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert_eq!(pty.raw(), b"", "{:?}", pty.raw());
    Ok(())
}

#[test]
fn update_check_with_a_piped_stdout_is_the_plain_text_and_styled_on_stderr_only_when_it_asks()
-> TestResult {
    let world = world()?;
    let plain = world.run(None, &["update", "--check"])?;
    let pty = Pty::start_piped(&world, &["update", "--check"], &[])?;
    pty.exit_code(LIMIT)?;
    assert_eq!(pty.piped_stdout()?, plain.stdout);
    assert_eq!(pty.screen().trim(), "", "{}", pty.screen());
    Ok(())
}

#[test]
fn update_check_on_a_terminal_is_the_rich_block() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["update", "--check"], &[])?;
    pty.exit_code(LIMIT)?;
    let screen = pty.screen();
    assert!(screen.contains("binary"), "{screen}");
    assert!(screen.contains("update: "), "{screen}");
    assert!(
        screen
            .lines()
            .any(|r| r.starts_with("  ✔ ") || r.starts_with("  ✖ ")),
        "{screen}"
    );
    Ok(())
}

const FAILING_DEV: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sh", "-c", "echo boom; exit 3"]
ready = { http = "/" }
linger = "1s"

[profiles.default]
services = ["web"]
mode = "here"
"#;

#[test]
fn a_failed_dev_up_on_a_terminal_leaves_the_styled_failure_and_no_rows() -> TestResult {
    let world = Detached::new(FAILING_DEV, &["boom"])?;
    let pty = Pty::start(&world, &["dev", "up"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 14, "{}", pty.screen());
    let screen = pty.screen();
    assert!(!screen.contains("web  started"), "no plain line: {screen}");
    assert!(!screen.contains("starting"), "the rows are gone: {screen}");
    assert!(
        screen.contains("  ✖ web did not become ready: exited with code 3"),
        "{screen}"
    );
    assert!(screen.contains("    │ boom"), "{screen}");
    Ok(())
}

#[test]
fn a_failed_dev_up_with_stdout_piped_streams_its_plain_lines_and_ends_with_the_styled_failure()
-> TestResult {
    let world = Detached::new(FAILING_DEV, &["boom"])?;
    let pty = Pty::start_piped(&world, &["dev", "up"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 14, "{}", pty.screen());
    let out = String::from_utf8_lossy(&pty.piped_stdout()?).into_owned();
    assert!(out.contains("web  started"), "{out:?}");
    assert!(!out.contains('\x1b'), "{out:?}");
    let screen = pty.screen();
    assert!(
        screen.contains("  ✖ web did not become ready: exited with code 3"),
        "{screen}"
    );
    assert!(screen.contains("    │ boom"), "{screen}");
    Ok(())
}
