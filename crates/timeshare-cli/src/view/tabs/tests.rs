use super::*;
use crate::view::fixtures::*;
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_app::usecases::project_view::{ProjectView, Relation, RunState};
use timeshare_domain::instance::InstanceState;

fn names(tabs: &Tabs) -> Vec<String> {
    tabs.tabs().iter().map(|t| t.name.clone()).collect()
}

fn tab(tabs: &Tabs, name: &str) -> TestResult<Tab> {
    tabs.tabs()
        .iter()
        .find(|t| t.name == name)
        .cloned()
        .ok_or_else(|| format!("no tab {name}").into())
}

fn index(tabs: &Tabs, name: &str) -> TestResult<usize> {
    tabs.tabs()
        .iter()
        .position(|t| t.name == name)
        .ok_or_else(|| format!("no tab {name}").into())
}

#[test]
fn home_is_the_first_tab_of_an_empty_project() {
    let mut tabs = Tabs::new();
    tabs.sync(&view(HERE, &[], vec![], vec![]));
    assert_eq!(names(&tabs), ["Home"]);
    assert_eq!(tabs.tabs()[0].id, TabId::Home);
    assert_eq!(tabs.split(), 1);
}

#[test]
fn here_services_first_in_config_order_then_other_worktrees() {
    let rows = vec![
        ready("api", "/work/feat-map", Relation::ViewOnly),
        ready("web", HERE, Relation::ViewOnly),
        ready("api", HERE, Relation::ViewOnly),
    ];
    let mut tabs = Tabs::new();
    tabs.sync(&view(HERE, &["api", "web"], rows, vec![]));
    assert_eq!(names(&tabs), ["Home", "api", "web", "api@feat-map"]);
    assert_eq!(tabs.split(), 3);
    assert_eq!(tabs.tabs()[1].id, TabId::Here(svc("api")));
    assert!(matches!(tabs.tabs()[3].id, TabId::Instance(_)));
}

#[test]
fn other_worktrees_are_ordered_by_branch_then_service() {
    let rows = vec![
        ready("web", "/work/zeta", Relation::ViewOnly),
        ready("web", "/work/alpha", Relation::ViewOnly),
        ready("api", "/work/zeta", Relation::ViewOnly),
    ];
    let mut tabs = Tabs::new();
    tabs.sync(&view(HERE, &["api", "web"], rows, vec![]));
    assert_eq!(names(&tabs), ["Home", "web@alpha", "api@zeta", "web@zeta"]);
}

#[test]
fn planned_service_gets_a_tab_before_its_instance() -> TestResult {
    let runs = vec![run(HERE, &["web"], RunState::Running, vec![plan("web")])];
    let mut tabs = Tabs::new();
    tabs.sync(&view(
        HERE,
        &["api", "web"],
        vec![ready("api", HERE, Relation::Started)],
        runs.clone(),
    ));
    assert_eq!(names(&tabs), ["Home", "api", "web"]);
    assert_eq!(tab(&tabs, "web")?.instance, None);
    let web = ready("web", HERE, Relation::Started);
    let web_id = id_of(&web);
    tabs.sync(&view(
        HERE,
        &["api", "web"],
        vec![ready("api", HERE, Relation::Started), web],
        runs,
    ));
    assert_eq!(names(&tabs), ["Home", "api", "web"]);
    assert_eq!(tab(&tabs, "web")?.instance, Some(web_id));
    Ok(())
}

#[test]
fn a_finished_or_foreign_run_plans_no_tab() {
    let ended = run(HERE, &["web"], RunState::Ended, vec![plan("web")]);
    let elsewhere = run(
        "/work/other",
        &["api"],
        RunState::Running,
        vec![plan("api")],
    );
    let mut tabs = Tabs::new();
    tabs.sync(&view(HERE, &["api", "web"], vec![], vec![ended, elsewhere]));
    assert_eq!(names(&tabs), ["Home"]);
}

#[test]
fn a_new_here_tab_goes_before_the_split() -> TestResult {
    let mut tabs = Tabs::new();
    let rows = vec![
        ready("api", HERE, Relation::ViewOnly),
        ready("api", "/work/feat-map", Relation::ViewOnly),
    ];
    tabs.sync(&view(HERE, &["api", "web"], rows.clone(), vec![]));
    assert_eq!(names(&tabs), ["Home", "api", "api@feat-map"]);
    let mut more = rows;
    more.push(ready("web", HERE, Relation::ViewOnly));
    tabs.sync(&view(HERE, &["api", "web"], more, vec![]));
    assert_eq!(names(&tabs), ["Home", "api", "web", "api@feat-map"]);
    assert_eq!(index(&tabs, "api")?, 1);
    assert_eq!(tabs.split(), 3);
    Ok(())
}

#[test]
fn joining_or_leaving_does_not_move_a_tab() {
    let rows = |a, w| {
        vec![
            ready("api", HERE, a),
            ready("web", HERE, w),
            ready("api", "/work/feat-map", Relation::ViewOnly),
        ]
    };
    let mut tabs = Tabs::new();
    tabs.sync(&view(
        HERE,
        &["api", "web"],
        rows(Relation::ViewOnly, Relation::Started),
        vec![],
    ));
    let before = names(&tabs);
    tabs.sync(&view(
        HERE,
        &["api", "web"],
        rows(Relation::Joined, Relation::ViewOnly),
        vec![],
    ));
    assert_eq!(names(&tabs), before);
    tabs.sync(&view(
        HERE,
        &["api", "web"],
        rows(Relation::ViewOnly, Relation::Joined),
        vec![],
    ));
    assert_eq!(names(&tabs), before);
}

#[test]
fn worktree_run_that_joins_main_keeps_its_place() -> TestResult {
    let wt = "/work/wt";
    let planned_run = run(wt, &["web"], RunState::Running, vec![plan("web")]);
    let mut tabs = Tabs::new();
    tabs.sync(&view(wt, &["web"], vec![], vec![planned_run]));
    assert_eq!(names(&tabs), ["Home", "web"]);

    let main_web = ready("web", HERE, Relation::Joined);
    let joined = run(
        wt,
        &["web"],
        RunState::Running,
        vec![plan("web"), committed("web", &id_of(&main_web))],
    );
    tabs.sync(&view(wt, &["web"], vec![main_web.clone()], vec![joined]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    let web = tab(&tabs, "web@main")?;
    assert_eq!(web.id, TabId::Here(svc("web")));
    assert_eq!(web.instance, Some(id_of(&main_web)));
    Ok(())
}

#[test]
fn on_open_a_held_instance_of_another_checkout_fills_the_slot() -> TestResult {
    let wt = "/work/wt";
    let rows = vec![
        ready("web", "/work/other", Relation::Joined),
        ready("web", HERE, Relation::Joined),
        ready("api", "/work/other", Relation::ViewOnly),
    ];
    let main_id = id_of(&rows[1]);
    let mut tabs = Tabs::new();
    tabs.sync(&view(wt, &["api", "web"], rows, vec![]));
    assert_eq!(names(&tabs), ["Home", "web@main", "api@other", "web@other"]);
    let slot = tab(&tabs, "web@main")?;
    assert_eq!(slot.id, TabId::Here(svc("web")));
    assert_eq!(slot.instance, Some(main_id));
    assert_eq!(tabs.split(), 2);
    Ok(())
}

#[test]
fn join_while_open_does_not_fill_a_slot() -> TestResult {
    let wt = "/work/wt";
    let mut tabs = Tabs::new();
    tabs.sync(&view(wt, &["web"], vec![], vec![]));
    assert_eq!(names(&tabs), ["Home"]);
    let main_web = ready("web", HERE, Relation::Joined);
    tabs.sync(&view(wt, &["web"], vec![main_web], vec![]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    assert!(matches!(tab(&tabs, "web@main")?.id, TabId::Instance(_)));
    assert_eq!(tabs.split(), 1);
    Ok(())
}

#[test]
fn stopped_instance_keeps_a_grey_tab() -> TestResult {
    let mut tabs = Tabs::new();
    let api = ready("api", HERE, Relation::Started);
    let api_id = id_of(&api);
    tabs.sync(&view(HERE, &["api"], vec![api], vec![]));
    assert!(!tab(&tabs, "api")?.gone);
    tabs.sync(&view(HERE, &["api"], vec![], vec![]));
    let gone = tab(&tabs, "api")?;
    assert!(gone.gone);
    assert_eq!(gone.instance, Some(api_id));
    let kept = tabs.row(1).ok_or("no kept row")?;
    assert_eq!(kept.instance.state, InstanceState::Ready);
    Ok(())
}

#[test]
fn a_gone_instance_that_returns_is_not_gone() -> TestResult {
    let mut tabs = Tabs::new();
    let api = ready("api", HERE, Relation::Started);
    tabs.sync(&view(HERE, &["api"], vec![api.clone()], vec![]));
    tabs.sync(&view(HERE, &["api"], vec![], vec![]));
    tabs.sync(&view(HERE, &["api"], vec![api], vec![]));
    assert!(!tab(&tabs, "api")?.gone);
    assert_eq!(names(&tabs), ["Home", "api"]);
    Ok(())
}

fn crash_view(web: InstanceState) -> ProjectView {
    view(
        HERE,
        &["api", "web"],
        vec![
            ready("api", HERE, Relation::Started),
            row("web", HERE, Relation::Started, web),
        ],
        vec![],
    )
}

#[test]
fn crash_sets_the_mark_until_selected() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&crash_view(InstanceState::Ready));
    assert!(!tab(&tabs, "web")?.crash_unseen);
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(tab(&tabs, "web")?.crash_unseen);
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(tab(&tabs, "web")?.crash_unseen);
    assert!(tabs.select(index(&tabs, "web")?));
    assert!(!tab(&tabs, "web")?.crash_unseen);
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(
        !tab(&tabs, "web")?.crash_unseen,
        "the same crash does not mark again"
    );
    Ok(())
}

#[test]
fn a_crash_of_the_selected_tab_sets_no_mark() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&crash_view(InstanceState::Ready));
    tabs.select(index(&tabs, "web")?);
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(!tab(&tabs, "web")?.crash_unseen);
    Ok(())
}

#[test]
fn an_instance_already_crashed_on_the_first_view_is_marked() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(tab(&tabs, "web")?.crash_unseen);
    assert!(!tab(&tabs, "api")?.crash_unseen);
    Ok(())
}

#[test]
fn new_output_sets_unread_until_selected() -> TestResult {
    let mut tabs = Tabs::new();
    let view = crash_view(InstanceState::Ready);
    tabs.sync(&view);
    let ids: Vec<_> = view.worktrees[0].instances.iter().map(id_of).collect();
    let ends = |a: u64, w: u64| {
        [(ids[0].clone(), a), (ids[1].clone(), w)]
            .into_iter()
            .collect()
    };
    tabs.note_log_ends(&ends(10, 10));
    assert!(
        !tab(&tabs, "web")?.unread,
        "the first read only sets the baseline"
    );
    tabs.note_log_ends(&ends(10, 20));
    assert!(tab(&tabs, "web")?.unread);
    assert!(!tab(&tabs, "api")?.unread);
    tabs.select(index(&tabs, "web")?);
    assert!(!tab(&tabs, "web")?.unread);
    tabs.note_log_ends(&ends(10, 30));
    assert!(
        !tab(&tabs, "web")?.unread,
        "the selected tab has no unread output"
    );
    tabs.select(0);
    tabs.note_log_ends(&ends(10, 5));
    assert!(
        tab(&tabs, "web")?.unread,
        "a shorter log is a rotation, so new output"
    );
    Ok(())
}

#[test]
fn select_and_step_wrap_around_all_tabs() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&crash_view(InstanceState::Ready));
    assert_eq!(tabs.selected(), 0);
    assert_eq!(tabs.step(false), 2);
    assert_eq!(tabs.step(true), 1);
    tabs.select(2);
    assert_eq!(tabs.step(true), 0);
    assert!(!tabs.select(9), "no such tab");
    assert_eq!(tabs.selected(), 2);
    let _ = expect_err(tabs.row(0).ok_or("Home has no row"))?;
    Ok(())
}

#[test]
fn the_selected_tab_stays_selected_when_a_tab_is_added_before_it() -> TestResult {
    let mut tabs = Tabs::new();
    let rows = vec![
        ready("api", HERE, Relation::ViewOnly),
        ready("api", "/work/feat-map", Relation::ViewOnly),
    ];
    tabs.sync(&view(HERE, &["api", "web"], rows.clone(), vec![]));
    assert!(tabs.select(index(&tabs, "api@feat-map")?));
    let mut more = rows;
    more.push(ready("web", HERE, Relation::ViewOnly));
    tabs.sync(&view(HERE, &["api", "web"], more, vec![]));
    assert_eq!(tabs.selected(), index(&tabs, "api@feat-map")?);
    Ok(())
}

#[test]
fn one_crash_marks_once() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&crash_view(InstanceState::Ready));
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(tabs.select(index(&tabs, "web")?));
    assert!(tabs.select(0));
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(
        !tab(&tabs, "web")?.crash_unseen,
        "the same crash does not mark again"
    );
    tabs.sync(&crash_view(InstanceState::Ready));
    tabs.sync(&crash_view(InstanceState::Crashed));
    assert!(tab(&tabs, "web")?.crash_unseen, "a new crash marks again");
    Ok(())
}
