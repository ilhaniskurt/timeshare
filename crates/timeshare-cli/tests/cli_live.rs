//! `up`, `restart` and `dev up` on a terminal: rows that move while a service starts, and a
//! calm screen when they end.

mod support;

use std::time::Duration;
use support::detached::Detached;
use support::pty::Pty;
use timeshare_app::testing::TestResult;

/// `api` answers after about a second; `web` waits for it and answers after another second and a half.
const CONFIG: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "sleep 0.8; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
linger = "1s"

[services.web]
runtime = "command"
cmd = ["sh", "-c", "echo 'vite: pre-bundling dependencies'; sleep 1.5; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
depends_on = ["api"]
linger = "1s"
"#;

/// `api` exits at once.
const BROKEN: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "echo boom-from-api; exit 3"]
ready = { http = "/" }
"#;

/// `api` is fine; `web` waits for it and then exits at once.
const WEB_FAILS: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["sh", "-c", "sleep 0.5; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
linger = "1s"

[services.web]
runtime = "command"
cmd = ["sh", "-c", "echo boom-from-web; exit 3"]
ready = { http = "/" }
depends_on = ["api"]
linger = "1s"

[profiles.default]
services = ["web"]
mode = "here"
"#;

const NEEDLES: &[&str] = &["http.server"];
const LIMIT: Duration = Duration::from_secs(30);
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

fn world() -> TestResult<Detached> {
    Detached::new(CONFIG, NEEDLES)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn has_spinner(s: &str) -> bool {
    s.chars().any(|c| SPINNER.contains(&c))
}

/// The screen once the command has ended with exit 0: no spinner, no row that still waits,
/// no log gutter.
#[track_caller]
fn assert_calm(pty: &Pty) {
    let screen = pty.screen();
    assert!(!has_spinner(&screen), "{screen}");
    for gone in ["starting", "○", "│", "waits"] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
}

#[test]
fn up_shows_the_service_starting_then_ready_and_leaves_no_spinner() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["up", "web"], &[])?;
    pty.wait_until("a starting row", LIMIT, |s| {
        s.contains("web  starting") && s.contains("✔ api  ready")
    })?;
    pty.wait_text("│ vite: pre-bundling dependencies")?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(screen.contains("✔ api  ready"), "{screen}");
    assert!(screen.contains("✔ web  ready"), "{screen}");
    assert!(shows_a_start_time(&screen), "{screen}");
    assert_calm(&pty);
    let raw = text(&pty.raw());
    assert!(
        raw.contains("Resolving services") || raw.contains("starting"),
        "{raw:?}"
    );
    assert!(
        !raw.contains("\x1b[?25l"),
        "the cursor stays visible: {raw:?}"
    );
    Ok(())
}

/// A ready row ends with `started  <seconds>.<tenth>s`. The value depends on the load of the
/// machine.
fn shows_a_start_time(screen: &str) -> bool {
    screen.split("started  ").skip(1).any(|rest| {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let mut after = rest.chars().skip(digits);
        digits > 0
            && after.next() == Some('.')
            && after.next().is_some_and(|c| c.is_ascii_digit())
            && after.next() == Some('s')
    })
}

#[test]
fn a_service_that_waits_for_another_shows_what_it_waits_for() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["up", "web"], &[])?;
    pty.wait_until("a waiting row", LIMIT, |s| s.contains("web  waits for api"))?;
    assert!(pty.screen().contains("○ web"), "{}", pty.screen());
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert_calm(&pty);
    Ok(())
}

#[test]
fn a_service_that_fails_leaves_only_the_error() -> TestResult {
    let world = Detached::new(BROKEN, NEEDLES)?;
    let pty = Pty::start(&world, &["up", "api"], &[])?;
    let code = pty.exit_code(LIMIT)?;
    assert_ne!(code, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(screen.contains("✖"), "{screen}");
    assert!(screen.contains("boom-from-api"), "{screen}");
    assert!(!has_spinner(&screen), "{screen}");
    for gone in ["starting", "○", "Resolving"] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
    Ok(())
}

#[test]
fn with_stdout_piped_the_rows_are_on_stderr_and_stdout_is_plain() -> TestResult {
    let world = world()?;
    let pty = Pty::start_piped(&world, &["up", "web"], &[])?;
    pty.wait_text("web  starting")?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert_eq!(pty.screen().trim(), "", "{}", pty.screen());
    let out = text(&pty.piped_stdout()?);
    assert!(!out.contains('\x1b'), "{out:?}");
    assert!(!has_spinner(&out), "{out:?}");
    assert!(out.contains("web  http://localhost:"), "{out:?}");
    assert!(out.contains("  started"), "{out:?}");
    assert!(!out.contains("1."), "no seconds in the plain text: {out:?}");
    Ok(())
}

#[test]
fn a_piped_stderr_gets_no_rows_and_no_escape() -> TestResult {
    let world = world()?;
    let out = world.run(None, &["up", "web"])?;
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{:?}", text(&out.stderr));
    assert!(!text(&out.stdout).contains('\x1b'));
    Ok(())
}

#[test]
fn restart_shows_the_service_restarting_then_ready() -> TestResult {
    let world = world()?;
    let up = world.run(None, &["up", "web"])?;
    assert!(up.status.success(), "{up:?}");
    let pty = Pty::start(&world, &["restart", "web"], &[])?;
    pty.wait_until("a starting row", LIMIT, |s| s.contains("web  starting"))?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(screen.contains("✔ web  ready"), "{screen}");
    assert!(screen.contains("restarted"), "{screen}");
    assert_calm(&pty);
    Ok(())
}

#[test]
fn dev_up_draws_the_rows_and_ends_with_the_summary_on_stdout() -> TestResult {
    let world = world()?;
    let pty = Pty::start(&world, &["dev", "up"], &[])?;
    pty.wait_until("a starting row", LIMIT, |s| s.contains("web  starting"))?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    assert!(screen.contains("✔ api  ready"), "{screen}");
    assert!(screen.contains("✔ web  ready"), "{screen}");
    assert_calm(&pty);
    let raw = text(&pty.raw());
    assert!(
        !raw.contains("waits for api\r\n  "),
        "no plain lines: {raw:?}"
    );
    Ok(())
}

#[test]
fn dev_up_with_stdout_piped_streams_the_plain_lines_and_draws_the_rows_on_stderr() -> TestResult {
    let world = world()?;
    let pty = Pty::start_piped(&world, &["dev", "up"], &[])?;
    pty.wait_until("a starting row", LIMIT, |s| s.contains("web  starting"))?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let out = text(&pty.piped_stdout()?);
    assert!(out.contains("web  waits for api"), "{out:?}");
    assert!(out.contains("started"), "{out:?}");
    assert!(!out.contains('\x1b') && !has_spinner(&out), "{out:?}");
    assert_eq!(
        pty.screen().trim(),
        "",
        "the rows are gone: {}",
        pty.screen()
    );
    assert!(has_spinner(&text(&pty.raw())));
    Ok(())
}

/// The rows of services that are up come above the error of the one that failed.
#[track_caller]
fn assert_settled_above_the_error(pty: &Pty) {
    let screen = pty.screen();
    let up = screen.find("✔ api  ready");
    let error = screen.find("✖ web");
    assert!(up.is_some() && error.is_some() && up < error, "{screen}");
    assert!(screen.contains("http://localhost:"), "{screen}");
    assert!(!has_spinner(&screen), "{screen}");
    for gone in ["starting", "○", "waits"] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
}

#[test]
fn dev_up_that_fails_shows_the_services_that_are_up_above_the_error() -> TestResult {
    let world = Detached::new(WEB_FAILS, NEEDLES)?;
    let pty = Pty::start(&world, &["dev", "up"], &[])?;
    assert_ne!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert_settled_above_the_error(&pty);
    assert!(pty.screen().contains("boom-from-web"), "{}", pty.screen());
    Ok(())
}

#[test]
fn up_that_fails_in_a_later_layer_shows_the_services_that_are_up_above_the_error() -> TestResult {
    let world = Detached::new(WEB_FAILS, NEEDLES)?;
    let pty = Pty::start(&world, &["up", "web"], &[])?;
    assert_ne!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    assert_settled_above_the_error(&pty);
    Ok(())
}

#[test]
fn dev_up_keeps_the_branch_of_a_started_service_in_its_summary() -> TestResult {
    let world = world()?;
    let branch = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(world.repo.path())
        .output()?;
    let branch = text(&branch.stdout).trim().to_owned();
    assert_ne!(branch, "");
    let pty = Pty::start(&world, &["dev", "up"], &[])?;
    assert_eq!(pty.exit_code(LIMIT)?, 0, "{}", pty.screen());
    let screen = pty.screen();
    let notes = screen.lines().filter(|l| l.trim() == branch).count();
    assert_eq!(notes, 2, "one dim note row for each service: {screen}");
    Ok(())
}
