use super::pages::{Pages, search};
use super::*;
use crate::view::fixtures::FakeLog;
use crate::view::history::{Dir, LogPos};
use crate::view::log_pane::{Anchor, Held, PageRequest, SearchRequest};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timeshare_app::config::{ProjectConfig, ServiceConfig};
use timeshare_app::ports::config::{ConfigError, LoadedConfig};
use timeshare_app::ports::dev_runs::DevRunStore;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::session::{CallerIdentity, IdSourceKind};
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::testing::{self, TestResult, World, dev_run};
use timeshare_domain::claim::Claim;
use timeshare_domain::dev_run::{DevRunId, DevRunRecord};
use timeshare_domain::ids::{InstanceKey, ServiceName, SessionId};
use timeshare_domain::instance::Instance;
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

    worker.action(Action::Join, |_| {
        std::panic::resume_unwind(Box::new("boom"))
    });

    let Msg::Done(Action::Join, Err(AppError::Internal(text))) = probe.next()? else {
        return Err("no Done with the error of the panic".into());
    };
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

    let Msg::Done(Action::BeginRun, Ok(text)) = probe.next()? else {
        return Err("the launch did not start".into());
    };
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

    let Msg::Done(Action::Leave, Ok(text)) = probe.next()? else {
        return Err("the leave did not work".into());
    };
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

    let Msg::Done(Action::Leave, Err(e)) = probe.next()? else {
        return Err("a leave with no project must fail".into());
    };
    assert!(e.to_string().contains("not loaded"), "{e}");
    assert!(world.stored(&inst.id)?.held_by(&human()), "the claim stays");
    Ok(())
}

#[test]
fn leave_uses_the_project_of_the_last_good_view_when_the_config_breaks() -> TestResult {
    let world = world();
    let inst = held_web(&world)?;
    world
        .dev_runs()
        .put(&dev_run("run-1", &project().0, Timestamp(1)))?;
    let (worker, mut probe) = start(world.deps());
    worker.run(Effect::Refresh);
    let Msg::View(Ok(_)) = probe.next()? else {
        return Err("no view".into());
    };
    world
        .config()
        .set_error(MAIN, ConfigError::message("broken".into()));

    worker.run(Effect::LeaveAndQuit);

    // The launches are cancelled; the leave itself needs the config and fails, so the
    // viewer stays and says why.
    let Msg::Done(Action::Leave, Err(_)) = probe.next()? else {
        return Err("a leave without a config must fail".into());
    };
    assert!(
        world
            .dev_runs()
            .cancel_requested(&project(), &DevRunId("run-1".into()))?
    );
    assert!(world.stored(&inst.id)?.held_by(&human()));
    Ok(())
}

#[test]
fn a_closed_mailbox_is_no_error() {
    let (sender, inbox) = unbounded_channel();
    drop(inbox);

    Mailbox::new(sender).msg(Msg::Stop);
}
