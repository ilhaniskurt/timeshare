use super::*;
use crate::view::fixtures::*;
use crate::view::history::{Dir, LogPos};
use crate::view::log_pane::{Anchor, Held, Page, SearchResult};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use proptest::prelude::*;
use std::ops::Range;
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_app::usecases::project_view::InstanceRow;
use timeshare_app::usecases::project_view::{ProjectView, Relation, RunState};
use timeshare_domain::dev_run::{DevRunEnd, DevRunId};
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::{InstanceState, ReadinessOutcome};
use timeshare_domain::resolution::Mode as ResolveMode;
use timeshare_domain::session::{HolderKind, Liveness};

struct H {
    model: Model,
    log: FakeLog,
    ms: u64,
}

impl H {
    fn new() -> Self {
        // 60 columns and 11 rows give a log area of 60 x 5: a tab, a rule, the log, a rule
        // and a panel of one row, a rule and the footer.
        let model = Model::new((60, 11), at(0));
        Self {
            model,
            log: FakeLog::numbered(50),
            ms: 0,
        }
    }

    /// Two services of this checkout, started by the caller, and tab 1 (api) open with its
    /// log loaded.
    fn opened() -> Self {
        let mut h = Self::new();
        h.show(two());
        let effects = h.press(KeyCode::Char('1'));
        h.serve(effects);
        h
    }

    fn show(&mut self, view: ProjectView) -> Vec<Effect> {
        self.model.update(Msg::View(Ok(snapshot(view))))
    }

    fn send(&mut self, event: KeyEvent) -> Vec<Effect> {
        self.model.update(Msg::Key(event))
    }

    fn press(&mut self, code: KeyCode) -> Vec<Effect> {
        self.send(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl(&mut self, c: char) -> Vec<Effect> {
        self.send(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn text(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c));
        }
    }

    fn tick(&mut self, ms: u64) -> Vec<Effect> {
        self.ms += ms;
        self.model.update(Msg::Tick(at(self.ms)))
    }

    /// Answers every page request of `effects` the way the worker does and returns the
    /// effects that the answers cause. A search is not answered.
    fn serve(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        let mut out = Vec::new();
        for effect in effects {
            if let Effect::Page(request) = effect {
                let result = self.log.serve(&request);
                out.extend(self.model.update(Msg::Page(request.instance, result)));
            } else {
                out.push(effect);
            }
        }
        out
    }

    fn answer(&mut self, request: &SearchRequest) -> Vec<Effect> {
        let result = self.log.search(request);
        self.model.update(Msg::Found(result))
    }

    fn follow(&self) -> TestResult<bool> {
        Ok(self.model.pane().ok_or("no pane")?.follow())
    }

    fn screen(&self) -> TestResult<Vec<String>> {
        Ok(screen(self.model.pane().ok_or("no pane")?, 60, 5))
    }

    fn status(&self) -> String {
        self.model.status().unwrap_or_default().to_owned()
    }
}

fn two() -> ProjectView {
    view(
        HERE,
        &["api", "web"],
        vec![
            ready("api", HERE, Relation::Started),
            ready("web", HERE, Relation::Started),
        ],
        vec![],
    )
}

fn with(rows: Vec<InstanceRow>) -> ProjectView {
    view(HERE, &["api", "web"], rows, vec![])
}

fn api_id() -> InstanceId {
    id_of(&ready("api", HERE, Relation::Started))
}

fn search_of(effects: &[Effect]) -> TestResult<SearchRequest> {
    match effects {
        [Effect::Search(request)] => Ok(request.clone()),
        other => Err(format!("expected one search, got {other:?}").into()),
    }
}

fn config_error() -> AppError {
    AppError::Config(ConfigError::message("bad toml".into()))
}

fn profiles() -> Vec<ProfileView> {
    ["default", "full"]
        .into_iter()
        .map(|name| ProfileView {
            name: name.into(),
            services: vec![svc("api")],
            mode: ResolveMode::Auto,
        })
        .collect()
}

#[test]
fn digits_and_arrows_select() {
    let mut h = H::new();
    h.show(two());
    assert_eq!(h.model.selected(), 0);
    let effects = h.press(KeyCode::Char('1'));
    assert_eq!(h.model.selected(), 1);
    assert!(
        matches!(&effects[..], [Effect::Page(r)] if r.instance == api_id() && !r.refresh),
        "{effects:?}"
    );
    h.press(KeyCode::Char('0'));
    assert_eq!(h.model.selected(), 0);
    assert_eq!(
        h.press(KeyCode::Char('9')),
        [],
        "a digit without a tab does nothing"
    );
    assert_eq!(h.model.selected(), 0);
    h.press(KeyCode::Left);
    assert_eq!(
        h.model.selected(),
        2,
        "left wraps from Home to the last tab"
    );
    h.press(KeyCode::Right);
    assert_eq!(h.model.selected(), 0, "right wraps to Home");
    h.press(KeyCode::Right);
    assert_eq!(h.model.selected(), 1);
}

#[test]
fn selecting_a_tab_clears_its_marks() {
    let mut h = H::new();
    h.show(two());
    let crashed = with(vec![
        ready("api", HERE, Relation::Started),
        row("web", HERE, Relation::Started, InstanceState::Crashed),
    ]);
    h.show(crashed);
    assert!(h.model.tabs().tabs()[2].crash_unseen);
    h.press(KeyCode::Char('2'));
    assert!(!h.model.tabs().tabs()[2].crash_unseen);
}

#[test]
fn log_sizes_of_other_tabs_set_unread() {
    let mut h = H::new();
    let ids = [api_id(), id_of(&ready("web", HERE, Relation::Started))];
    let sized = |a: u64, w: u64| Snapshot {
        view: two(),
        log_ends: ids.iter().cloned().zip([a, w]).collect(),
    };
    h.model.update(Msg::View(Ok(sized(5, 5))));
    h.model.update(Msg::View(Ok(sized(9, 5))));
    assert!(h.model.tabs().tabs()[1].unread);
    assert!(!h.model.tabs().tabs()[2].unread);
}

fn enter_mode(h: &mut H, mode: &str) -> TestResult {
    match mode {
        "normal" => {}
        "input" => {
            h.press(KeyCode::Char('/'));
        }
        "help" => {
            h.press(KeyCode::Char('?'));
        }
        "confirm" => {
            h.show(with(vec![
                with_holders(
                    ready("api", HERE, Relation::Started),
                    vec![
                        holder("you", HolderKind::Human, Liveness::Live, true),
                        holder("s-1", HolderKind::Agent, Liveness::Live, false),
                    ],
                ),
                ready("web", HERE, Relation::Started),
            ]));
            h.press(KeyCode::Char('r'));
        }
        "profiles" => {
            let mut v = two();
            v.profiles = profiles();
            h.show(v);
            h.press(KeyCode::Char('0'));
            h.press(KeyCode::Char('u'));
        }
        other => return Err(format!("unknown mode {other}").into()),
    }
    Ok(())
}

#[test]
fn q_and_ctrl_c_only_quit() -> TestResult {
    for mode in ["normal", "help", "confirm", "profiles"] {
        let mut h = H::opened();
        enter_mode(&mut h, mode)?;
        assert_eq!(h.press(KeyCode::Char('q')), [Effect::Quit], "{mode}");
        assert_eq!(h.ctrl('c'), [Effect::Quit], "{mode}");
    }
    let mut h = H::opened();
    enter_mode(&mut h, "input")?;
    assert_eq!(h.ctrl('c'), [Effect::Quit]);
    assert_eq!(h.press(KeyCode::Char('q')), []);
    assert_eq!(
        h.send(KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT)),
        []
    );
    assert_eq!(
        h.model.overlay(),
        &Overlay::Search("qQ".into()),
        "q and Q type"
    );
    assert_eq!(h.model.update(Msg::Stop), [Effect::Quit]);
    Ok(())
}

#[test]
fn ctrl_q_and_shift_q_leave_and_quit() -> TestResult {
    for mode in ["normal", "help", "confirm", "profiles"] {
        let mut h = H::opened();
        enter_mode(&mut h, mode)?;
        assert_eq!(h.ctrl('q'), [Effect::LeaveAndQuit], "{mode}");
    }
    let mut h = H::opened();
    assert_eq!(
        h.send(KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT)),
        [Effect::LeaveAndQuit]
    );
    enter_mode(&mut h, "input")?;
    assert_eq!(h.ctrl('q'), [], "a second leave while one runs is not sent");
    assert!(h.status().contains("leave"), "{}", h.status());
    Ok(())
}

fn done(action: Action, target: &str, result: Result<String, AppError>) -> Msg {
    Msg::Done {
        action,
        target: target.to_owned(),
        result,
    }
}

#[test]
fn a_failed_leave_shows_the_error_and_the_viewer_stays() {
    let mut h = H::opened();
    assert_eq!(h.ctrl('q'), [Effect::LeaveAndQuit]);
    let effects = h.model.update(done(
        Action::Leave,
        "project",
        Err(AppError::Internal("lock busy".into())),
    ));
    assert_eq!(effects, []);
    assert!(h.status().contains("lock busy"), "{}", h.status());
    assert_eq!(h.ctrl('q'), [Effect::LeaveAndQuit], "a second try goes out");
    let effects = h
        .model
        .update(done(Action::Leave, "project", Ok("left api".into())));
    assert_eq!(effects, [Effect::Quit]);
    assert_eq!(h.model.farewell(), Some("left api"));
}

#[test]
fn x_sends_leave_stop_and_quit_once() {
    let mut h = H::opened();
    assert_eq!(h.ctrl('x'), [Effect::LeaveStopAndQuit]);
    assert_eq!(h.ctrl('x'), [], "a second X while it runs is not sent");
    assert_eq!(h.ctrl('q'), [], "nor a Q");
    assert_eq!(
        h.send(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT)),
        []
    );
    let effects = h.model.update(done(
        Action::Leave,
        "project",
        Ok("left api\nstopped api".into()),
    ));
    assert_eq!(effects, [Effect::Quit]);
    assert_eq!(h.model.farewell(), Some("left api\nstopped api"));
}

#[derive(Clone, Debug)]
enum Op {
    Tick(u64),
    Good(u8),
    Bad(bool),
    Resize(u16, u16),
    Done(u8, bool),
    Page(u64, u8),
    Found(u64, u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u64..3_000).prop_map(Op::Tick),
        (0u8..5).prop_map(Op::Good),
        any::<bool>().prop_map(Op::Bad),
        (0u16..200, 0u16..60).prop_map(|(w, h)| Op::Resize(w, h)),
        (0u8..4, any::<bool>()).prop_map(|(a, ok)| Op::Done(a, ok)),
        (0u64..6, 0u8..4).prop_map(|(id, kind)| Op::Page(id, kind)),
        (0u64..6, 0u8..3).prop_map(|(id, kind)| Op::Found(id, kind)),
    ]
}

fn good(kind: u8) -> ProjectView {
    let mine = with_holders(
        ready("api", HERE, Relation::Started),
        vec![holder("you", HolderKind::Human, Liveness::Live, true)],
    );
    let running = run(HERE, &["web"], RunState::Running, vec![plan("web")]);
    match kind {
        0 => with(vec![mine]),
        1 => with(vec![
            mine,
            row("web", HERE, Relation::Joined, InstanceState::Crashed),
        ]),
        2 => with(vec![ready("web", "/work/feat", Relation::ViewOnly)]),
        3 => view(HERE, &["api", "web"], vec![mine], vec![running]),
        _ => with(vec![]),
    }
}

fn page_of(id: u64, kind: u8) -> Msg {
    let log = FakeLog::numbered(5);
    let page = match kind {
        0 => Err(AppError::Internal("read failed".into())),
        _ => Ok(Page {
            lines: (0..usize::from(kind) * 2)
                .map(|i| log.line(i % 5))
                .collect(),
            log_end: log.end(),
            more_before: kind == 2,
            more_after: kind == 3,
            rotated: kind == 3,
            held: Held::default(),
        }),
    };
    Msg::Page(api_id(), PageResult { id, page })
}

fn found_of(id: u64, kind: u8) -> Msg {
    let found = match kind {
        0 => Err(AppError::Internal("search failed".into())),
        1 => Ok(None),
        _ => Ok(Some(LogPos(id * 7))),
    };
    Msg::Found(SearchResult {
        id,
        instance: api_id(),
        found,
    })
}

/// The id of the page request and of the search that wait for an answer, as the effects
/// say.
#[derive(Default)]
struct Waiting {
    page: Option<u64>,
    search: Option<u64>,
}

impl Waiting {
    fn note(&mut self, effects: &[Effect]) {
        for effect in effects {
            match effect {
                Effect::Page(r) => self.page = Some(r.id),
                Effect::Search(r) => self.search = Some(r.id),
                Effect::Refresh
                | Effect::BeginRun(_)
                | Effect::Restart(_)
                | Effect::Join(_)
                | Effect::Renew
                | Effect::LeaveAndQuit
                | Effect::LeaveStopAndQuit
                | Effect::Copy(_)
                | Effect::Quit => {}
            }
        }
    }
}

fn action_of(n: u8) -> Action {
    [
        Action::BeginRun,
        Action::Restart,
        Action::Join,
        Action::Leave,
    ][usize::from(n)]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    #[test]
    fn nothing_is_claimed_without_a_key(ops in prop::collection::vec(op(), 1000)) {
        let mut h = H::opened();
        let mut ms = 0;
        let mut waiting = Waiting::default();
        h.press(KeyCode::Char('/'));
        h.text("line");
        waiting.note(&h.press(KeyCode::Enter));
        for op in ops {
            let effects = match op {
                Op::Tick(step) => {
                    ms += step;
                    h.model.update(Msg::Tick(at(ms)))
                }
                Op::Good(kind) => h.show(good(kind)),
                Op::Bad(config) => {
                    let e = if config { config_error() } else { AppError::Internal("x".into()) };
                    h.model.update(Msg::View(Err(e)))
                }
                Op::Resize(w, hh) => h.model.update(Msg::Resize(w, hh)),
                Op::Done(a, ok) => {
                    // A leave that worked quits; that is the answer to a key, not a claim.
                    let result = if ok && a != 3 { Ok("done".into()) } else { Err(AppError::Internal("no".into())) };
                    let action = action_of(a);
                    let target = match action {
                        Action::BeginRun => "default".to_owned(),
                        Action::Restart | Action::Join => api_id().0,
                        Action::Leave => "project".to_owned(),
                    };
                    h.model.update(done(action, &target, result))
                }
                Op::Page(id, kind) => {
                    let id = waiting.page.take().unwrap_or(id);
                    h.model.update(page_of(id, kind))
                }
                Op::Found(id, kind) => {
                    let id = waiting.search.take().unwrap_or(id);
                    h.model.update(found_of(id, kind))
                }
            };
            waiting.note(&effects);
            for effect in &effects {
                prop_assert!(
                    matches!(
                        effect,
                        Effect::Refresh | Effect::Page(_) | Effect::Search(_) | Effect::Renew
                    ),
                    "{effect:?}"
                );
            }
        }
    }
}

#[test]
fn u_opens_profiles_and_enter_begins() {
    let mut h = H::new();
    let mut v = two();
    v.profiles = profiles();
    h.show(v);
    assert_eq!(h.press(KeyCode::Char('u')), []);
    assert_eq!(h.model.overlay(), &Overlay::Profiles("default".into()));
    h.press(KeyCode::Down);
    assert_eq!(h.model.overlay(), &Overlay::Profiles("full".into()));
    h.press(KeyCode::Down);
    assert_eq!(
        h.model.overlay(),
        &Overlay::Profiles("full".into()),
        "the list stops at its end"
    );
    assert_eq!(h.press(KeyCode::Enter), [Effect::BeginRun("full".into())]);
    assert_eq!(h.model.overlay(), &Overlay::None);
    h.press(KeyCode::Char('u'));
    assert_eq!(h.press(KeyCode::Esc), []);
    assert_eq!(h.model.overlay(), &Overlay::None);
}

#[test]
fn u_works_only_on_home() {
    let mut h = H::new();
    let mut v = two();
    v.profiles = profiles();
    h.show(v);
    h.press(KeyCode::Char('1'));
    assert_eq!(h.press(KeyCode::Char('u')), []);
    assert_eq!(h.model.overlay(), &Overlay::None);
}

#[test]
fn u_with_a_config_error_shows_a_status_and_no_list() {
    let mut h = H::new();
    h.model.update(Msg::View(Err(config_error())));
    h.press(KeyCode::Char('u'));
    assert_eq!(h.model.overlay(), &Overlay::None);
    assert!(h.status().contains("config"), "{}", h.status());

    let mut h = H::new();
    let mut v = two();
    v.profiles = profiles();
    h.show(v);
    h.model.update(Msg::View(Err(config_error())));
    h.press(KeyCode::Char('u'));
    assert_eq!(
        h.model.overlay(),
        &Overlay::None,
        "the old list is not offered"
    );
    assert!(h.status().contains("config"), "{}", h.status());

    let mut h = H::new();
    h.model
        .update(Msg::View(Err(AppError::Internal("io".into()))));
    h.press(KeyCode::Char('u'));
    assert_eq!(h.model.overlay(), &Overlay::None);
}

#[test]
fn a_second_begin_run_while_one_is_running_is_allowed() {
    let mut h = H::new();
    let mut v = two();
    v.profiles = profiles();
    h.show(v);
    h.press(KeyCode::Char('u'));
    assert_eq!(
        h.press(KeyCode::Enter),
        [Effect::BeginRun("default".into())]
    );
    h.press(KeyCode::Char('u'));
    h.press(KeyCode::Down);
    assert_eq!(
        h.press(KeyCode::Enter),
        [Effect::BeginRun("full".into())],
        "another profile is another target"
    );
    h.press(KeyCode::Char('u'));
    assert_eq!(
        h.press(KeyCode::Enter),
        [],
        "the same profile again is ignored"
    );
    assert!(h.status().contains("default"), "{}", h.status());
    h.model
        .update(done(Action::BeginRun, "default", Ok("started".into())));
    h.press(KeyCode::Char('u'));
    assert_eq!(
        h.press(KeyCode::Enter),
        [Effect::BeginRun("default".into())]
    );
}

#[test]
fn r_needs_a_claim() {
    let mut h = H::new();
    h.show(with(vec![
        ready("api", HERE, Relation::ViewOnly),
        ready("web", HERE, Relation::Joined),
    ]));
    h.press(KeyCode::Char('1'));
    assert_eq!(h.press(KeyCode::Char('r')), []);
    assert!(h.status().contains("press j"), "{}", h.status());
    h.press(KeyCode::Char('2'));
    let id = id_of(&ready("web", HERE, Relation::Joined));
    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(id)]);
    h.press(KeyCode::Char('0'));
    assert_eq!(h.press(KeyCode::Char('r')), []);
}

#[test]
fn a_restart_that_runs_blocks_the_same_restart() {
    let mut h = H::opened();
    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(api_id())]);
    assert_eq!(h.press(KeyCode::Char('r')), []);
    assert!(h.status().contains("api"), "{}", h.status());
    h.model.update(done(
        Action::Restart,
        &api_id().0,
        Ok("restarted api".into()),
    ));
    assert_eq!(h.status(), "restarted api");
    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(api_id())]);
}

fn held_by_other(liveness: Liveness) -> ProjectView {
    with(vec![
        with_holders(
            ready("api", HERE, Relation::Started),
            vec![
                holder("you", HolderKind::Human, Liveness::Live, true),
                holder("s-cb87", HolderKind::Agent, liveness, false),
            ],
        ),
        ready("web", HERE, Relation::Started),
    ])
}

#[test]
fn r_asks_when_another_session_holds() -> TestResult {
    let mut h = H::new();
    h.show(held_by_other(Liveness::Live));
    h.press(KeyCode::Char('1'));
    assert_eq!(h.press(KeyCode::Char('r')), []);
    let Overlay::Confirm(confirm) = h.model.overlay().clone() else {
        return Err("no confirmation".into());
    };
    assert_eq!(confirm.instance, api_id());
    assert_eq!(confirm.holders, ["s-cb87"]);
    let mut h = H::new();
    h.show(held_by_other(Liveness::Parked));
    h.press(KeyCode::Char('1'));
    assert_eq!(
        h.press(KeyCode::Char('r')),
        [Effect::Restart(api_id())],
        "a parked holder does not need asking"
    );
    Ok(())
}

#[test]
fn y_confirms_and_esc_does_not() {
    let mut h = H::new();
    h.show(held_by_other(Liveness::Live));
    h.press(KeyCode::Char('1'));
    h.press(KeyCode::Char('r'));
    assert_eq!(h.press(KeyCode::Esc), []);
    assert_eq!(h.model.overlay(), &Overlay::None);
    assert_eq!(
        h.press(KeyCode::Char('y')),
        [],
        "y after Esc copies nothing"
    );
    h.press(KeyCode::Char('r'));
    assert_eq!(h.press(KeyCode::Char('x')), []);
    assert!(
        matches!(h.model.overlay(), Overlay::Confirm(_)),
        "another key keeps asking"
    );
    assert_eq!(h.press(KeyCode::Char('y')), [Effect::Restart(api_id())]);
    assert_eq!(h.model.overlay(), &Overlay::None);
}

#[test]
fn j_only_on_a_running_view_only_tab() {
    for state in [
        InstanceState::Starting,
        InstanceState::Ready,
        InstanceState::Restarting,
    ] {
        let mut h = H::new();
        h.show(with(vec![row("api", HERE, Relation::ViewOnly, state)]));
        h.press(KeyCode::Char('1'));
        assert_eq!(
            h.press(KeyCode::Char('j')),
            [Effect::Join(api_id())],
            "{state:?}"
        );
    }
    for (relation, state) in [
        (Relation::Started, InstanceState::Ready),
        (Relation::Joined, InstanceState::Ready),
        (Relation::ViewOnly, InstanceState::Crashed),
        (
            Relation::ViewOnly,
            InstanceState::Stopping {
                reason: timeshare_domain::instance::StopReason::Requested,
            },
        ),
    ] {
        let mut h = H::new();
        h.show(with(vec![row("api", HERE, relation, state)]));
        h.press(KeyCode::Char('1'));
        assert_eq!(h.press(KeyCode::Char('j')), [], "{relation:?} {state:?}");
    }
    let mut h = H::new();
    h.show(with(vec![ready("api", HERE, Relation::ViewOnly)]));
    assert_eq!(h.press(KeyCode::Char('j')), [], "not on Home");
    h.press(KeyCode::Char('1'));
    h.press(KeyCode::Char('j'));
    assert_eq!(
        h.press(KeyCode::Char('j')),
        [],
        "the same join twice is ignored"
    );
    h.show(with(vec![]));
    h.model.update(done(
        Action::Join,
        &api_id().0,
        Err(AppError::Internal("nope".into())),
    ));
    assert!(h.status().contains("nope"), "{}", h.status());
    assert_eq!(
        h.press(KeyCode::Char('j')),
        [],
        "a gone tab cannot be joined"
    );
}

#[test]
fn scroll_up_stops_follow_and_end_resumes() -> TestResult {
    let mut h = H::opened();
    assert!(h.follow()?);
    assert_eq!(h.screen()?.last().map(String::as_str), Some("line 49"));
    let effects = h.press(KeyCode::Up);
    assert!(!h.follow()?);
    assert_eq!(h.screen()?.first().map(String::as_str), Some("line 44"));
    h.serve(effects);
    let effects = h.press(KeyCode::End);
    assert!(h.follow()?);
    assert!(
        matches!(&effects[..], [Effect::Page(r)] if r.from == Anchor::End),
        "{effects:?}"
    );
    Ok(())
}

#[test]
fn f_toggles_follow() -> TestResult {
    let mut h = H::opened();
    h.press(KeyCode::Char('f'));
    assert!(!h.follow()?);
    assert_eq!(
        h.screen()?.last().map(String::as_str),
        Some("line 49"),
        "the view stays"
    );
    let effects = h.press(KeyCode::Char('f'));
    assert!(h.follow()?);
    assert!(
        matches!(&effects[..], [Effect::Page(r)] if r.from == Anchor::End),
        "{effects:?}"
    );
    Ok(())
}

#[test]
fn follow_moves_with_new_output() -> TestResult {
    let mut h = H::opened();
    h.log.push("fresh");
    let effects = h.tick(100);
    assert!(effects.contains(&Effect::Refresh));
    h.serve(effects);
    assert_eq!(h.screen()?.last().map(String::as_str), Some("fresh"));
    Ok(())
}

#[test]
fn not_following_keeps_the_view_when_output_arrives() -> TestResult {
    let mut h = H::opened();
    h.press(KeyCode::Char('f'));
    h.log.push("fresh");
    let effects = h.tick(100);
    h.serve(effects);
    assert_eq!(h.screen()?.last().map(String::as_str), Some("line 49"));
    Ok(())
}

#[test]
fn only_a_tick_refreshes_and_only_the_selected_process_tab() {
    let mut h = H::new();
    h.show(two());
    let effects = h.tick(100);
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Page(_))),
        "Home has no log"
    );
    let effects = h.press(KeyCode::Char('1'));
    assert!(matches!(&effects[..], [Effect::Page(r)] if !r.refresh));
    let answered = h.serve(effects);
    assert_eq!(answered, []);
    let effects = h.tick(100);
    let pages: Vec<&PageRequest> = effects
        .iter()
        .filter_map(|e| {
            if let Effect::Page(r) = e {
                Some(r)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(pages.len(), 1);
    assert!(pages[0].refresh);
    assert_eq!(pages[0].instance, api_id());
    let blocked = h.tick(100);
    assert!(
        !blocked.iter().any(|e| matches!(e, Effect::Page(_))),
        "one request in flight at a time"
    );
    let follow_up = h.serve(effects);
    assert!(
        follow_up
            .iter()
            .any(|e| matches!(e, Effect::Page(r) if r.refresh)),
        "the need that waited goes out when the answer comes: {follow_up:?}"
    );
}

#[test]
fn a_page_for_another_instance_or_an_old_request_is_ignored() -> TestResult {
    let mut h = H::opened();
    let effects = h.tick(100);
    let request = effects
        .iter()
        .find_map(|e| {
            if let Effect::Page(r) = e {
                Some(r.clone())
            } else {
                None
            }
        })
        .ok_or("no page request")?;
    let mut stale = h.log.serve(&request);
    stale.id += 5;
    assert_eq!(
        h.model.update(Msg::Page(request.instance.clone(), stale)),
        []
    );
    let other = id_of(&ready("web", HERE, Relation::Started));
    assert_eq!(h.model.update(Msg::Page(other, h.log.serve(&request))), []);
    let unknown = InstanceId("nothing.here.00000000.0".into());
    assert_eq!(
        h.model.update(Msg::Page(unknown, h.log.serve(&request))),
        []
    );
    Ok(())
}

#[test]
fn state_is_read_every_500_ms_and_one_read_at_a_time() {
    let mut h = H::new();
    assert_eq!(h.tick(100), [Effect::Refresh], "the first tick reads");
    h.show(two());
    assert_eq!(h.tick(400), []);
    assert_eq!(h.tick(100), [Effect::Refresh]);
    assert_eq!(h.tick(600), [], "a read is in flight");
    h.model
        .update(Msg::View(Err(AppError::Internal("x".into()))));
    assert_eq!(
        h.tick(1),
        [Effect::Refresh],
        "a failed read ends the read in flight"
    );
}

fn renewable() -> ProjectView {
    with(vec![with_holders(
        ready("api", HERE, Relation::Started),
        vec![holder("you", HolderKind::Human, Liveness::Live, true)],
    )])
}

#[test]
fn renew_at_most_once_a_minute() {
    let mut h = H::new();
    h.tick(100);
    h.show(renewable());
    assert!(h.tick(100).contains(&Effect::Renew));
    h.tick(30_000);
    h.show(renewable());
    assert!(!h.tick(29_000).contains(&Effect::Renew));
    assert!(!h.tick(800).contains(&Effect::Renew));
    h.show(renewable());
    assert!(h.tick(200).contains(&Effect::Renew));
}

#[test]
fn renew_needs_a_live_human_claim_in_the_last_good_view() {
    let cases = [
        (HolderKind::Agent, Liveness::Live, Relation::Started),
        (HolderKind::Human, Liveness::Parked, Relation::Started),
        (HolderKind::Human, Liveness::Live, Relation::ViewOnly),
    ];
    for (kind, liveness, relation) in cases {
        let mut h = H::new();
        h.show(with(vec![with_holders(
            ready("api", HERE, relation),
            vec![holder("you", kind, liveness, true)],
        )]));
        assert!(
            !h.tick(100).contains(&Effect::Renew),
            "{kind:?} {liveness:?} {relation:?}"
        );
    }
    let mut h = H::new();
    assert!(!h.tick(100).contains(&Effect::Renew), "no view yet");
    h.show(renewable());
    h.model
        .update(Msg::View(Err(AppError::Internal("x".into()))));
    assert!(
        h.tick(100).contains(&Effect::Renew),
        "the last good view counts"
    );
}

#[test]
fn failed_view_keeps_the_last_good_data_and_warns() -> TestResult {
    let mut h = H::new();
    h.show(two());
    let effects = h
        .model
        .update(Msg::View(Err(AppError::Internal("disk gone".into()))));
    assert_eq!(effects, []);
    assert!(h.model.view().is_some());
    assert_eq!(h.model.tabs().len(), 3);
    let warning = h.model.warning().ok_or("no warning")?;
    assert!(warning.contains("disk gone"), "{warning}");
    h.show(two());
    assert_eq!(h.model.warning(), None);
    Ok(())
}

#[test]
fn a_failed_run_gives_its_text_to_its_tab() -> TestResult {
    let mut h = H::new();
    let api = ready("api", HERE, Relation::Started);
    let running = run(HERE, &["web"], RunState::Running, vec![plan("web")]);
    h.show(view(
        HERE,
        &["api", "web"],
        vec![api.clone()],
        vec![running],
    ));
    assert_eq!(h.model.tabs().len(), 3, "the plan gives web a tab");
    assert!(h.model.failure_of(2).is_none());
    let mut ended = run(HERE, &["web"], RunState::Ended, vec![plan("web")]);
    ended.record.end = Some((at(5), failure("web did not answer")));
    h.show(view(HERE, &["api", "web"], vec![api], vec![ended]));
    let failure = h.model.failure_of(2).ok_or("no failure")?;
    assert_eq!(failure.message, "web did not answer");
    assert!(h.model.failure_of(1).is_none());
    assert!(h.model.failure_of(0).is_none());
    Ok(())
}

/// The index of the tab of `service` in this checkout.
fn tab_of(h: &H, service: &str) -> TestResult<usize> {
    h.model
        .tabs()
        .tabs()
        .iter()
        .position(|t| t.service.as_ref().is_some_and(|s| s.0 == service))
        .ok_or_else(|| format!("no tab for {service}").into())
}

/// Shows `ended` as the run was seen while it ran, so that its services have their tabs,
/// then as it ended.
fn show_ended(h: &mut H, ended: ProjectView) {
    let mut running = ended.clone();
    for r in &mut running.runs {
        r.state = RunState::Running;
        r.record.end = None;
    }
    h.show(running);
    h.show(ended);
}

/// A worktree dev up that failed with a mismatch on api at 5 ms, with web asked for too.
fn mismatch_on_api(web: InstanceRow) -> ProjectView {
    let mut ended = run(
        HERE,
        &["api", "web"],
        RunState::Ended,
        vec![plan("api"), plan("web")],
    );
    ended.record.end = Some((at(5), unresolved_end("api", 1)));
    view(HERE, &["api", "web"], vec![web], vec![ended])
}

fn web_row(state: InstanceState, started_ms: u64, ready_ms: Option<u64>) -> InstanceRow {
    let mut web = row("web", HERE, Relation::Started, state);
    web.instance.started_at = at(started_ms);
    web.instance.last_ready_at = ready_ms.map(at);
    web
}

#[test]
fn a_failure_is_hidden_on_a_tab_whose_instance_became_ready_after_the_run_ended() -> TestResult {
    let mut h = H::new();
    show_ended(
        &mut h,
        mismatch_on_api(web_row(InstanceState::Starting, 2, None)),
    );
    let (api, web) = (tab_of(&h, "api")?, tab_of(&h, "web")?);
    assert!(h.model.failure_of(api).is_some());
    assert!(h.model.failure_of(web).is_some(), "not ready yet");

    h.show(mismatch_on_api(web_row(InstanceState::Ready, 2, Some(9))));
    assert!(h.model.failure_of(web).is_none(), "ready after the end");
    assert!(h.model.failure_of(api).is_some(), "api has no instance");
    assert_eq!(h.model.failed_runs().len(), 1, "Home keeps its row");

    h.show(mismatch_on_api(web_row(InstanceState::Ready, 7, None)));
    assert!(h.model.failure_of(web).is_none(), "started after the end");

    h.show(mismatch_on_api(web_row(InstanceState::Ready, 2, Some(4))));
    assert!(h.model.failure_of(web).is_some(), "ready before the end");
    Ok(())
}

fn readiness_run(end: DevRunEnd, api: &InstanceRow, web: &InstanceRow) -> ProjectView {
    let mut ended = run(
        HERE,
        &["api", "web"],
        RunState::Ended,
        vec![
            plan("api"),
            plan("web"),
            committed("api", &id_of(api)),
            settled("api", &id_of(api), ReadinessOutcome::Answered),
            committed("web", &id_of(web)),
            settled("web", &id_of(web), ReadinessOutcome::TimedOut),
        ],
    );
    ended.record.end = Some((at(5), end));
    view(
        HERE,
        &["api", "web"],
        vec![api.clone(), web.clone()],
        vec![ended],
    )
}

#[test]
fn a_readiness_failure_shows_only_on_the_tab_of_the_service_that_failed() -> TestResult {
    let api = ready("api", HERE, Relation::Started);
    let web = row("web", HERE, Relation::Started, InstanceState::Starting);
    let mut h = H::new();
    show_ended(&mut h, readiness_run(readiness_end("web", 1), &api, &web));
    let (api_tab, web_tab) = (tab_of(&h, "api")?, tab_of(&h, "web")?);
    assert!(h.model.failure_of(web_tab).is_some());
    assert!(h.model.failure_of(api_tab).is_none());
    assert_eq!(h.model.failed_runs().len(), 1);
    Ok(())
}

#[test]
fn a_readiness_failure_without_the_service_in_its_message_goes_to_the_last_one_not_ready()
-> TestResult {
    let api = ready("api", HERE, Relation::Started);
    let web = row("web", HERE, Relation::Started, InstanceState::Starting);
    let DevRunEnd::Failed(mut failure) = readiness_end("web", 0) else {
        return Err("not a failure".into());
    };
    failure.message = "something else".into();
    let mut h = H::new();
    show_ended(
        &mut h,
        readiness_run(DevRunEnd::Failed(failure), &api, &web),
    );
    assert!(h.model.failure_of(tab_of(&h, "web")?).is_some());
    assert!(h.model.failure_of(tab_of(&h, "api")?).is_none());
    Ok(())
}

#[test]
fn slash_searches_and_n_repeats() -> TestResult {
    let mut h = H::opened();
    h.press(KeyCode::Char('/'));
    assert_eq!(h.model.overlay(), &Overlay::Search(String::new()));
    h.text("line 3");
    h.press(KeyCode::Backspace);
    h.press(KeyCode::Char('3'));
    let first = search_of(&h.press(KeyCode::Enter))?;
    assert_eq!(h.model.overlay(), &Overlay::None);
    assert_eq!(first.needle, "line 3");
    assert_eq!(first.instance, api_id());
    assert_eq!((first.from, first.inclusive), (h.log.pos(45), true));

    let wrapped = search_of(&h.answer(&first))?;
    assert_eq!((wrapped.from, wrapped.inclusive), (LogPos(0), true));
    let effects = h.answer(&wrapped);
    assert_eq!(h.status(), "search wrapped");
    assert!(!h.follow()?);
    assert!(
        matches!(&effects[..], [Effect::Page(r)] if r.held.top == Some(h.log.pos(3))),
        "{effects:?}"
    );
    h.serve(effects);
    assert_eq!(h.screen()?.first().map(String::as_str), Some("line 3"));

    let next = search_of(&h.press(KeyCode::Char('n')))?;
    assert_eq!(
        (next.from, next.inclusive, next.dir),
        (h.log.pos(3), false, Dir::Forward)
    );
    h.answer(&next);
    assert_eq!(
        h.model.pane().and_then(LogPane::matched),
        Some(h.log.pos(30))
    );
    let back = search_of(&h.send(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)))?;
    assert_eq!((back.from, back.dir), (h.log.pos(30), Dir::Back));
    h.answer(&back);
    assert_eq!(
        h.model.pane().and_then(LogPane::matched),
        Some(h.log.pos(3))
    );
    Ok(())
}

#[test]
fn a_search_with_no_hit_says_so() -> TestResult {
    let mut h = H::opened();
    h.press(KeyCode::Char('/'));
    h.text("zzz");
    let first = search_of(&h.press(KeyCode::Enter))?;
    let wrapped = search_of(&h.answer(&first))?;
    assert_eq!(h.answer(&wrapped), []);
    assert_eq!(h.status(), "not found: zzz");
    Ok(())
}

#[test]
fn search_input_esc_cancels_and_empty_input_runs_nothing() {
    let mut h = H::opened();
    h.press(KeyCode::Char('/'));
    h.text("abc");
    assert_eq!(h.press(KeyCode::Esc), []);
    assert_eq!(h.model.overlay(), &Overlay::None);
    h.press(KeyCode::Char('/'));
    assert_eq!(h.press(KeyCode::Enter), [], "no needle, no search");
    assert_eq!(h.press(KeyCode::Char('n')), []);
    assert!(h.status().contains('/'), "{}", h.status());
}

#[test]
fn search_is_for_process_tabs_only() {
    let mut h = H::new();
    h.show(two());
    h.press(KeyCode::Char('/'));
    assert_eq!(h.model.overlay(), &Overlay::None);
}

#[test]
fn a_rotation_drops_a_search_that_was_asked_before_it() -> TestResult {
    let mut h = H::opened();
    h.press(KeyCode::Char('/'));
    h.text("line 3");
    let request = search_of(&h.press(KeyCode::Enter))?;
    let tick = h.tick(100);
    let page = tick
        .iter()
        .find_map(|e| {
            if let Effect::Page(r) = e {
                Some(r.clone())
            } else {
                None
            }
        })
        .ok_or("no page request")?;
    let mut result = h.log.serve(&page);
    if let Ok(p) = &mut result.page {
        p.rotated = true;
    }
    h.model.update(Msg::Page(page.instance, result));
    assert!(h.status().contains("rotated"), "{}", h.status());
    let before = h.model.pane().and_then(LogPane::top_pos);
    assert_eq!(h.answer(&request), []);
    assert_eq!(h.model.pane().and_then(LogPane::top_pos), before);
    Ok(())
}

#[test]
fn v_then_y_copies_the_lines() -> TestResult {
    let mut h = H::opened();
    h.log.lines[46] = "\x1b[32mgreen\x1b[0m 46".into();
    let effects = h.tick(100);
    h.serve(effects);
    h.press(KeyCode::Char('v'));
    assert!(!h.follow()?);
    let before = h.screen()?;
    h.press(KeyCode::Down);
    h.press(KeyCode::Down);
    assert_eq!(
        h.screen()?,
        before,
        "arrows extend the selection, they do not scroll"
    );
    let effects = h.press(KeyCode::Char('y'));
    assert_eq!(effects, [Effect::Copy("line 45\ngreen 46\nline 47".into())]);
    assert!(h.status().contains("3 lines"), "{}", h.status());
    assert_eq!(h.press(KeyCode::Char('y')), [], "the selection ended");
    Ok(())
}

#[test]
fn esc_ends_the_selection() -> TestResult {
    let mut h = H::opened();
    h.press(KeyCode::Char('v'));
    h.press(KeyCode::Down);
    assert!(h.model.pane().ok_or("no pane")?.selecting());
    h.press(KeyCode::Esc);
    assert!(!h.model.pane().ok_or("no pane")?.selecting());
    assert_eq!(h.press(KeyCode::Char('y')), []);
    Ok(())
}

#[test]
fn the_wheel_scrolls_three_rows() -> TestResult {
    let mut h = H::opened();
    let wheel = |kind| {
        Msg::Mouse(MouseEvent {
            kind,
            column: 3,
            row: 3,
            modifiers: KeyModifiers::NONE,
        })
    };
    let effects = h.model.update(wheel(MouseEventKind::ScrollUp));
    assert!(!h.follow()?);
    assert_eq!(h.screen()?.first().map(String::as_str), Some("line 42"));
    h.serve(effects);
    h.model.update(wheel(MouseEventKind::ScrollDown));
    assert_eq!(h.screen()?.first().map(String::as_str), Some("line 45"));
    Ok(())
}

#[test]
fn a_click_on_the_tab_bar_selects_by_the_hit_map() {
    let mut h = H::new();
    h.show(two());
    let cells: Vec<(Range<u16>, usize)> = vec![(0..6, 0), (6..12, 1), (12..20, 2)];
    h.model.set_hit_map(HitMap { row: 0, cells });
    let click = |column, row| {
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    h.model.update(click(13, 0));
    assert_eq!(h.model.selected(), 2);
    h.model.update(click(13, 4));
    assert_eq!(h.model.selected(), 2, "a click below the bar does nothing");
    h.model.update(click(40, 0));
    assert_eq!(
        h.model.selected(),
        2,
        "a click past the last tab does nothing"
    );
    h.model.update(click(1, 0));
    assert_eq!(h.model.selected(), 0);
}

#[test]
fn a_resize_updates_the_size() {
    let mut h = H::new();
    assert_eq!(h.model.update(Msg::Resize(50, 12)), []);
    assert_eq!(h.model.size(), (50, 12));
}

#[test]
fn done_results_show_in_the_status_line() {
    let mut h = H::new();
    h.model
        .update(done(Action::Join, "", Ok("joined api".into())));
    assert_eq!(h.status(), "joined api");
    h.model.update(done(
        Action::BeginRun,
        "",
        Err(AppError::Internal("no port".into())),
    ));
    assert!(h.status().contains("no port"), "{}", h.status());
}

#[test]
fn a_status_goes_away_after_a_while() {
    let mut h = H::new();
    h.model
        .update(done(Action::Join, "", Ok("joined api".into())));
    h.tick(4_000);
    assert_eq!(h.status(), "joined api");
    h.tick(2_000);
    assert_eq!(h.status(), "");
}

#[test]
fn help_opens_and_closes() {
    let mut h = H::new();
    h.press(KeyCode::Char('?'));
    assert_eq!(h.model.overlay(), &Overlay::Help);
    h.press(KeyCode::Char('?'));
    assert_eq!(h.model.overlay(), &Overlay::None);
}

#[test]
fn home_lists_the_failed_runs_newest_first() {
    let mut h = H::new();
    let failed = |id: &str, message: &str| {
        let mut r = run(HERE, &["web"], RunState::Ended, vec![]);
        r.record.id = DevRunId(id.into());
        r.record.end = Some((at(5), failure(message)));
        r
    };
    let mut ok = run(HERE, &["api"], RunState::Ended, vec![]);
    ok.record.end = Some((at(5), DevRunEnd::Succeeded));
    assert_eq!(h.model.failed_runs().len(), 0);
    h.show(view(
        HERE,
        &["api", "web"],
        Vec::new(),
        vec![failed("a", "first"), ok, failed("b", "second")],
    ));
    let messages: Vec<&str> = h
        .model
        .failed_runs()
        .into_iter()
        .map(|(_, f)| f.message.as_str())
        .collect();
    assert_eq!(messages, ["second", "first"]);
}

#[test]
fn ctrl_q_in_the_search_box_leaves_and_quits() {
    let mut h = H::opened();
    h.press(KeyCode::Char('/'));
    h.text("ab");
    assert_eq!(h.ctrl('q'), [Effect::LeaveAndQuit]);
}

#[test]
fn a_clock_that_steps_back_does_not_stop_the_reads() {
    let mut h = H::new();
    assert_eq!(h.tick(10_000), [Effect::Refresh]);
    h.show(two());
    assert_eq!(h.model.update(Msg::Tick(at(2_000))), [Effect::Refresh]);
}

#[test]
fn scrolling_down_to_the_last_row_resumes_follow() {
    let mut h = H::opened();
    h.press(KeyCode::Char('f'));
    for (name, down) in [("arrow", KeyCode::Down), ("page", KeyCode::PageDown)] {
        let mut g = H::opened();
        let up = g.press(KeyCode::Up);
        g.serve(up);
        assert!(!g.follow().unwrap_or(true), "{name}");
        let effects = g.press(down);
        assert!(g.follow().unwrap_or(false), "{name}");
        assert!(
            matches!(&effects[..], [Effect::Page(r)] if r.from == Anchor::End),
            "{name}: {effects:?}"
        );
    }
    let wheel = |kind| {
        Msg::Mouse(MouseEvent {
            kind,
            column: 3,
            row: 3,
            modifiers: KeyModifiers::NONE,
        })
    };
    h.model.update(wheel(MouseEventKind::ScrollUp));
    h.model.update(wheel(MouseEventKind::ScrollDown));
    assert!(h.follow().unwrap_or(false), "wheel");
}

#[test]
fn the_profile_list_keeps_the_name_when_the_list_changes() {
    let mut h = H::new();
    let mut v = two();
    v.profiles = profiles();
    h.show(v.clone());
    h.press(KeyCode::Char('u'));
    h.press(KeyCode::Down);
    assert_eq!(h.model.overlay(), &Overlay::Profiles("full".into()));
    v.profiles.reverse();
    v.profiles.insert(
        0,
        ProfileView {
            name: "extra".into(),
            services: vec![],
            mode: ResolveMode::Auto,
        },
    );
    h.show(v);
    assert_eq!(h.press(KeyCode::Enter), [Effect::BeginRun("full".into())]);
}

#[test]
fn a_profile_that_went_away_while_the_list_was_open_launches_nothing() {
    let mut h = H::new();
    let mut v = two();
    v.profiles = profiles();
    h.show(v.clone());
    h.press(KeyCode::Char('u'));
    h.press(KeyCode::Down);
    v.profiles.retain(|p| p.name != "full");
    h.show(v);
    assert_eq!(h.press(KeyCode::Enter), []);
    assert_eq!(h.model.overlay(), &Overlay::None);
}

/// Answers the page and search requests in `effects` and those that the answers cause, and
/// counts the answers. It stops at `limit`.
fn quiesce(h: &mut H, effects: Vec<Effect>, limit: usize) -> usize {
    let mut todo = effects;
    let mut answers = 0;
    while !todo.is_empty() && answers < limit {
        let mut more = Vec::new();
        for effect in todo {
            match effect {
                Effect::Page(request) => {
                    answers += 1;
                    let result = h.log.serve(&request);
                    more.extend(h.model.update(Msg::Page(request.instance, result)));
                }
                Effect::Search(request) => {
                    answers += 1;
                    more.extend(h.answer(&request));
                }
                Effect::Refresh
                | Effect::BeginRun(_)
                | Effect::Restart(_)
                | Effect::Join(_)
                | Effect::Renew
                | Effect::LeaveAndQuit
                | Effect::LeaveStopAndQuit
                | Effect::Copy(_)
                | Effect::Quit => {}
            }
        }
        todo = more;
    }
    answers
}

fn key_code() -> impl Strategy<Value = (KeyCode, KeyModifiers)> {
    let plain = |c: char| (KeyCode::Char(c), KeyModifiers::NONE);
    prop_oneof![
        Just((KeyCode::Up, KeyModifiers::NONE)),
        Just((KeyCode::Down, KeyModifiers::NONE)),
        Just((KeyCode::PageUp, KeyModifiers::NONE)),
        Just((KeyCode::PageDown, KeyModifiers::NONE)),
        Just((KeyCode::Home, KeyModifiers::NONE)),
        Just((KeyCode::End, KeyModifiers::NONE)),
        Just((KeyCode::Enter, KeyModifiers::NONE)),
        Just((KeyCode::Esc, KeyModifiers::NONE)),
        Just((KeyCode::Backspace, KeyModifiers::NONE)),
        Just((KeyCode::Left, KeyModifiers::NONE)),
        Just((KeyCode::Right, KeyModifiers::NONE)),
        Just((KeyCode::Char('N'), KeyModifiers::SHIFT)),
        prop::sample::select(vec![
            'f', '/', 'n', 'v', 'y', '1', '2', '0', 'l', 'i', '4', '9'
        ])
        .prop_map(plain),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn keys_followed_only_by_answers_reach_quiescence(
        keys in prop::collection::vec(key_code(), 1..40),
        size in prop::sample::select(vec![0usize, 1, 7, 60]),
    ) {
        let mut h = H::new();
        h.log = FakeLog::numbered(size);
        h.show(two());
        let mut pending = Vec::new();
        for (code, modifiers) in keys {
            pending.extend(h.send(KeyEvent::new(code, modifiers)));
        }
        let answers = quiesce(&mut h, pending, 200);
        prop_assert!(answers < 200, "endless requests: {answers} answers");
    }
}

#[test]
fn two_restarts_that_end_in_the_other_order_free_their_own_targets() {
    let mut h = H::new();
    h.show(with(vec![
        ready("api", HERE, Relation::Joined),
        ready("web", HERE, Relation::Joined),
    ]));
    let api = id_of(&ready("api", HERE, Relation::Joined));
    let web = id_of(&ready("web", HERE, Relation::Joined));
    h.press(KeyCode::Char('1'));
    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(api.clone())]);
    h.press(KeyCode::Char('2'));
    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(web.clone())]);

    // The restart of web ends first: only web is free again.
    h.model
        .update(done(Action::Restart, &web.0, Ok("restarted web".into())));

    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(web)]);
    h.press(KeyCode::Char('1'));
    assert_eq!(h.press(KeyCode::Char('r')), [], "api is still restarting");
    h.model
        .update(done(Action::Restart, &api.0, Ok("restarted api".into())));
    assert_eq!(h.press(KeyCode::Char('r')), [Effect::Restart(api)]);
}

#[test]
fn every_effect_that_wants_an_answer_names_a_target_that_the_model_waits_for() {
    let mut h = H::opened();
    let effects = [h.press(KeyCode::Char('r')), h.ctrl('q')].concat();
    assert_eq!(effects.len(), 2);
    for effect in effects {
        let (action, target) = effect.target().unwrap_or((Action::Join, String::new()));
        assert!(
            h.model.pending.contains(&(action, target.clone())),
            "{effect:?} -> {action:?} {target:?} in {:?}",
            h.model.pending
        );
    }
    assert_eq!(Effect::Refresh.target(), None);
}
