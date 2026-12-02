use super::pages::{Pages, search};
use super::*;
use crate::view::fixtures::FakeLog;
use crate::view::history::{Dir, LogPos};
use crate::view::log_pane::{Anchor, Held, PageRequest, SearchRequest};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use timeshare_app::config::{ProjectConfig, ServiceConfig};
use timeshare_app::ports::config::{ConfigError, ConfigLoader, LoadedConfig};
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::session::{
    CallerHint, CallerIdentity, IdSourceKind, IdentityError, SessionResolver,
};
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{self, TestResult, World, dev_run, expect_err};
use timeshare_domain::claim::Claim;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord};
use timeshare_domain::ids::{InstanceKey, ServiceName, SessionId, VariantName};
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const MAIN: &str = "/w/main";

fn id() -> InstanceId {
    InstanceId("demo.web.1.0".into())
}

fn project() -> ProjectId {
    ProjectId::derive("demo", std::path::Path::new("/w/main/.git"))
}

fn human() -> SessionKey {
    SessionKey::Human { uid: 1000 }
}

/// A world with the checkout `/w/main` of project `demo` (service `web`), and the caller
/// is the human.
fn world() -> World {
    let world = World::new();
    let config = ProjectConfig {
        name: "demo".into(),
        root: MAIN.into(),
        capabilities: BTreeMap::new(),
        services: BTreeMap::from([(ServiceName("web".into()), ServiceConfig::new("web", "fake"))]),
        profiles: BTreeMap::new(),
        variants: BTreeMap::new(),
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

/// A stored `web` of `demo` that the human holds.
#[track_caller]
fn held_web(world: &World) -> TestResult<Instance> {
    let now = world.deps().clock.now();
    let key = InstanceKey::new(project(), ServiceName("web".into()), MAIN.into(), 0);
    let mut inst = testing::instance(key, now);
    inst.holders.push(Claim {
        session: human(),
        since: now,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_session(&Session {
        session_id: SessionId("user:1000:pts/0".into()),
        label: "you@pts/0".into(),
        ..testing::session(human(), now)
    })?;
    world.store().put_instance(&inst)?;
    Ok(inst)
}

struct Probe {
    inbox: UnboundedReceiver<Inbox>,
}

impl Probe {
    /// The next message, or an error after five seconds.
    #[track_caller]
    fn next(&mut self) -> TestResult<Msg> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            match self.inbox.try_recv() {
                Ok(Inbox::Msg(msg)) => return Ok(*msg),
                Ok(Inbox::Failed(reason)) => return Err(reason.into()),
                Err(_) => thread::sleep(Duration::from_millis(2)),
            }
        }
        Err("no message from the worker".into())
    }
}

fn start(deps: Deps) -> (Worker, Probe) {
    let (sender, inbox) = unbounded_channel();
    let worker = Worker::start(deps, MAIN.into(), Mailbox::new(sender));
    (worker, Probe { inbox })
}

fn page(id: u64, from: Anchor, before: usize, after: usize, top: Option<LogPos>) -> PageRequest {
    PageRequest {
        id,
        instance: self::id(),
        refresh: false,
        from,
        before,
        after,
        held: Held {
            top,
            ..Held::default()
        },
    }
}

fn texts(page: &crate::view::log_pane::Page) -> Vec<String> {
    page.lines
        .iter()
        .map(|l| String::from_utf8_lossy(&l.bytes).into_owned())
        .collect()
}

/// A log of `n` numbered lines in the fake sink, and the model of it for positions.
fn with_log(world: &World, n: usize) -> FakeLog {
    let log = FakeLog::numbered(n);
    for line in &log.lines {
        world.logs().append(&id(), line);
    }
    log
}

#[track_caller]
fn served(pages: &mut Pages, request: &PageRequest) -> TestResult<crate::view::log_pane::Page> {
    let result = pages.serve(request);
    assert_eq!(result.id, request.id);
    Ok(result.page?)
}

#[test]
fn an_end_page_has_the_last_lines_and_nothing_after() -> TestResult {
    let world = world();
    let log = with_log(&world, 100);
    let mut pages = Pages::new(world.deps());

    let page = served(&mut pages, &page(1, Anchor::End, 10, 0, None))?;

    assert_eq!(texts(&page).first().map(String::as_str), Some("line 90"));
    assert_eq!(page.lines.len(), 10);
    assert_eq!(page.log_end, log.end());
    assert!(page.more_before);
    assert!(!page.more_after);
    assert!(!page.rotated);
    Ok(())
}

#[test]
fn a_top_page_has_lines_before_and_after_and_says_what_is_beyond() -> TestResult {
    let world = world();
    let log = with_log(&world, 100);
    let mut pages = Pages::new(world.deps());

    let middle = served(&mut pages, &page(1, Anchor::Top, 10, 10, Some(log.pos(50))))?;
    assert_eq!(texts(&middle).first().map(String::as_str), Some("line 40"));
    assert_eq!(texts(&middle).last().map(String::as_str), Some("line 59"));
    assert!(middle.more_before && middle.more_after);

    let near_end = served(&mut pages, &page(2, Anchor::Top, 10, 10, Some(log.pos(95))))?;
    assert_eq!(texts(&near_end).last().map(String::as_str), Some("line 99"));
    assert!(!near_end.more_after, "the read reached the end");

    let at_start = served(&mut pages, &page(3, Anchor::Top, 10, 10, Some(log.pos(0))))?;
    assert_eq!(texts(&at_start).first().map(String::as_str), Some("line 0"));
    assert!(!at_start.more_before);
    Ok(())
}

#[test]
fn a_top_page_is_never_empty_when_the_log_has_lines() -> TestResult {
    let world = world();
    let log = with_log(&world, 30);
    let mut pages = Pages::new(world.deps());

    // The top is the end of the log, and nothing is asked before it.
    let at_end = served(&mut pages, &page(1, Anchor::Top, 0, 5, Some(log.end())))?;
    assert_ne!(at_end.lines.len(), 0);
    // No top at all.
    let none = served(&mut pages, &page(2, Anchor::Top, 0, 5, None))?;
    assert_ne!(none.lines.len(), 0);
    Ok(())
}

#[test]
fn an_empty_log_gives_an_empty_page() -> TestResult {
    let world = world();
    let mut pages = Pages::new(world.deps());

    let page = served(&mut pages, &page(1, Anchor::End, 10, 0, None))?;

    assert_eq!(page.lines.len(), 0);
    assert!(!page.more_before && !page.more_after);
    Ok(())
}

#[test]
fn only_a_request_with_refresh_sees_new_lines() -> TestResult {
    let world = world();
    with_log(&world, 10);
    let mut pages = Pages::new(world.deps());
    let first = served(&mut pages, &page(1, Anchor::End, 100, 0, None))?;
    for i in 10..15 {
        world.logs().append(&id(), &format!("line {i}"));
    }

    let quiet = served(&mut pages, &page(2, Anchor::End, 100, 0, None))?;
    assert_eq!(quiet.log_end, first.log_end);
    assert_eq!(quiet.lines.len(), 10);

    let refreshed = served(
        &mut pages,
        &PageRequest {
            refresh: true,
            ..page(3, Anchor::End, 100, 0, None)
        },
    )?;
    assert_eq!(refreshed.lines.len(), 15);
    assert!(refreshed.log_end > first.log_end);
    Ok(())
}

#[test]
fn a_rotation_moves_the_held_positions_and_is_told() -> TestResult {
    let world = world();
    // An old rotated copy of 20 lines and a current file of 20 lines.
    with_log(&world, 20);
    world.logs().rotate(&id());
    let current = FakeLog::numbered(20);
    for line in &current.lines {
        world.logs().append(&id(), &format!("b {line}"));
    }
    let mut pages = Pages::new(world.deps());
    let first = served(&mut pages, &page(1, Anchor::End, 100, 0, None))?;
    // The position of "b line 3" in the numbering before the rotation.
    let held = first.lines.get(23).ok_or("the log has 40 lines")?.pos;
    assert_eq!(texts(&first).get(23).map(String::as_str), Some("b line 3"));
    // The current file becomes the rotated copy; the new one is empty and then grows.
    world.logs().rotate(&id());
    world.logs().append(&id(), "c first");

    let moved = served(
        &mut pages,
        &PageRequest {
            refresh: true,
            ..page(2, Anchor::Top, 0, 3, Some(held))
        },
    )?;

    assert!(moved.rotated);
    assert_ne!(moved.held.top, Some(held), "the position moved");
    assert_eq!(texts(&moved).first().map(String::as_str), Some("b line 3"));
    Ok(())
}

fn find(
    world: &World,
    needle: &str,
    from: LogPos,
    dir: Dir,
    inclusive: bool,
) -> TestResult<Option<LogPos>> {
    let found = search(
        &world.deps(),
        &SearchRequest {
            id: 7,
            instance: id(),
            needle: needle.into(),
            from,
            dir,
            inclusive,
        },
    );
    assert_eq!(found.id, 7);
    Ok(found.found?)
}

#[test]
fn a_search_counts_the_line_at_from_only_when_inclusive() -> TestResult {
    let world = world();
    let log = FakeLog {
        lines: vec![
            "alpha".into(),
            "beta".into(),
            "gamma BETA".into(),
            "delta".into(),
        ],
    };
    for line in &log.lines {
        world.logs().append(&id(), line);
    }

    let (p1, p2) = (log.pos(1), log.pos(2));
    assert_eq!(find(&world, "beta", p1, Dir::Forward, true)?, Some(p1));
    assert_eq!(find(&world, "beta", p1, Dir::Forward, false)?, Some(p2));
    assert_eq!(find(&world, "beta", p2, Dir::Back, true)?, Some(p2));
    assert_eq!(find(&world, "beta", p2, Dir::Back, false)?, Some(p1));
    assert_eq!(find(&world, "beta", p2, Dir::Forward, false)?, None);
    assert_eq!(
        find(&world, "BETA", log.pos(0), Dir::Forward, true)?,
        Some(p1)
    );
    assert_eq!(find(&world, "", p1, Dir::Forward, true)?, None);
    // The line at `from` is no line: the end of the log.
    assert_eq!(find(&world, "beta", log.end(), Dir::Forward, true)?, None);
    Ok(())
}

#[test]
fn a_panic_is_an_error_not_a_hang() -> TestResult {
    let result: Result<(), AppError> = guarded(|| std::panic::resume_unwind(Box::new("boom")));

    let Err(AppError::Internal(text)) = result else {
        return Err(format!("{result:?}").into());
    };
    assert!(text.contains("boom"), "{text}");
    Ok(())
}

#[test]
fn a_panic_in_an_action_thread_answers_with_done_and_an_error() -> TestResult {
    let world = world();
    let (worker, mut probe) = start(world.deps());

    worker.action(Action::Join, "web".into(), |_| {
        std::panic::resume_unwind(Box::new("boom"))
    });

    let Msg::Done {
        action: Action::Join,
        target,
        result: Err(AppError::Internal(text)),
    } = probe.next()?
    else {
        return Err("no Done with the error of the panic".into());
    };
    assert_eq!(target, "web");
    assert!(text.contains("boom"), "{text}");
    Ok(())
}

#[test]
fn refresh_answers_with_the_view_and_the_end_of_each_log() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    world.logs().append(&inst.id, "abc");
    let (worker, mut probe) = start(world.deps());

    worker.run(Effect::Refresh);

    let Msg::View(Ok(snapshot)) = probe.next()? else {
        return Err("no view".into());
    };
    assert_eq!(snapshot.view.project, project());
    assert_eq!(snapshot.log_ends.get(&inst.id), Some(&4));
    Ok(())
}

#[test]
fn a_view_that_cannot_be_read_is_an_error_and_is_asked_again() -> TestResult {
    let world = World::new();
    let (worker, mut probe) = start(world.deps());

    for _ in 0..2 {
        worker.run(Effect::Refresh);
        let Msg::View(Err(_)) = probe.next()? else {
            return Err("the view of a missing config is an error".into());
        };
    }
    Ok(())
}

#[test]
fn begin_run_starts_a_dev_run_of_the_profile() -> TestResult {
    let world = world();
    let (worker, mut probe) = start(world.deps());

    worker.run(Effect::BeginRun("default".into()));

    let Msg::Done {
        action: Action::BeginRun,
        target,
        result: Ok(text),
    } = probe.next()?
    else {
        return Err("the launch did not start".into());
    };
    assert_eq!(target, "default", "the target of the effect");
    assert!(text.contains("default"), "{text}");
    let runs = world.dev_runs().list(&project())?;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].profile, "default");
    Ok(())
}

/// A dev run store that notes whether the human still held `id` when a cancel was asked.
struct Spy {
    inner: Arc<dyn DevRunStore>,
    store: Arc<dyn StateStore>,
    id: InstanceId,
    held_at_cancel: Mutex<Vec<bool>>,
}

impl DevRunStore for Spy {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        self.inner.put(r)
    }
    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        self.inner.get(p, id)
    }
    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list(p)
    }
    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list_all()
    }
    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        let held = self
            .store
            .instance(&self.id)?
            .is_some_and(|inst| inst.held_by(&human()));
        if let Ok(mut seen) = self.held_at_cancel.lock() {
            seen.push(held);
        }
        self.inner.request_cancel(p, id)
    }
    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        self.inner.cancel_requested(p, id)
    }
    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.delete(p, id)
    }
}

#[test]
fn leave_cancels_the_launches_first_and_then_leaves_the_project() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    world
        .dev_runs()
        .put(&dev_run("run-1", &project().0, Timestamp(1)))?;
    let mut deps = world.deps();
    let spy = Arc::new(Spy {
        inner: Arc::clone(&deps.dev_runs),
        store: Arc::clone(&deps.store),
        id: inst.id.clone(),
        held_at_cancel: Mutex::new(Vec::new()),
    });
    deps.dev_runs = Arc::<Spy>::clone(&spy);
    let (worker, mut probe) = start(deps);
    worker.run(Effect::Refresh);
    let Msg::View(Ok(_)) = probe.next()? else {
        return Err("no view".into());
    };

    worker.run(Effect::LeaveAndQuit);

    let Msg::Done {
        action: Action::Leave,
        target,
        result: Ok(text),
    } = probe.next()?
    else {
        return Err("the leave did not work".into());
    };
    assert_eq!(target, "project");
    assert_eq!(text, "left web");
    assert_eq!(
        *spy.held_at_cancel.lock().map_err(|e| e.to_string())?,
        [true]
    );
    assert!(
        !world.stored(&inst.id)?.held_by(&human()),
        "the claim is gone"
    );
    assert!(
        world
            .dev_runs()
            .cancel_requested(&project(), &DevRunId("run-1".into()))?
    );
    Ok(())
}

#[test]
fn leave_with_no_project_loaded_changes_nothing_and_says_so() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    let (worker, mut probe) = start(world.deps());

    worker.run(Effect::LeaveAndQuit);

    let Msg::Done {
        action: Action::Leave,
        result: Err(e),
        ..
    } = probe.next()?
    else {
        return Err("a leave with no project must fail".into());
    };
    assert!(e.to_string().contains("not loaded"), "{e}");
    assert!(world.stored(&inst.id)?.held_by(&human()), "the claim stays");
    Ok(())
}

/// `Done` of a leave, or why not.
#[track_caller]
fn leave_done(probe: &mut Probe) -> TestResult<Result<String, AppError>> {
    loop {
        if let Msg::Done {
            action: Action::Leave,
            result,
            ..
        } = probe.next()?
        {
            return Ok(result);
        }
    }
}

#[track_caller]
fn first_view(worker: &Worker, probe: &mut Probe) -> TestResult {
    worker.run(Effect::Refresh);
    let Msg::View(Ok(_)) = probe.next()? else {
        return Err("no view".into());
    };
    Ok(())
}

#[test]
fn a_config_that_broke_after_the_last_view_still_leaves_and_cancels_the_same_project() -> TestResult
{
    let world = world();
    let inst = held_web(&world)?;
    world
        .dev_runs()
        .put(&dev_run("run-1", &project().0, Timestamp(1)))?;
    let (worker, mut probe) = start(world.deps());
    first_view(&worker, &mut probe)?;
    world
        .config()
        .set_error(MAIN, ConfigError::message("broken".into()));

    worker.run(Effect::LeaveAndQuit);

    assert_eq!(leave_done(&mut probe)??, "left web");
    assert!(
        world
            .dev_runs()
            .cancel_requested(&project(), &DevRunId("run-1".into()))?
    );
    assert!(!world.stored(&inst.id)?.held_by(&human()));
    Ok(())
}

#[test]
fn a_name_that_changed_in_the_file_after_the_last_view_does_not_change_the_target() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    world
        .dev_runs()
        .put(&dev_run("run-1", &project().0, Timestamp(1)))?;
    let (worker, mut probe) = start(world.deps());
    first_view(&worker, &mut probe)?;
    // The file now names another project: its id is another one.
    let mut renamed = world
        .deps()
        .config
        .load(MAIN.as_ref(), &world.deps().runtimes)?
        .ok_or("no config")?;
    renamed.config.name = "renamed".into();
    world.config().set(MAIN, renamed);

    worker.run(Effect::LeaveAndQuit);

    assert_eq!(leave_done(&mut probe)??, "left web");
    assert!(!world.stored(&inst.id)?.held_by(&human()));
    assert!(
        world
            .dev_runs()
            .cancel_requested(&project(), &DevRunId("run-1".into()))?,
        "the launch of the old project is cancelled"
    );
    Ok(())
}

#[test]
fn with_no_view_ever_loaded_the_leave_shows_the_error_of_the_config() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    world
        .config()
        .set_error(MAIN, ConfigError::message("bad toml at line 3".into()));
    let (worker, mut probe) = start(world.deps());
    worker.run(Effect::Refresh);
    let Msg::View(Err(_)) = probe.next()? else {
        return Err("the first view is an error".into());
    };

    worker.run(Effect::LeaveAndQuit);

    let e = expect_err(leave_done(&mut probe)?)?;
    assert!(e.to_string().contains("bad toml at line 3"), "{e}");
    assert!(world.stored(&inst.id)?.held_by(&human()), "the claim stays");
    Ok(())
}

fn agent() -> SessionKey {
    SessionKey::Id(SessionId("agent-1".into()))
}

/// `inst`, started by `starter`, with a live supervisor `pid`, stored.
#[track_caller]
fn supervised(
    world: &World,
    mut inst: Instance,
    pid: u32,
    starter: SessionKey,
) -> TestResult<Instance> {
    let supervisor = ProcessIdentity {
        pid,
        start_ticks: 1,
        boot_id: testing::FAKE_BOOT.into(),
    };
    world.processes().add_live(supervisor.clone());
    inst.supervisor = Some(supervisor);
    inst.starter = Some(starter);
    world.store().put_instance(&inst)?;
    Ok(inst)
}

/// Gives `inst` a claim of a live agent session, stored.
#[track_caller]
fn agent_holds(world: &World, inst: &mut Instance) -> TestResult {
    let now = world.deps().clock.now();
    world.store().put_session(&Session {
        kind: HolderKind::Agent,
        ..testing::session(agent(), now)
    })?;
    inst.holders.push(Claim {
        session: agent(),
        since: now,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

#[test]
fn leave_stop_and_quit_stops_the_owned_lingering() -> TestResult {
    let world = world();
    let web = supervised(&world, held_web(&world)?, 1000, human())?;
    let now = world.deps().clock.now();
    let key = InstanceKey::new(project(), ServiceName("api".into()), MAIN.into(), 0);
    let api = supervised(&world, testing::instance(key, now), 1010, agent())?;
    let (worker, mut probe) = start(world.deps());
    first_view(&worker, &mut probe)?;

    worker.run(Effect::LeaveStopAndQuit);

    assert_eq!(leave_done(&mut probe)??, "left web\nstopped web");
    let stored = world.stored(&web.id)?;
    assert!(
        matches!(stored.state, InstanceState::Stopping { .. }),
        "{:?}",
        stored.state
    );
    assert!(!stored.held_by(&human()), "the claim is gone");
    assert_eq!(
        world.stored(&api.id)?.state,
        InstanceState::Ready,
        "an agent started api"
    );
    Ok(())
}

#[test]
fn leave_stop_and_quit_keeps_an_instance_an_agent_holds() -> TestResult {
    let world = world();
    let mut web = supervised(&world, held_web(&world)?, 1000, human())?;
    agent_holds(&world, &mut web)?;
    let (worker, mut probe) = start(world.deps());
    first_view(&worker, &mut probe)?;

    worker.run(Effect::LeaveStopAndQuit);

    assert_eq!(leave_done(&mut probe)??, "left web");
    let stored = world.stored(&web.id)?;
    assert_eq!(stored.state, InstanceState::Ready);
    assert!(stored.held_by(&agent()), "the agent keeps it");
    assert!(!stored.held_by(&human()));
    Ok(())
}

/// A session resolver that, when armed, fails the caller of the next human-only use case
/// (`human_caller` asks for the agent environment first, then resolves). The leave does
/// not ask for the environment, so the stop of `X` is the first to fail.
struct RefusesTheStop {
    inner: Arc<dyn SessionResolver>,
    armed: AtomicBool,
    fail_next: AtomicBool,
}

impl SessionResolver for RefusesTheStop {
    fn resolve(&self, hint: &CallerHint) -> Result<CallerIdentity, IdentityError> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(IdentityError::NotFound("no caller".into()));
        }
        self.inner.resolve(hint)
    }
    fn agent_session_detected(&self) -> bool {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.fail_next.store(true, Ordering::SeqCst);
        }
        self.inner.agent_session_detected()
    }
}

#[test]
fn a_stop_that_fails_after_a_good_leave_names_the_stop_and_keeps_the_left_lines() -> TestResult {
    let world = world();
    let web = supervised(&world, held_web(&world)?, 1000, human())?;
    let mut deps = world.deps();
    let sessions = Arc::new(RefusesTheStop {
        inner: Arc::clone(&deps.sessions),
        armed: AtomicBool::new(false),
        fail_next: AtomicBool::new(false),
    });
    deps.sessions = Arc::<RefusesTheStop>::clone(&sessions);
    let (worker, mut probe) = start(deps);
    first_view(&worker, &mut probe)?;
    sessions.armed.store(true, Ordering::SeqCst);

    worker.run(Effect::LeaveStopAndQuit);
    let e = expect_err(leave_done(&mut probe)?)?;

    assert_eq!(e, AppError::NoIdentity("stop: no caller".into()));
    let stored = world.stored(&web.id)?;
    assert_eq!(stored.state, InstanceState::Ready);
    assert!(!stored.held_by(&human()), "the leave was done");
    // The retry stops web, and its answer names what the first leave left too.
    worker.run(Effect::LeaveStopAndQuit);
    assert_eq!(leave_done(&mut probe)??, "left web\nstopped web");
    Ok(())
}

/// A config loader that waits, when told, before it answers: an action that is in flight.
struct Blocking {
    inner: Arc<dyn ConfigLoader>,
    blocked: Mutex<bool>,
    changed: Condvar,
}

impl Blocking {
    fn set(&self, blocked: bool) {
        if let Ok(mut flag) = self.blocked.lock() {
            *flag = blocked;
        }
        self.changed.notify_all();
    }
}

impl ConfigLoader for Blocking {
    fn load(
        &self,
        cwd: &std::path::Path,
        runtimes: &timeshare_app::runtime::RuntimeRegistry,
    ) -> Result<Option<LoadedConfig>, ConfigError> {
        if let Ok(mut flag) = self.blocked.lock() {
            while *flag {
                flag = match self.changed.wait(flag) {
                    Ok(flag) => flag,
                    Err(e) => e.into_inner(),
                };
            }
        }
        self.inner.load(cwd, runtimes)
    }
}

fn blocking(world: &World) -> (Deps, Arc<Blocking>) {
    let mut deps = world.deps();
    let block = Arc::new(Blocking {
        inner: Arc::clone(&deps.config),
        blocked: Mutex::new(false),
        changed: Condvar::new(),
    });
    deps.config = Arc::<Blocking>::clone(&block);
    (deps, block)
}

fn start_waiting(deps: Deps, wait: Duration) -> (Worker, Probe) {
    let (sender, inbox) = unbounded_channel();
    let worker = Worker::start_waiting(deps, MAIN.into(), Mailbox::new(sender), wait);
    (worker, Probe { inbox })
}

/// A message that comes within a short time, or none.
fn soon(probe: &mut Probe, limit: Duration) -> Option<Msg> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if let Ok(Inbox::Msg(msg)) = probe.inbox.try_recv() {
            return Some(*msg);
        }
        thread::sleep(Duration::from_millis(2));
    }
    None
}

#[test]
fn a_leave_waits_for_a_launch_in_flight_then_cancels_it_and_refuses_new_actions() -> TestResult {
    let world = world();
    held_web(&world)?;
    let (deps, block) = blocking(&world);
    let (worker, mut probe) = start_waiting(deps, Duration::from_millis(150));
    first_view(&worker, &mut probe)?;
    block.set(true);
    worker.run(Effect::BeginRun("default".into()));
    worker.run(Effect::LeaveAndQuit);

    // The launch is stuck, the wait runs out, the leave goes on: but it does not answer
    // until the late launch has ended.
    assert!(soon(&mut probe, Duration::from_millis(600)).is_none());
    worker.run(Effect::Join(InstanceId("demo.web.9.9".into())));
    let Some(Msg::Done {
        action: Action::Join,
        result: Err(AppError::Busy(_)),
        ..
    }) = soon(&mut probe, Duration::from_secs(2))
    else {
        return Err("a new action during a leave is refused at once".into());
    };
    block.set(false);

    let mut launched = false;
    let mut left = None;
    while left.is_none() {
        let msg = probe.next()?;
        if let Msg::Done {
            action: Action::BeginRun,
            result,
            ..
        } = &msg
        {
            launched = result.is_ok();
        }
        if let Msg::Done {
            action: Action::Leave,
            result,
            ..
        } = msg
        {
            left = Some(result);
        }
    }
    assert!(launched, "the late launch wrote its run");
    assert_eq!(left.ok_or("no leave")??, "left web");
    let runs = world.dev_runs().list(&project())?;
    assert_eq!(runs.len(), 1);
    assert!(
        world.dev_runs().cancel_requested(&project(), &runs[0].id)?,
        "the run that came late is cancelled by the second pass"
    );
    Ok(())
}

#[test]
fn a_leave_waits_for_a_join_in_flight_and_answers_after_it() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    let (deps, block) = blocking(&world);
    let (worker, mut probe) = start_waiting(deps, Duration::from_secs(20));
    first_view(&worker, &mut probe)?;
    block.set(true);
    worker.run(Effect::Join(inst.id));
    worker.run(Effect::LeaveAndQuit);

    assert!(
        soon(&mut probe, Duration::from_millis(400)).is_none(),
        "the leave waits for the join"
    );
    block.set(false);

    let mut order = Vec::new();
    while !order.contains(&Action::Leave) {
        if let Msg::Done { action, .. } = probe.next()? {
            order.push(action);
        }
    }
    assert_eq!(order, [Action::Join, Action::Leave]);
    Ok(())
}

#[test]
fn a_leave_does_not_wait_for_a_restart_in_flight() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    let (deps, block) = blocking(&world);
    let (worker, mut probe) = start_waiting(deps, Duration::from_secs(30));
    first_view(&worker, &mut probe)?;
    block.set(true);
    worker.run(Effect::Restart(inst.id));

    worker.run(Effect::LeaveAndQuit);

    let Some(Msg::Done {
        action: Action::Leave,
        result,
        ..
    }) = soon(&mut probe, Duration::from_secs(5))
    else {
        return Err("the leave waited for the restart".into());
    };
    assert_eq!(result?, "left web");
    block.set(false);
    Ok(())
}

#[test]
fn after_a_failed_leave_new_actions_start_again() -> TestResult {
    let world = world();
    held_web(&world)?;
    let (worker, mut probe) = start(world.deps());
    first_view(&worker, &mut probe)?;
    world
        .dev_runs()
        .fail_next(StoreError::Io("store gone".into()));

    worker.run(Effect::LeaveAndQuit);
    let e = expect_err(leave_done(&mut probe)?)?;
    assert!(e.to_string().contains("store gone"), "{e}");
    worker.run(Effect::BeginRun("default".into()));

    let Msg::Done {
        action: Action::BeginRun,
        result,
        ..
    } = probe.next()?
    else {
        return Err("no answer of the launch".into());
    };
    result?;
    Ok(())
}

/// A dev run store that panics once when the runs are listed (a cancel reads them).
struct PanicsOnce {
    inner: Arc<dyn DevRunStore>,
    armed: AtomicBool,
}

impl DevRunStore for PanicsOnce {
    fn put(&self, r: &DevRunRecord) -> Result<(), StoreError> {
        self.inner.put(r)
    }
    fn get(&self, p: &ProjectId, id: &DevRunId) -> Result<Option<DevRunRecord>, StoreError> {
        self.inner.get(p, id)
    }
    fn list(&self, p: &ProjectId) -> Result<Vec<DevRunRecord>, StoreError> {
        if self.armed.swap(false, Ordering::SeqCst) {
            std::panic::resume_unwind(Box::new("the store blew up"));
        }
        self.inner.list(p)
    }
    fn list_all(&self) -> Result<Vec<DevRunRecord>, StoreError> {
        self.inner.list_all()
    }
    fn request_cancel(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.request_cancel(p, id)
    }
    fn cancel_requested(&self, p: &ProjectId, id: &DevRunId) -> Result<bool, StoreError> {
        self.inner.cancel_requested(p, id)
    }
    fn delete(&self, p: &ProjectId, id: &DevRunId) -> Result<(), StoreError> {
        self.inner.delete(p, id)
    }
}

#[test]
fn a_panic_in_a_leave_opens_the_gate_again() -> TestResult {
    let world = world();
    held_web(&world)?;
    let mut deps = world.deps();
    let store = Arc::new(PanicsOnce {
        inner: Arc::clone(&deps.dev_runs),
        armed: AtomicBool::new(false),
    });
    deps.dev_runs = Arc::<PanicsOnce>::clone(&store);
    let (worker, mut probe) = start(deps);
    first_view(&worker, &mut probe)?;
    store.armed.store(true, Ordering::SeqCst);

    worker.run(Effect::LeaveAndQuit);
    let e = expect_err(leave_done(&mut probe)?)?;
    assert!(e.to_string().contains("the store blew up"), "{e}");
    worker.run(Effect::BeginRun("default".into()));

    let Msg::Done {
        action: Action::BeginRun,
        result,
        ..
    } = probe.next()?
    else {
        return Err("no answer of the launch".into());
    };
    result?;
    Ok(())
}

fn shared_for(world: &World, wait: Duration) -> Shared {
    Shared {
        deps: world.deps(),
        cwd: MAIN.into(),
        out: Mailbox::new(unbounded_channel().0),
        known: Arc::default(),
        gate: Arc::default(),
        left: Arc::default(),
        leave_wait: wait,
    }
}

#[test]
fn a_second_pass_that_fails_keeps_what_the_first_one_left_for_the_next_answer() -> TestResult {
    let world = world();
    let s = shared_for(&world, Duration::from_millis(20));
    s.known()
        .services
        .insert(InstanceId("demo.web.1.0".into()), "web".into());
    s.known()
        .services
        .insert(InstanceId("demo.api.1.0".into()), "api".into());
    // A launch is in flight when the leave starts, and ends during the first pass.
    assert!(s.gate.enter(Action::BeginRun));
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let failing_second = || {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            s.gate.exit(Action::BeginRun);
            Ok(vec![InstanceId("demo.web.1.0".into())])
        } else {
            Err(AppError::Busy("the second pass failed".into()))
        }
    };

    let e = expect_err(leave_waiting(&s, failing_second))?;

    assert!(e.to_string().contains("the second pass failed"), "{e}");
    // The retry works; its answer names what the first pass left too.
    leave_waiting(&s, || Ok(vec![InstanceId("demo.api.1.0".into())]))?;
    assert_eq!(left_lines(&s), ["left api", "left web"]);
    Ok(())
}

#[test]
fn the_lines_of_the_viewer_name_the_variant_of_an_instance() {
    let key = InstanceKey::new(project(), ServiceName("web".into()), MAIN.into(), 0);
    let default = testing::instance(key.clone(), Timestamp(1));
    let in_testdb = testing::instance(
        key.in_variant(Some(VariantName("testdb".into()))),
        Timestamp(1),
    );
    assert_eq!(display_name(&default), "web");
    assert_eq!(display_name(&in_testdb), "web (testdb)");
}

#[test]
fn the_farewell_lists_the_left_then_the_stopped_then_the_warnings() {
    let world = world();
    let s = shared_for(&world, Duration::from_millis(20));
    assert_eq!(farewell(&s, &DownReport::default()), "nothing to leave");
    let web = InstanceId("demo.web.1.0".into());
    s.known().services.insert(web.clone(), "web".into());
    s.left
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(web.clone());
    // api was not in the last view: its line still names the service, not the id.
    let report = DownReport {
        stopped: vec![
            timeshare_app::usecases::dev::DownTarget {
                service: ServiceName("web".into()),
                instance: web,
            },
            timeshare_app::usecases::dev::DownTarget {
                service: ServiceName("api".into()),
                instance: InstanceId("demo.api.1.0".into()),
            },
        ],
        warnings: vec!["could not notify".into()],
        ..DownReport::default()
    };

    assert_eq!(
        farewell(&s, &report),
        "left web\nstopped web\nstopped api\n  warning: could not notify"
    );
}

#[test]
fn a_quit_waits_a_little_for_a_launch_that_was_asked_for() -> TestResult {
    let world = world();
    let (deps, block) = blocking(&world);
    let (worker, mut probe) = start(deps);
    block.set(true);
    worker.run(Effect::BeginRun("default".into()));

    let began = Instant::now();
    let settled = worker.settle_launches(Duration::from_millis(250));

    assert!(!settled, "the launch is still in flight");
    assert!(began.elapsed() >= Duration::from_millis(250));
    block.set(false);
    assert!(worker.settle_launches(Duration::from_secs(5)));
    assert_eq!(
        world.dev_runs().list(&project())?.len(),
        1,
        "the launch is written"
    );
    let Msg::Done { result, .. } = probe.next()? else {
        return Err("no answer".into());
    };
    result?;
    Ok(())
}

#[test]
fn a_restart_in_flight_does_not_hold_a_quit() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    let (deps, block) = blocking(&world);
    let (worker, _probe) = start(deps);
    block.set(true);
    worker.run(Effect::Restart(inst.id));

    let began = Instant::now();
    assert!(worker.settle_launches(Duration::from_secs(5)));

    assert!(began.elapsed() < Duration::from_secs(1));
    block.set(false);
    Ok(())
}

#[test]
fn two_actions_of_one_kind_answer_each_with_its_own_target() -> TestResult {
    let world = world();
    let (worker, mut probe) = start(world.deps());

    worker.run(Effect::BeginRun("default".into()));
    worker.run(Effect::BeginRun("other".into()));

    let mut targets = Vec::new();
    for _ in 0..2 {
        let Msg::Done {
            action: Action::BeginRun,
            target,
            ..
        } = probe.next()?
        else {
            return Err("not a launch answer".into());
        };
        targets.push(target);
    }
    targets.sort();
    assert_eq!(targets, ["default", "other"]);
    Ok(())
}

#[test]
fn a_panic_on_a_worker_thread_ends_the_viewer_with_the_message() -> TestResult {
    let (sender, inbox) = unbounded_channel();
    let mut probe = Probe { inbox };

    spawn(&Mailbox::new(sender), "view-input", || {
        std::panic::resume_unwind(Box::new("boom on the thread"))
    });

    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Ok(Inbox::Failed(reason)) = probe.inbox.try_recv() {
            assert!(reason.contains("view-input thread panicked"), "{reason}");
            assert!(reason.contains("boom on the thread"), "{reason}");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(2));
    }
    Err("the viewer was not told".into())
}

#[test]
fn a_closed_mailbox_is_no_error() {
    let (sender, inbox) = unbounded_channel();
    drop(inbox);

    Mailbox::new(sender).msg(Msg::Stop);
}
