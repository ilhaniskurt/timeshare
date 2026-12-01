//! `timeshare view` on a pty: what it draws, how it ends, and what its keys do to the
//! claims of the human. The screen is the `vt100` emulation of everything the binary wrote.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use support::detached::{Detached, Mode, Seen};
use support::pty::{CTRL_C, CTRL_Q, CTRL_X, ENTER, Pty, SHOW, rfind};
use support::{WAIT, git_repo, host_path, wait_for, write_script};
use tempfile::TempDir;
use timeshare_app::ports::lock::Lock;
use timeshare_app::testing::TestResult;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::session::SessionKey;
use timeshare_platform_linux::lock::FlockLock;

/// `web` listens at once.
const FAST: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

/// `web` prints a line and listens 2 s later.
const SLOW: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sh", "-c", "echo hello-from-web; sleep 2; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
linger = "1s"
"#;

/// `web` prints escape codes that would clear the screen and set the title.
const ESCAPES: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sh", "-c", "printf '\\033[2J\\033]0;x\\007marker-line\\n'; exec python3 -I -m http.server $0 --bind 127.0.0.1", "{port}"]
ready = { http = "/" }
linger = "1s"
"#;

/// Two services of one project.
const TWO: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

const OTHER: &str = r#"name = "other"

[services.worker]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

/// Waits for a row of an instance that you started and hold: `you` in two columns.
fn wait_held_by_you(pty: &Pty) -> TestResult {
    pty.wait_until("an instance held by you", SHOW, |screen| {
        screen.lines().any(|row| {
            row.contains('◆') && row.contains("ready") && row.matches("you").count() >= 2
        })
    })
}

fn human() -> SessionKey {
    SessionKey::Human {
        uid: nix::unistd::getuid().as_raw(),
    }
}

const NEEDLES: &[&str] = &["http.server"];
const QUIT: Duration = Duration::from_secs(10);

fn world(config: &str) -> TestResult<Detached> {
    Detached::new(config, NEEDLES)
}

/// Starts the viewer and waits for its Home with the data of the project.
#[track_caller]
fn open(world: &Detached) -> TestResult<Pty> {
    let pty = Pty::start(world, &["view"], &[])?;
    pty.wait_text("0 Home")?;
    Ok(pty)
}

/// Opens the profile list of Home and launches the default profile.
#[track_caller]
fn launch_default(pty: &Pty) -> TestResult {
    pty.wait_text("press u")?;
    pty.send(b"u")?;
    pty.wait_text("Launch a profile")?;
    pty.send(ENTER)?;
    Ok(())
}

/// The text of the normal screen after the viewer left the alternate screen.
fn after_leave(pty: &Pty) -> TestResult<String> {
    const LEAVE: &[u8] = b"\x1b[?1049l";
    let raw = pty.raw();
    let leave = rfind(&raw, LEAVE).ok_or("the alternate screen was never left")?;
    Ok(String::from_utf8_lossy(&raw[leave + LEAVE.len()..]).into_owned())
}

/// The terminal is as it was: cooked, normal screen, cursor shown, no mouse reports; the
/// leave sequences came after the enter sequences.
#[track_caller]
fn assert_restored(pty: &Pty) -> TestResult {
    let raw = pty.raw();
    for (on, off) in [
        (&b"\x1b[?1049h"[..], &b"\x1b[?1049l"[..]),
        (b"\x1b[?1000h", b"\x1b[?1000l"),
        (b"\x1b[?1006h", b"\x1b[?1006l"),
        (b"\x1b[?25l", b"\x1b[?25h"),
    ] {
        let first = rfind(&raw, on).ok_or("a mode was never set")?;
        let last = rfind(&raw, off).ok_or("a mode was never reset")?;
        assert!(
            last > first,
            "{on:?} then {off:?}\n{:?}",
            String::from_utf8_lossy(&raw)
        );
    }
    assert_eq!(pty.modes(), (false, false, false));
    assert!(
        pty.termios()? == *pty.initial_termios(),
        "the terminal settings changed"
    );
    Ok(())
}

#[test]
fn first_frame_comes_before_any_store_read() -> TestResult {
    let world = world(FAST)?;
    // The project lock is held and git sleeps: a first frame that waits for either is late.
    let state = world.state.path().to_path_buf();
    let common = fs::canonicalize(world.repo.path())?.join(".git");
    let _lock = FlockLock::new(state).project(&ProjectId::derive("demo", &common))?;
    let bin = TempDir::new()?;
    write_script(&bin.path().join("git"), "#!/bin/sh\nexec sleep 5\n")?;
    let path = format!("{}:{}", bin.path().display(), host_path().to_string_lossy());
    // Whatever the slow git leaves behind goes with the test.
    let _gone = KillWithPath(format!("PATH={path}"));

    let pty = Pty::start(&world, &["view"], &[("PATH", &path)])?;

    pty.wait_until("Home", Duration::from_secs(1), |s| s.contains("0 Home"))?;
    assert!(pty.since_start() < Duration::from_secs(2));
    // The quit does not wait for the git that still runs.
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(Duration::from_secs(3))?, 0);
    Ok(())
}

/// Kills, when it drops, every process whose environment has `marker`, each only while it is
/// still the process that was seen, and waits until they are gone.
struct KillWithPath(String);

impl KillWithPath {
    fn found(&self) -> Vec<Seen> {
        let Ok(proc) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        proc.flatten()
            .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok())
            .filter(|pid| support::alive(*pid))
            .filter(|pid| {
                fs::read(format!("/proc/{pid}/environ"))
                    .is_ok_and(|env| env.split(|b| *b == 0).any(|v| v == self.0.as_bytes()))
            })
            .filter_map(Seen::of)
            .collect()
    }
}

impl Drop for KillWithPath {
    fn drop(&mut self) {
        for seen in self.found() {
            seen.kill_now();
        }
        let gone = wait_for(Duration::from_secs(5), || self.found().is_empty());
        if !gone && !std::thread::panicking() {
            eprintln!("processes of the test are left: {}", self.found().len());
        }
    }
}

#[test]
fn q_restores_the_terminal() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    assert_eq!(pty.modes(), (true, true, true));

    pty.send(b"q")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)
}

#[test]
fn ctrl_c_restores_the_terminal() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;

    pty.send(CTRL_C)?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)
}

#[test]
fn sigterm_restores_the_terminal() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;

    pty.signal("TERM")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)
}

#[test]
fn sighup_restores_the_terminal() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;

    pty.signal("HUP")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)
}

#[test]
fn sigint_restores_the_terminal() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;

    pty.signal("INT")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)
}

#[cfg(debug_assertions)]
#[test]
fn a_panic_restores_the_terminal_before_its_message() -> TestResult {
    let world = world(FAST)?;
    let pty = Pty::start(&world, &["view"], &[("TIMESHARE_TEST_VIEW_PANIC", "1")])?;

    assert_eq!(pty.exit_code(QUIT)?, 101);

    assert_restored(&pty)?;
    let normal = after_leave(&pty)?;
    assert!(normal.contains("panicked"), "{normal:?}");
    Ok(())
}

#[test]
fn a_resize_draws_again_at_the_new_size() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    pty.wait_until("the footer on the last row", SHOW, |_| {
        pty.row(29).contains("q quit")
    })?;

    pty.resize(80, 24)?;

    pty.wait_until("the footer on the new last row", SHOW, |_| {
        pty.row(23).contains("q quit")
    })?;
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn output_shows_before_ready() -> TestResult {
    let world = world(SLOW)?;
    let pty = open(&world)?;

    launch_default(&pty)?;
    pty.wait_until("the tab of web", SHOW, |_| pty.row(0).contains("web"))?;
    pty.send(b"1")?;
    pty.wait_text("hello-from-web")?;

    // The server listens 2 s after it printed.
    let states: Vec<InstanceState> = world.instances()?.iter().map(|i| i.state).collect();
    assert!(
        !states.contains(&InstanceState::Ready),
        "the line shows before the instance is ready: {states:?}"
    );
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn q_during_a_run_keeps_the_launch() -> TestResult {
    let world = world(SLOW)?;
    let pty = open(&world)?;
    launch_default(&pty)?;
    pty.wait_until("the tab of web", SHOW, |_| pty.row(0).contains("web"))?;

    pty.send(b"q")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    let ready = wait_for(Duration::from_secs(40), || {
        world
            .stored()
            .iter()
            .any(|i| i.key.service.0 == "web" && i.state == InstanceState::Ready)
    });
    assert!(ready, "web did not start after q: {:?}", world.stored());
    Ok(())
}

/// Ends the claims of the human in the project at `cwd` when it drops.
struct DownOnDrop<'a> {
    world: &'a Detached,
    cwd: PathBuf,
}

impl Drop for DownOnDrop<'_> {
    fn drop(&mut self) {
        match self
            .world
            .start_in(Mode::Plain, &["dev", "down", "--all"], &self.cwd)
        {
            Ok(started) => {
                if started.finish().is_none() {
                    eprintln!("dev down in {} did not finish", self.cwd.display());
                }
            }
            Err(e) => eprintln!("dev down in {}: {e:?}", self.cwd.display()),
        }
    }
}

#[track_caller]
fn dev_up(world: &Detached, cwd: &Path) -> TestResult {
    let out = world
        .start_in(Mode::Plain, &["dev", "up"], cwd)?
        .finish()
        .ok_or("dev up did not finish")?;
    assert_eq!(out.status.code(), Some(0), "{}", support::show(&out));
    Ok(())
}

fn held(instances: &[Instance], project: &str) -> Vec<String> {
    instances
        .iter()
        .filter(|i| i.key.project.0.starts_with(project) && !i.holders.is_empty())
        .map(|i| i.key.service.0.clone())
        .collect()
}

/// Claims in two projects; a leave key in the viewer of the first drops only its own.
/// `then` checks the rest with the text of the normal screen.
#[track_caller]
fn leave_this_project_only(
    key: &[u8],
    then: impl FnOnce(&Detached, &str) -> TestResult,
) -> TestResult {
    let world = world(TWO)?;
    let other = git_repo(|dir| Ok(fs::write(dir.join("timeshare.toml"), OTHER)?))?;
    let _down = DownOnDrop {
        world: &world,
        cwd: other.path().to_path_buf(),
    };
    dev_up(&world, world.repo.path())?;
    dev_up(&world, other.path())?;
    let before = world.instances()?;
    assert_eq!(held(&before, "demo").len(), 2, "{before:?}");
    assert_eq!(held(&before, "other"), ["worker"], "{before:?}");
    let pty = open(&world)?;
    wait_held_by_you(&pty)?;

    pty.send(key)?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    let after = world.instances()?;
    assert_eq!(held(&after, "demo"), Vec::<String>::new(), "{after:?}");
    assert_eq!(held(&after, "other"), ["worker"], "{after:?}");
    let normal = after_leave(&pty)?;
    let lines: Vec<&str> = normal
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("left "))
        .collect();
    assert_eq!(lines.len(), 2, "{normal:?}");
    assert!(lines.iter().any(|l| l.starts_with("left web")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("left api")), "{lines:?}");
    then(&world, &normal)
}

/// After `Q` the instances linger: nothing says it stopped them.
fn assert_nothing_stopped(normal: &str) {
    assert!(!normal.contains("stopped "), "{normal:?}");
}

#[test]
fn ctrl_q_leaves_this_project_only() -> TestResult {
    leave_this_project_only(CTRL_Q, |_, normal| {
        assert_nothing_stopped(normal);
        Ok(())
    })
}

#[test]
fn shift_q_leaves_this_project_only() -> TestResult {
    leave_this_project_only(b"Q", |_, normal| {
        assert_nothing_stopped(normal);
        Ok(())
    })
}

#[test]
fn ctrl_x_leaves_and_stops_this_projects_own() -> TestResult {
    leave_this_project_only(CTRL_X, |world, normal| {
        let lines: Vec<&str> = normal
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("stopped "))
            .collect();
        assert_eq!(lines.len(), 2, "{normal:?}");
        assert!(
            lines.iter().any(|l| l.starts_with("stopped web")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("stopped api")),
            "{lines:?}"
        );
        let down = wait_for(WAIT, || {
            world.instances().is_ok_and(|all| {
                all.iter()
                    .filter(|i| i.key.project.0.starts_with("demo"))
                    .all(|i| i.state.is_leaving())
            })
        });
        assert!(down, "demo still runs: {:?}", world.instances()?);
        Ok(())
    })
}

/// The dev runs of `world` that have an end.
fn ended_runs(world: &Detached) -> usize {
    let projects = world.state.path().join("projects");
    fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|project| {
            fs::read_dir(project.path().join("dev-runs"))
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|entry| fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(|record| !record["value"]["end"].is_null())
        .count()
}

/// A leave key while a launch runs: the run ends and nothing claims after it.
#[track_caller]
fn leave_during_a_run(key: &[u8]) -> TestResult {
    let world = world(SLOW)?;
    let pty = open(&world)?;
    launch_default(&pty)?;
    pty.wait_until("the tab of web", SHOW, |_| pty.row(0).contains("web"))?;

    pty.send(key)?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    // The run ends cancelled, or has just finished: either way nothing claims after it.
    assert!(
        wait_for(Duration::from_secs(40), || ended_runs(&world) == 1),
        "the run did not end: {:?}",
        world.state_files()
    );
    let after = world.instances()?;
    assert_eq!(held(&after, "demo"), Vec::<String>::new(), "{after:?}");
    Ok(())
}

#[test]
fn ctrl_q_during_a_run_leaves_no_claim() -> TestResult {
    leave_during_a_run(CTRL_Q)
}

#[test]
fn x_during_a_run_leaves_no_claim() -> TestResult {
    leave_during_a_run(b"X")
}

#[test]
fn escape_codes_of_a_process_do_not_reach_the_terminal() -> TestResult {
    let world = world(ESCAPES)?;
    dev_up(&world, world.repo.path())?;
    let pty = open(&world)?;
    pty.wait_until("the tab of web", SHOW, |_| pty.row(0).contains("web"))?;

    pty.send(b"1")?;

    // The line of the process and the tab bar are on the screen together: nothing cleared it.
    pty.wait_until("the line and the tab bar", SHOW, |screen| {
        screen.contains("marker-line") && pty.row(0).contains("0 Home")
    })?;
    assert!(
        rfind(&pty.raw(), b"\x1b]0;x").is_none(),
        "the title of the process reached the terminal"
    );
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

/// `api` listens at once; the name is the one that `Detached` cleans up.
const API: &str = r#"name = "demo"

[services.api]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
linger = "1s"
"#;

#[test]
fn the_viewer_alone_starts_nothing_and_claims_nothing() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    pty.wait_text("press u")?;
    // Keys that move around and look do not start anything either.
    pty.send(b"?")?;
    pty.wait_text("Keys")?;
    pty.send(b"\x1b")?;
    // A lone Esc, as a terminal sends it: not the start of Alt+q.
    pty.wait_until("the help gone", SHOW, |screen| !screen.contains("Keys"))?;

    pty.send(b"q")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_eq!(world.instances()?, Vec::<Instance>::new());
    let files = world.state_files();
    let written: Vec<&String> = files
        .iter()
        .filter(|f| f.starts_with("sessions/") || f.starts_with("projects/"))
        .filter(|f| !f.contains(".lock"))
        .collect();
    assert_eq!(written, Vec::<&String>::new(), "{files:?}");
    Ok(())
}

#[test]
fn r_restarts_the_instance_of_the_tab() -> TestResult {
    let world = world(API)?;
    dev_up(&world, world.repo.path())?;
    let before = world.instances()?;
    let pty = open(&world)?;
    pty.wait_until("the tab of api", SHOW, |_| pty.row(0).contains("api"))?;
    pty.send(b"1")?;

    pty.send(b"r")?;

    pty.wait_text("restarted api")?;
    let after = world.instances()?;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].id, before[0].id);
    assert_ne!(after[0].child, before[0].child, "the child was replaced");
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn j_joins_a_running_instance_that_the_human_only_looks_at() -> TestResult {
    let world = world(API)?;
    let out = world.run(Some("sess-ab12"), &["up", "api"])?;
    assert_eq!(out.status.code(), Some(0), "{}", support::show(&out));
    let pty = open(&world)?;
    pty.wait_until("the tab of api", SHOW, |_| pty.row(0).contains("api"))?;
    pty.send(b"1")?;
    assert!(
        world
            .instances()?
            .iter()
            .all(|i| i.holders.iter().all(|c| c.session != human())),
        "the viewer claimed on its own"
    );

    pty.send(b"j")?;

    pty.wait_text("joined api")?;
    let holders = world.instances()?[0].holders.len();
    assert_eq!(holders, 2, "the agent and the human hold it");
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn the_viewer_renews_the_session_of_a_human_who_holds() -> TestResult {
    let world = world(API)?;
    dev_up(&world, world.repo.path())?;
    let store = timeshare_infra::JsonStateStore::new(world.state.path().to_path_buf());
    let sessions = || -> TestResult<Vec<timeshare_domain::session::Session>> {
        Ok(timeshare_app::ports::store::StateStore::sessions(&store)?)
    };
    let before = sessions()?;
    assert_eq!(before.len(), 1, "{before:?}");
    // The session is stamped in milliseconds: wait until the clock is past the stamp.
    let past = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|now| now.as_millis() > u128::from(before[0].last_command_at.0))
    };
    assert!(wait_for(SHOW, past), "the clock does not move");

    let pty = open(&world)?;

    assert!(
        wait_for(SHOW, || sessions().is_ok_and(|s| s
            .iter()
            .any(|s| s.last_command_at > before[0].last_command_at))),
        "the session of the human was not renewed"
    );
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn y_copies_the_selected_lines_with_osc_52() -> TestResult {
    let world = world(ESCAPES)?;
    dev_up(&world, world.repo.path())?;
    let pty = open(&world)?;
    pty.wait_until("the tab of web", SHOW, |_| pty.row(0).contains("web"))?;
    pty.send(b"1")?;
    pty.wait_text("marker-line")?;

    pty.send(b"v")?;
    pty.send(b"y")?;

    pty.wait_text("copied 1 line")?;
    let raw = pty.raw();
    let start = rfind(&raw, b"\x1b]52;c;").ok_or("no OSC 52 sequence")?;
    let payload: Vec<u8> = raw[start + 7..]
        .iter()
        .copied()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        .collect();
    assert!(!payload.is_empty(), "nothing was copied");
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn ctrl_z_does_nothing_in_raw_mode() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    pty.wait_text("press u")?;

    pty.send(b"\x1a")?;
    pty.send(b"?")?;

    // The next key is read: the screen is still the viewer, which did not stop.
    pty.wait_text("Keys")?;
    assert!(!pty.ended());
    pty.send(b"\x1b")?;
    pty.wait_until("the help gone", SHOW, |screen| !screen.contains("Keys"))?;
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

#[test]
fn a_click_on_a_tab_selects_it() -> TestResult {
    let world = world(API)?;
    dev_up(&world, world.repo.path())?;
    let pty = open(&world)?;
    pty.wait_until("the tab of api", SHOW, |_| pty.row(0).contains("api"))?;
    let bar = pty.row(0);
    let (before, _) = bar.split_once("api").ok_or("no tab named api")?;
    let column = before.chars().count() + 1;

    // A press and a release of the left button, in SGR coordinates (1-based).
    pty.send(format!("\x1b[<0;{};1M\x1b[<0;{};1m", column + 1, column + 1).as_bytes())?;

    pty.wait_text("r restart")?;
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

/// The ticks of CPU time (a tenth of a second at most) that a viewer may use to end.
const CPU_LIMIT_MS: u64 = 500;

#[test]
fn a_closed_terminal_ends_the_viewer_and_it_does_not_spin() -> TestResult {
    let world = world(FAST)?;
    let mut pty = open(&world)?;
    pty.wait_text("press u")?;

    pty.hang_up()?;

    // The kernel sends SIGHUP to the foreground group when the master closes.
    pty.exit_code(QUIT)?;
    let cpu = pty.cpu_millis()?;
    assert!(cpu < CPU_LIMIT_MS, "the viewer used {cpu} ms of CPU to end");
    Ok(())
}

#[test]
fn a_closed_terminal_ends_the_viewer_when_no_sighup_arrives() -> TestResult {
    let world = world(FAST)?;
    let mut pty = Pty::start_without_hangup_signal(&world, &["view"])?;
    pty.wait_text("press u")?;

    pty.hang_up()?;

    assert_eq!(
        pty.exit_code(QUIT)?,
        1,
        "a terminal that is gone is a failure"
    );
    let cpu = pty.cpu_millis()?;
    assert!(cpu < CPU_LIMIT_MS, "the viewer used {cpu} ms of CPU to end");
    Ok(())
}

/// Half an escape sequence is in the reader of the terminal: it must not hold the end.
#[test]
fn a_half_escape_sequence_does_not_stop_a_signal_from_ending_the_viewer() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    pty.wait_text("press u")?;
    pty.send(b"\x1b[")?;
    pty.wait_input_taken()?;

    pty.signal("TERM")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)
}

#[test]
fn a_half_escape_sequence_does_not_hold_the_end_during_a_leave_either() -> TestResult {
    let world = world(FAST)?;
    dev_up(&world, world.repo.path())?;
    let common = fs::canonicalize(world.repo.path())?.join(".git");
    // The leave waits for the project lock: it is in flight when the signal comes.
    let lock = FlockLock::new(world.state.path().to_path_buf())
        .project(&ProjectId::derive("demo", &common))?;
    let pty = open(&world)?;
    wait_held_by_you(&pty)?;
    pty.send(CTRL_Q)?;
    // The leave is in flight when its thread waits for the lock; only then the half sequence.
    pty.wait_until("the leave waiting for the lock", SHOW, |_| {
        pty.thread_waits_on_a_lock("view-action")
    })?;
    pty.send(b"\x1b[")?;
    pty.wait_input_taken()?;
    assert!(!pty.ended(), "the leave waits for the lock");

    pty.signal("TERM")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)?;
    drop(lock);
    Ok(())
}

/// crossterm reads `ESC [` as the start of a sequence. The next byte is its last byte, so
/// one key after it is lost; the keys after that work again.
#[test]
fn a_half_escape_sequence_costs_one_key_and_the_next_ones_work() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    pty.wait_text("press u")?;

    pty.send(b"\x1b[")?;
    pty.send(b"x")?;
    pty.send(b"?")?;

    pty.wait_text("Keys")?;
    pty.send(b"\x1b")?;
    pty.wait_until("the help gone", SHOW, |screen| !screen.contains("Keys"))?;
    pty.send(b"q")?;
    assert_eq!(pty.exit_code(QUIT)?, 0);
    Ok(())
}

/// `u` and Enter, and a `q` at once: the launch that was asked for is not lost.
#[test]
fn q_right_after_a_launch_was_asked_for_keeps_the_launch() -> TestResult {
    let world = world(FAST)?;
    let pty = open(&world)?;
    pty.wait_text("press u")?;
    pty.send(b"u")?;
    pty.wait_text("Launch a profile")?;

    pty.send(b"\rq")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    let ready = wait_for(Duration::from_secs(40), || {
        world
            .stored()
            .iter()
            .any(|i| i.key.service.0 == "web" && i.state == InstanceState::Ready)
    });
    assert!(
        ready,
        "web did not start after Enter and q: {:?}",
        world.stored()
    );
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn a_panic_on_the_input_thread_ends_the_viewer_restored_with_the_message() -> TestResult {
    let world = world(FAST)?;
    let pty = Pty::start(&world, &["view"], &[("TIMESHARE_TEST_VIEW_PANIC", "input")])?;

    assert_eq!(pty.exit_code(QUIT)?, 1);

    assert_restored(&pty)?;
    let normal = after_leave(&pty)?;
    assert!(normal.contains("view-input thread panicked"), "{normal:?}");
    assert!(
        normal.contains("TIMESHARE_TEST_VIEW_PANIC is input"),
        "{normal:?}"
    );
    Ok(())
}

/// A panic on a thread that the viewer did not start (a library's) does not end the viewer
/// and is not printed over the screen: it comes on the normal screen, after the restore.
#[cfg(debug_assertions)]
#[test]
fn a_panic_on_a_stranger_thread_prints_after_the_restore() -> TestResult {
    let world = world(FAST)?;
    let pty = Pty::start(
        &world,
        &["view"],
        &[("TIMESHARE_TEST_VIEW_PANIC", "thread")],
    )?;
    pty.wait_text("press u")?;
    assert!(!pty.ended(), "the viewer goes on");

    pty.send(b"q")?;

    assert_eq!(pty.exit_code(QUIT)?, 0);
    assert_restored(&pty)?;
    let raw = pty.raw();
    let text = b"TIMESHARE_TEST_VIEW_PANIC is thread";
    let at = rfind(&raw, text).ok_or("the text of the panic never came")?;
    let leave = rfind(&raw, b"\x1b[?1049l").ok_or("no leave")?;
    assert!(at > leave, "the text came over the screen, not after it");
    assert!(
        after_leave(&pty)?.contains("stranger"),
        "the thread is named"
    );
    Ok(())
}
