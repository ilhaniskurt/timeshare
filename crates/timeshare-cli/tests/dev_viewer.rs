//! The `dev` viewer, driven through a scripted terminal against the app fakes, and the
//! `dev` refusal of the real binary.

mod support;

use assert_cmd::Command;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use timeshare_app::config::{ProjectConfig, ServiceConfig};
use timeshare_app::ports::config::LoadedConfig;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::session::{CallerIdentity, IdSourceKind};
use timeshare_app::ports::store::{StateStore, SupervisorRequest};
use timeshare_app::ports::terminal::{Key, Terminal};
use timeshare_app::testing::{self, FAKE_BOOT, FakeTerminal, PlayedSupervisor, TestResult, World};
use timeshare_app::usecases::dev::{DevSession, dev_down};
use timeshare_cli::dev::Viewer;
use timeshare_cli::dev::render::{down_text, down_view};
use timeshare_domain::claim::{Claim, Note};
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::{InstanceId, InstanceKey, ProjectId, ServiceName, SessionId};
use timeshare_domain::instance::{Instance, InstanceEvent, InstanceState, ReadinessOutcome};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{HolderKind, Session, SessionKey};

const MAIN: &str = "/w/main";
const WAIT: Duration = Duration::from_secs(5);
const DETACHED: &str = "detached; processes keep running (timeshare dev down to stop)\n";

/// Signals reach the whole test process, so the viewer tests run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn project() -> ProjectId {
    ProjectId::derive("demo", Path::new("/w/main/.git"))
}

fn human_key() -> SessionKey {
    SessionKey::Human { uid: 1000 }
}

/// Project `demo` in `/w/main` with `services`; the caller is the human `user:1000`.
fn world(services: &[&str]) -> World {
    let world = World::new();
    let config = ProjectConfig {
        name: "demo".into(),
        root: MAIN.into(),
        capabilities: BTreeMap::new(),
        services: services
            .iter()
            .map(|s| (ServiceName((*s).into()), ServiceConfig::new(s, "fake")))
            .collect(),
        profiles: BTreeMap::new(),
    };
    let checkout = CheckoutInfo {
        root: MAIN.into(),
        common_dir: Some("/w/main/.git".into()),
        is_primary: true,
        branch: Some("main".into()),
        head: None,
        dirty: false,
    };
    world.config().set(MAIN, LoadedConfig { config, checkout });
    world.sessions().set_caller(Ok(CallerIdentity {
        session_id: SessionId("user:1000:pts/0".into()),
        label: "you@pts/0".into(),
        kind: HolderKind::Human,
        anchor: None,
        source: IdSourceKind::Human,
    }));
    world
}

fn identity(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_ticks: 1,
        boot_id: FAKE_BOOT.into(),
    }
}

/// An instance of `service` in `/w/main` whose supervisor (`pid`) and child are live,
/// held by the human.
#[track_caller]
fn running(
    world: &World,
    service: &str,
    pid: u32,
    url: &str,
    state: InstanceState,
) -> TestResult<Instance> {
    let now = world.deps().clock.now();
    let key = InstanceKey::new(project(), ServiceName(service.into()), MAIN.into(), 0);
    world.processes().add_live(identity(pid));
    world.processes().add_live(identity(pid + 1));
    world.processes().add_group(pid + 1);
    let mut inst = Instance {
        state,
        url: url.into(),
        branch: Some("main".into()),
        fingerprint_at_start: Fingerprint {
            groups: BTreeMap::from([("other".into(), "fp".into())]),
            full: "fp".into(),
        },
        last_ready_at: Some(now),
        supervisor: Some(identity(pid)),
        child: Some(identity(pid + 1)),
        child_pgid: Some(pid + 1),
        ..testing::instance(key, now)
    };
    let human = Holder {
        key: human_key(),
        label: "you@pts/0",
        kind: HolderKind::Human,
        note: None,
    };
    claim(world, &mut inst, human)?;
    Ok(inst)
}

/// Who claims an instance: the session and the note of its claim.
struct Holder<'a> {
    key: SessionKey,
    label: &'a str,
    kind: HolderKind,
    note: Option<&'a str>,
}

/// Stores a live session for `holder` and adds its claim to `inst`.
#[track_caller]
fn claim(world: &World, inst: &mut Instance, holder: Holder<'_>) -> TestResult {
    let Holder {
        key,
        label,
        kind,
        note,
    } = holder;
    let now = world.deps().clock.now();
    let session_id = match &key {
        SessionKey::Id(id) => id.clone(),
        SessionKey::Anchor { .. } | SessionKey::Human { .. } => SessionId("user:1000:pts/0".into()),
    };
    world.store().put_session(&Session {
        session_id,
        label: label.into(),
        kind,
        ..testing::session(key.clone(), now)
    })?;
    inst.holders.push(Claim {
        session: key,
        since: now,
        note: note.map(Note::new).transpose()?,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

#[track_caller]
fn agent(world: &World, inst: &mut Instance, id: &str, note: Option<&str>) -> TestResult {
    let holder = Holder {
        key: SessionKey::Id(SessionId(id.into())),
        label: id,
        kind: HolderKind::Agent,
        note,
    };
    claim(world, inst, holder)
}

fn session(insts: &[&Instance]) -> DevSession {
    DevSession {
        profile: "default".into(),
        services: insts
            .iter()
            .map(|i| (i.key.service.clone(), i.id.clone(), i.url.clone()))
            .collect(),
    }
}

/// Runs the viewer on its own thread; returns the terminal handle and the thread.
fn start(world: &World, insts: &[&Instance]) -> (FakeTerminal, JoinHandle<ExitCode>) {
    let term = FakeTerminal::new();
    start_on(world, insts, term.clone(), Box::new(term))
}

/// [`start`], with the viewer on `shown` (a wrapper of `term`).
fn start_on(
    world: &World,
    insts: &[&Instance],
    term: FakeTerminal,
    shown: Box<dyn Terminal>,
) -> (FakeTerminal, JoinHandle<ExitCode>) {
    let viewer = Viewer::new(world.deps(), session(insts), shown);
    let handle = std::thread::spawn(move || viewer.run());
    assert!(term.wait_for("\n1. ", WAIT), "no list: {:?}", term.output());
    (term, handle)
}

/// A terminal that runs `then` inside the write that contains `text`, before that write
/// returns: the earliest moment at which someone who reads the screen can react to it.
struct OnWrite {
    term: FakeTerminal,
    text: &'static str,
    then: Box<dyn Fn() + Send + Sync>,
}

impl Terminal for OnWrite {
    fn enter_cbreak(&self) -> io::Result<()> {
        self.term.enter_cbreak()
    }
    fn leave_cbreak(&self) -> io::Result<()> {
        self.term.leave_cbreak()
    }
    fn read_key(&self, timeout: Duration) -> io::Result<Option<Key>> {
        self.term.read_key(timeout)
    }
    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.term.write(bytes)?;
        if String::from_utf8_lossy(bytes).contains(self.text) {
            (self.then)();
        }
        Ok(())
    }
    fn run_pager(&self, path: &Path) -> io::Result<()> {
        self.term.run_pager(path)
    }
}

/// Starts the viewer; the write of `header` appends `partial` to the log of `id`.
fn start_with_write_at_header(
    world: &Arc<World>,
    insts: &[&Instance],
    header: &'static str,
    id: &InstanceId,
    partial: &'static str,
) -> (FakeTerminal, JoinHandle<ExitCode>) {
    let term = FakeTerminal::new();
    let (logs, id) = (Arc::clone(world), id.clone());
    let shown = OnWrite {
        term: term.clone(),
        text: header,
        then: Box::new(move || logs.logs().append_partial(&id, partial)),
    };
    start_on(world, insts, term, Box::new(shown))
}

fn wait(term: &FakeTerminal, text: &str) {
    assert!(
        term.wait_for(text, WAIT),
        "{text:?} not in {:?}",
        term.output()
    );
}

#[track_caller]
fn finish(handle: JoinHandle<ExitCode>) -> TestResult<String> {
    let code = handle.join().map_err(|_| "viewer panicked")?;
    Ok(format!("{code:?}"))
}

fn ok() -> String {
    format!("{:?}", ExitCode::SUCCESS)
}

fn assert_no_screen_control(out: &str) {
    for seq in ["\x1b[2J", "\x1b[?1049h", "\x1b[H", "\x1b[?25l"] {
        assert!(!out.contains(seq), "{seq:?} written: {out:?}");
    }
}

#[test]
fn list_line_format() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let mut api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    agent(&world, &mut api, "s-ab12", None)?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Starting,
    )?;

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    let out = term.output();
    assert!(
        out.contains("1. api https://localhost:7078 ● ready · 2 holders\n"),
        "{out:?}"
    );
    assert!(
        out.contains("2. web http://localhost:5173 starting · 1 holder\n"),
        "{out:?}"
    );
    Ok(())
}

#[test]
fn switch_prints_header_and_replay_without_clear() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;
    for n in 1..=60 {
        world
            .logs()
            .append(&api.id, &format!("\x1b[32mapi line {n}\x1b[0m"));
    }
    world.logs().append(&web.id, "web line");

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Digit(1));
    wait(&term, "api line 60\x1b[0m\n");
    world.logs().append(&api.id, "fresh");
    wait(&term, "fresh\n");
    term.push_key(Key::Digit(2));
    wait(&term, "web line\n");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    let out = term.output();
    let header = out
        .find("── api (https://localhost:7078) ──\n")
        .ok_or("api header")?;
    let first = out
        .find("\x1b[32mapi line 11\x1b[0m\n")
        .ok_or("replay kept raw")?;
    assert!(header < first);
    assert!(!out.contains("api line 10\x1b"), "only the last 50 lines");
    let web_header = out
        .find("── web (http://localhost:5173) ──\n")
        .ok_or("web header")?;
    assert!(out.find("fresh\n").ok_or("the fresh line is not shown")? < web_header);
    assert_no_screen_control(&out);
    Ok(())
}

#[test]
fn all_view_prefixes_lines() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;
    world.logs().append(&api.id, "a1");
    world.logs().append(&web.id, "w1");

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Char('a'));
    wait(&term, "api │ a1\n");
    wait(&term, "web │ w1\n");
    world.logs().append(&web.id, "w2");
    world.logs().append(&api.id, "a2");
    wait(&term, "web │ w2\n");
    wait(&term, "api │ a2\n");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert_no_screen_control(&term.output());
    Ok(())
}

#[test]
fn q_detaches_and_keeps_claim() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    assert!(term.in_cbreak());
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert!(term.output().ends_with(DETACHED), "{:?}", term.output());
    assert!(!term.in_cbreak());
    let stored = world
        .store()
        .instance(&api.id)?
        .ok_or("the instance is stored")?;
    assert_eq!(stored.state, InstanceState::Ready);
    assert!(stored.holders.iter().any(|c| c.session == human_key()));
    assert_eq!(world.store().take_request(&api.id)?, None);
    assert_eq!(world.processes().terminated(), Vec::<u32>::new());
    Ok(())
}

#[test]
fn ctrl_c_key_detaches() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    term.push_key(Key::CtrlC);

    assert_eq!(finish(handle)?, ok());
    assert!(term.output().ends_with(DETACHED));
    assert!(!term.in_cbreak());
    Ok(())
}

#[test]
fn eof_detaches() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    term.push_eof();

    assert_eq!(finish(handle)?, ok());
    assert!(term.output().ends_with(DETACHED), "{:?}", term.output());
    assert!(!term.in_cbreak());
    Ok(())
}

/// Plays the supervisor of `inst`: takes its request and reports the relaunched child ready.
fn restart_on_request(world: &World, inst: &Instance) -> PlayedSupervisor {
    let ready = InstanceEvent::Readiness(ReadinessOutcome::Answered);
    world.restart_on_request(inst, vec![ready])
}

#[test]
fn r_restarts_selected() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Char('r'));
    wait(&term, "select a service first (1-9)\n");
    term.push_key(Key::Digit(2));
    wait(&term, "── web");
    let supervisor = restart_on_request(&world, &web);
    term.push_key(Key::Char('r'));
    wait(&term, "restarted");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    let SupervisorRequest::Restart { by, .. } = supervisor.join()?.request else {
        return Err("expected a restart request".into());
    };
    assert_eq!(by, Some(human_key()));
    assert!(
        term.output()
            .contains("web  http://localhost:5173  ready  restarted · holders: you (human)\n"),
        "{:?}",
        term.output()
    );
    assert_eq!(world.store().take_request(&api.id)?, None);
    Ok(())
}

#[test]
fn h_prints_holders_and_notes() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let mut api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    agent(&world, &mut api, "s-ab12", Some("editing map SSE"))?;

    let (term, handle) = start(&world, &[&api]);
    term.push_key(Key::Char('h'));
    wait(&term, "select a service first (1-9)\n");
    term.push_key(Key::Digit(1));
    term.push_key(Key::Char('h'));
    wait(
        &term,
        "api holders: you (human), s-ab12 \"editing map SSE\"\n",
    );
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    Ok(())
}

#[test]
fn l_runs_pager_and_returns() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Char('l'));
    wait(&term, "select a service first (1-9)\n");
    assert_eq!(term.pager_paths(), Vec::<PathBuf>::new());
    term.push_key(Key::Digit(1));
    term.push_key(Key::Char('l'));
    assert!(term.wait_for_read_after_pager(WAIT));
    term.push_key(Key::Digit(2));
    wait(&term, "── web");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert_eq!(term.pager_paths(), vec![world.deps().logs.path(&api.id)]);
    assert!(!term.in_cbreak());
    Ok(())
}

#[test]
fn pager_pauses_reads_and_clears_queue() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api, &web]);
    // Keys typed into less (and type-ahead read before it) must not reach the viewer.
    term.type_during_pager(&[Key::Digit(2), Key::Char('q')]);
    term.push_key(Key::Digit(1));
    term.push_key(Key::Char('l'));
    term.push_key(Key::Digit(2));
    assert!(term.wait_for_read_after_pager(WAIT));
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert_eq!(term.reads_during_pager(), 0);
    let out = term.output();
    assert!(!out.contains("── web"), "a queued key was handled: {out:?}");
    Ok(())
}

#[test]
fn sighup_detaches_and_restores() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    let status = std::process::Command::new("kill")
        .args(["-HUP", &std::process::id().to_string()])
        .status()?;
    assert!(status.success());

    assert_eq!(finish(handle)?, ok());
    assert!(term.output().ends_with(DETACHED), "{:?}", term.output());
    assert!(!term.in_cbreak());
    Ok(())
}

#[test]
fn panic_restores_terminal() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    term.panic_on_write("── api");
    term.push_key(Key::Digit(1));

    assert!(
        handle.join().is_err(),
        "the scripted panic must reach the caller"
    );
    assert!(!term.in_cbreak());
    Ok(())
}

#[test]
fn no_print_macros_in_viewer() -> TestResult {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/dev");
    let mut files = 0;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        let text = std::fs::read_to_string(&path)?;
        files += 1;
        for banned in [
            "print!(",
            "println!(",
            "eprint!(",
            "eprintln!(",
            "dbg!(",
            "stdout()",
            "stderr()",
        ] {
            assert!(!text.contains(banned), "{} uses {banned}", path.display());
        }
    }
    assert!(files >= 3, "src/dev has mod, viewer and render");
    let module = std::fs::read_to_string(dir.join("mod.rs"))?;
    assert!(module.contains("#![deny(clippy::print_stdout, clippy::print_stderr)]"));
    Ok(())
}

#[test]
fn dev_down_reports_stopped_and_kept() -> TestResult {
    let world = world(&["api", "web"]);
    let mut api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    agent(&world, &mut api, "s-ab12", Some("note"))?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;

    let report = dev_down(&world.deps(), Path::new(MAIN), None, false)?;

    let stopped: Vec<_> = report.stopped.iter().map(|t| &t.instance).collect();
    assert_eq!(stopped, vec![&web.id]);
    let mut report = report;
    report.warnings.push("something odd".into());
    assert_eq!(
        down_text(&down_view(&report)),
        "stopped: web\nkept: api (held by s-ab12 \"note\")\n  warning: something odd"
    );
    let json = serde_json::to_value(down_view(&report))?;
    assert_eq!(json["stopped"][0]["service"], "web");
    assert_eq!(json["kept"][0]["service"], "api");
    assert_eq!(json["kept"][0]["holders"][0]["label"], "s-ab12");
    assert_eq!(json["warnings"][0], "something odd");
    Ok(())
}

fn binary_in(dir: &Path) -> Command {
    let mut cmd = support::timeshare(dir, &dir.join("state"), dir, &support::host_path());
    // These tests assert that a refused command leaves the state dir absent, and the
    // telemetry counter would create it.
    cmd.env("TIMESHARE_TELEMETRY", "0");
    Command::from_std(cmd)
}

#[test]
fn dev_refused_in_agent_session_exit_16() -> TestResult {
    let dir = tempfile::tempdir()?;
    for argv in [
        &["dev"][..],
        &["dev", "front"],
        &["dev", "down"],
        &["dev", "down", "--all"],
    ] {
        let out = binary_in(dir.path())
            .env("CLAUDECODE", "1")
            .args(argv)
            .output()?;
        assert_eq!(out.status.code(), Some(16), "{argv:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "timeshare dev is for the developer's terminal; agents use timeshare up\n",
            "{argv:?}"
        );
        assert_eq!(out.stdout, Vec::<u8>::new());
    }
    // Refused before anything is read or written.
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[test]
fn dev_needs_a_terminal_before_claiming() -> TestResult {
    let dir = tempfile::tempdir()?;
    let out = binary_in(dir.path()).write_stdin("").arg("dev").output()?;
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "timeshare dev needs a terminal\n"
    );
    assert_eq!(out.stdout, Vec::<u8>::new());
    assert!(!dir.path().join("state").exists(), "nothing was claimed");
    Ok(())
}

#[test]
fn dev_json_is_a_usage_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    let out = binary_in(dir.path()).args(["--json", "dev"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    let env: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(env["code"], "usage");
    assert_eq!(
        env["error"]["message"],
        "dev has no JSON output; use dev down --json or ls --json"
    );
    assert!(!dir.path().join("state").exists());
    Ok(())
}

/// A git repo with a `timeshare.toml` of one `command` service.
#[track_caller]
fn project_repo() -> TestResult<tempfile::TempDir> {
    let config =
        "name = \"demo\"\n\n[services.web]\nruntime = \"command\"\ncmd = [\"sleep\", \"600\"]\n";
    support::git_repo(|repo| Ok(std::fs::write(repo.join("timeshare.toml"), config)?))
}

#[test]
fn dev_down_command_text_and_json() -> TestResult {
    let repo = project_repo()?;
    let home = tempfile::tempdir()?;
    let run = |args: &[&str]| -> TestResult<std::process::Output> {
        let mut cmd = binary_in(home.path());
        Ok(cmd.current_dir(repo.path()).args(args).output()?)
    };

    let out = run(&["dev", "down"])?;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "nothing to stop\n");

    let out = run(&["--json", "dev", "down", "--all"])?;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let env: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(env["ok"], true);
    assert_eq!(
        env["data"],
        serde_json::json!({"stopped": [], "kept": [], "warnings": []})
    );

    let out = run(&["--json", "dev", "down", "nosuch"])?;
    assert_eq!(out.status.code(), Some(17), "{out:?}");
    let env: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["exit_code"], 17);
    assert_eq!(env["code"], "not_found");
    Ok(())
}

#[test]
fn single_view_ends_a_partial_line_before_the_next_header() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Digit(1));
    wait(&term, "── api");
    world.logs().append_partial(&api.id, "no newline yet");
    wait(&term, "no newline yet");
    term.push_key(Key::Digit(2));
    wait(&term, "── web");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert!(
        term.output()
            .contains("no newline yet\n── web (http://localhost:5173) ──\n"),
        "{:?}",
        term.output()
    );
    Ok(())
}

#[test]
fn all_view_waits_for_a_partial_line() -> TestResult {
    let _serial = serial();
    let world = world(&["api", "web"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api, &web]);
    term.push_key(Key::Char('a'));
    wait(&term, "── all services ──\n");
    world.logs().append_partial(&api.id, "par");
    world.logs().append(&web.id, "w");
    wait(&term, "web │ w\n");
    world.logs().append(&api.id, "t");
    wait(&term, "api │ part\n");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    let out = term.output();
    assert!(!out.contains("api │ par\n"), "{out:?}");
    assert!(
        out.find("web │ w\n").ok_or("the web line is not shown")?
            < out
                .find("api │ part\n")
                .ok_or("the api line is not shown")?
    );
    Ok(())
}

/// The header means "following from here": a write that lands while the header is
/// printed is after the attach, so the line is shown whole.
#[test]
fn single_view_follows_a_write_made_as_the_header_prints() -> TestResult {
    let _serial = serial();
    let world = Arc::new(world(&["api"]));
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) =
        start_with_write_at_header(&world, &[&api], "── api", &api.id, "no newline yet");
    term.push_key(Key::Digit(1));
    wait(&term, "── api (https://localhost:7078) ──\nno newline yet");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    Ok(())
}

#[test]
fn all_view_follows_a_write_made_as_the_header_prints() -> TestResult {
    let _serial = serial();
    let world = Arc::new(world(&["api", "web", "worker"]));
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;
    let web = running(
        &world,
        "web",
        200,
        "http://localhost:5173",
        InstanceState::Ready,
    )?;
    let worker = running(
        &world,
        "worker",
        300,
        "http://localhost:5200",
        InstanceState::Ready,
    )?;

    let (term, handle) = start_with_write_at_header(
        &world,
        &[&api, &web, &worker],
        "── all services ──",
        &web.id,
        "par",
    );
    term.push_key(Key::Char('a'));
    // The worker log is attached last, so its line shows that `web` is attached too.
    world.logs().append(&worker.id, "m");
    wait(&term, "worker │ m\n");
    world.logs().append(&web.id, "t");
    wait(&term, "web │ part\n");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert!(!term.output().contains("web │ t\n"), "{:?}", term.output());
    Ok(())
}

#[test]
fn pager_holds_output_and_prints_the_backlog_after() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    term.set_pager_time(Duration::from_millis(400));
    term.push_key(Key::Digit(1));
    wait(&term, "── api");
    term.push_key(Key::Char('l'));
    assert!(term.wait_for_pager_open(WAIT));
    world.logs().append(&api.id, "written during less");
    assert!(term.wait_for_read_after_pager(WAIT));
    wait(&term, "written during less\n");
    term.push_key(Key::Char('q'));

    assert_eq!(finish(handle)?, ok());
    assert_eq!(term.writes_during_pager(), 0);
    let closed = term.pager_closed_at().ok_or("the pager ran")?;
    let at = term
        .output()
        .find("written during less")
        .ok_or("the line is not shown")?;
    assert!(at >= closed, "the line printed while less was open");
    Ok(())
}

#[test]
fn sigterm_during_pager_detaches_after_it_closes() -> TestResult {
    let _serial = serial();
    let world = world(&["api"]);
    let api = running(
        &world,
        "api",
        100,
        "https://localhost:7078",
        InstanceState::Ready,
    )?;

    let (term, handle) = start(&world, &[&api]);
    term.set_pager_time(Duration::from_millis(500));
    term.push_key(Key::Digit(1));
    term.push_key(Key::Char('l'));
    assert!(term.wait_for_pager_open(WAIT));
    let status = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()?;
    assert!(status.success());

    assert_eq!(finish(handle)?, ok());
    assert!(
        !term.in_cbreak(),
        "the fake pager re-entered cbreak; the task must leave it"
    );
    assert_eq!(term.writes_during_pager(), 0);
    let closed = term.pager_closed_at().ok_or("the pager closed")?;
    let out = term.output();
    assert!(out.ends_with(DETACHED), "{out:?}");
    assert!(out.len() - DETACHED.len() >= closed);
    Ok(())
}
