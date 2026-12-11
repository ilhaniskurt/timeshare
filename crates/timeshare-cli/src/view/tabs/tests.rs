use super::*;
use crate::view::fixtures::*;
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_app::usecases::project_view::{InstanceRow, ProjectView, Relation, RunRow, RunState};
use timeshare_domain::ids::InstanceId;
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
    tabs.note_log_ends(&ends(10, 30));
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

const WT: &str = "/work/wt";

fn main_web(relation: Relation) -> InstanceRow {
    ready("web", HERE, relation)
}

fn is_slot(tab: &Tab, service: &str) -> bool {
    tab.id == TabId::Here(svc(service))
}

fn run_with(state: RunState, instance: &InstanceRow) -> RunRow {
    run(
        WT,
        &["web"],
        state,
        vec![plan("web"), committed("web", &id_of(instance))],
    )
}

#[test]
fn a_slot_that_adopts_an_instance_removes_its_tab_and_carries_the_marks() -> TestResult {
    let mut tabs = Tabs::new();
    let main = main_web(Relation::Joined);
    let ends = |n: u64| [(id_of(&main), n)].into_iter().collect();
    tabs.sync(&view(WT, &["web"], vec![], vec![]));
    tabs.sync(&view(WT, &["web"], vec![main.clone()], vec![]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    assert!(matches!(tabs.tabs()[1].id, TabId::Instance(_)));
    tabs.note_log_ends(&ends(1));
    tabs.note_log_ends(&ends(2));
    assert!(tab(&tabs, "web@main")?.unread);
    let run = run_with(RunState::Running, &main);
    tabs.sync(&view(WT, &["web"], vec![main], vec![run]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    let merged = tab(&tabs, "web@main")?;
    assert!(is_slot(&merged, "web"), "{merged:?}");
    assert!(merged.unread, "the marks go to the slot");
    Ok(())
}

#[test]
fn a_selected_instance_tab_that_is_merged_leaves_the_slot_selected() {
    let mut tabs = Tabs::new();
    let main = main_web(Relation::Joined);
    let other = ready("api", "/work/feat", Relation::ViewOnly);
    tabs.sync(&view(WT, &["web"], vec![], vec![]));
    tabs.sync(&view(
        WT,
        &["web"],
        vec![other.clone(), main.clone()],
        vec![],
    ));
    assert_eq!(names(&tabs), ["Home", "api@feat", "web@main"]);
    assert!(tabs.select(2));
    let run = run_with(RunState::Running, &main);
    tabs.sync(&view(WT, &["web"], vec![other, main], vec![run]));
    assert_eq!(names(&tabs), ["Home", "web@main", "api@feat"]);
    assert_eq!(tabs.selected(), 1);
    assert!(is_slot(&tabs.tabs()[1], "web"));
}

#[test]
fn a_merge_before_the_selected_tab_keeps_that_tab_selected() -> TestResult {
    let mut tabs = Tabs::new();
    let main = main_web(Relation::Joined);
    let other = ready("api", "/work/feat", Relation::ViewOnly);
    tabs.sync(&view(WT, &["web"], vec![], vec![]));
    tabs.sync(&view(
        WT,
        &["web"],
        vec![other.clone(), main.clone()],
        vec![],
    ));
    assert!(tabs.select(index(&tabs, "api@feat")?));
    let run = run_with(RunState::Running, &main);
    tabs.sync(&view(WT, &["web"], vec![other, main], vec![run]));
    assert_eq!(tabs.selected(), index(&tabs, "api@feat")?);
    Ok(())
}

#[test]
fn a_service_enabled_later_takes_its_instance_from_the_instance_tab() {
    let mut tabs = Tabs::new();
    let web = ready("web", HERE, Relation::Started);
    tabs.sync(&view(HERE, &[], vec![web.clone()], vec![]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    assert_eq!(
        tabs.split(),
        2,
        "an instance of this checkout is before the split"
    );
    assert!(tabs.select(1));
    tabs.sync(&view(HERE, &["web"], vec![web], vec![]));
    assert_eq!(names(&tabs), ["Home", "web"]);
    assert!(is_slot(&tabs.tabs()[1], "web"));
    assert_eq!(tabs.selected(), 1);
}

#[test]
fn a_live_instance_of_this_checkout_takes_the_slot_of_a_gone_foreign_one() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&view(
        WT,
        &["web"],
        vec![main_web(Relation::Joined)],
        vec![],
    ));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    assert!(is_slot(&tabs.tabs()[1], "web"));
    assert!(tabs.select(1));
    tabs.sync(&view(WT, &["web"], vec![], vec![]));
    assert!(tab(&tabs, "web@main")?.gone);
    let here = ready("web", WT, Relation::Started);
    tabs.sync(&view(WT, &["web"], vec![here.clone()], vec![]));
    assert_eq!(names(&tabs), ["Home", "web", "web@main"]);
    assert_eq!(tabs.split(), 2);
    let slot = tab(&tabs, "web")?;
    assert!(is_slot(&slot, "web"));
    assert_eq!(slot.instance, Some(id_of(&here)));
    assert!(!slot.gone);
    let old = tab(&tabs, "web@main")?;
    assert!(matches!(old.id, TabId::Instance(_)));
    assert!(old.gone, "the displaced instance keeps a grey tab");
    assert_eq!(tabs.selected(), 1, "the selected slot stays selected");
    assert_eq!(
        tabs.row(2).map(|r| r.instance.state),
        Some(InstanceState::Ready)
    );
    Ok(())
}

#[test]
fn a_live_instance_of_this_checkout_takes_the_slot_of_a_live_foreign_one() -> TestResult {
    let mut tabs = Tabs::new();
    let main = main_web(Relation::Joined);
    tabs.sync(&view(WT, &["web"], vec![main.clone()], vec![]));
    assert!(tabs.select(1));
    let here = ready("web", WT, Relation::Started);
    tabs.sync(&view(
        WT,
        &["web"],
        vec![main.clone(), here.clone()],
        vec![],
    ));
    assert_eq!(names(&tabs), ["Home", "web", "web@main"]);
    assert_eq!(tab(&tabs, "web")?.instance, Some(id_of(&here)));
    let old = tab(&tabs, "web@main")?;
    assert_eq!(old.instance, Some(id_of(&main)));
    assert!(!old.gone);
    assert!(index(&tabs, "web@main")? >= tabs.split());
    assert_eq!(tabs.selected(), 1);
    Ok(())
}

#[test]
fn other_instances_of_this_checkout_are_tabs_before_the_split_after_the_slots() {
    let mut tabs = Tabs::new();
    let rows = vec![
        ready("web", "/work/feat", Relation::ViewOnly),
        row_at("web", HERE, 1, Relation::ViewOnly, InstanceState::Ready),
        ready("db", HERE, Relation::ViewOnly),
        ready("web", HERE, Relation::ViewOnly),
        ready("api", HERE, Relation::ViewOnly),
    ];
    tabs.sync(&view(HERE, &["api", "web"], rows.clone(), vec![]));
    assert_eq!(
        names(&tabs),
        ["Home", "api", "web", "db@main", "web@main#1", "web@feat"]
    );
    assert_eq!(tabs.split(), 5);
    let mut more = rows;
    more.push(row_at(
        "api",
        HERE,
        2,
        Relation::ViewOnly,
        InstanceState::Ready,
    ));
    tabs.sync(&view(HERE, &["api", "web"], more, vec![]));
    assert_eq!(
        names(&tabs),
        [
            "Home",
            "api",
            "web",
            "db@main",
            "web@main#1",
            "api@main#2",
            "web@feat"
        ]
    );
    assert_eq!(tabs.split(), 6);
}

#[test]
fn a_variant_instance_does_not_take_the_slot_of_its_service() -> TestResult {
    let default = ready("web", HERE, Relation::ViewOnly);
    let in_testdb = row_in_variant(
        "web",
        HERE,
        "testdb",
        Relation::ViewOnly,
        InstanceState::Ready,
    );
    let mut tabs = Tabs::new();
    tabs.sync(&view(
        HERE,
        &["web"],
        vec![in_testdb.clone(), default.clone()],
        vec![],
    ));

    let slot = tab(&tabs, "web")?;
    assert_eq!(slot.id, TabId::Here(svc("web")));
    assert_eq!(slot.instance, Some(id_of(&default)));
    let own = tabs
        .tabs()
        .iter()
        .find(|t| t.id == TabId::Instance(id_of(&in_testdb)))
        .ok_or("the variant instance has no tab of its own")?;
    assert_eq!(own.instance, Some(id_of(&in_testdb)));
    assert!(
        own.name.starts_with("web@") && own.name.ends_with(" (testdb)"),
        "the tab says its variant: {:?}",
        own.name
    );
    assert!(!slot.name.contains("testdb"), "{:?}", slot.name);
    Ok(())
}

#[test]
fn a_held_variant_instance_of_another_checkout_does_not_fill_the_slot_on_open() {
    let in_testdb = row_in_variant(
        "web",
        "/work/other",
        "testdb",
        Relation::Joined,
        InstanceState::Ready,
    );
    let mut tabs = Tabs::new();
    tabs.sync(&view("/work/wt", &["web"], vec![in_testdb.clone()], vec![]));

    assert!(
        !tabs.tabs().iter().any(|t| t.id == TabId::Here(svc("web"))),
        "{:?}",
        names(&tabs)
    );
    assert!(
        tabs.tabs()
            .iter()
            .any(|t| t.id == TabId::Instance(id_of(&in_testdb)))
    );
}

#[test]
fn an_ended_run_opens_no_slot_and_fills_none_for_an_instance_that_is_not_held() {
    let main = main_web(Relation::ViewOnly);
    let ended = run_with(RunState::Ended, &main);
    let mut tabs = Tabs::new();
    tabs.sync(&view(WT, &["web"], vec![main.clone()], vec![ended.clone()]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    assert!(
        matches!(tabs.tabs()[1].id, TabId::Instance(_)),
        "no slot on open"
    );

    let mut later = Tabs::new();
    later.sync(&view(WT, &["web"], vec![], vec![]));
    later.sync(&view(WT, &["web"], vec![main], vec![ended]));
    assert_eq!(names(&later), ["Home", "web@main"]);
    assert!(
        matches!(later.tabs()[1].id, TabId::Instance(_)),
        "no slot mid-view"
    );
}

#[test]
fn a_run_that_ends_between_two_polls_still_fills_its_slot() -> TestResult {
    let main = main_web(Relation::Joined);
    let mut tabs = Tabs::new();
    let planned = run(WT, &["web"], RunState::Running, vec![plan("web")]);
    tabs.sync(&view(WT, &["web"], vec![], vec![planned]));
    assert_eq!(names(&tabs), ["Home", "web"]);
    let ended = run_with(RunState::Ended, &main);
    tabs.sync(&view(WT, &["web"], vec![main.clone()], vec![ended]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    assert_eq!(tab(&tabs, "web@main")?.instance, Some(id_of(&main)));
    assert!(is_slot(&tabs.tabs()[1], "web"));
    Ok(())
}

#[test]
fn a_gone_foreign_instance_stays_grey_unless_a_running_run_refills_the_slot() -> TestResult {
    let mut tabs = Tabs::new();
    tabs.sync(&view(
        WT,
        &["web"],
        vec![main_web(Relation::Joined)],
        vec![],
    ));
    tabs.sync(&view(WT, &["web"], vec![], vec![]));
    assert!(tab(&tabs, "web@main")?.gone);
    let other = ready("web", "/work/feat", Relation::Joined);
    let ended = run_with(RunState::Ended, &other);
    tabs.sync(&view(WT, &["web"], vec![other.clone()], vec![ended]));
    assert_eq!(index(&tabs, "web@main")?, 1);
    assert!(tab(&tabs, "web@main")?.gone, "an ended run does not refill");
    let running = run_with(RunState::Running, &other);
    tabs.sync(&view(WT, &["web"], vec![other.clone()], vec![running]));
    assert_eq!(names(&tabs), ["Home", "web@feat", "web@main"]);
    assert_eq!(tab(&tabs, "web@feat")?.instance, Some(id_of(&other)));
    assert!(is_slot(&tabs.tabs()[1], "web"));
    assert!(tab(&tabs, "web@main")?.gone);
    assert!(matches!(tabs.tabs()[2].id, TabId::Instance(_)));
    Ok(())
}

#[test]
fn output_seen_on_the_selected_tab_does_not_mark_it_unread_after_switching_away() -> TestResult {
    let mut tabs = Tabs::new();
    let v = crash_view(InstanceState::Ready);
    tabs.sync(&v);
    let ids: Vec<_> = v.worktrees[0].instances.iter().map(id_of).collect();
    let ends = |n: u64| {
        [(ids[0].clone(), n), (ids[1].clone(), n)]
            .into_iter()
            .collect()
    };
    tabs.note_log_ends(&ends(10));
    assert!(tabs.select(1));
    tabs.note_log_ends(&ends(10));
    assert!(tabs.select(0));
    tabs.note_log_ends(&ends(20));
    assert!(
        !tab(&tabs, "api")?.unread,
        "the output was shown while the tab was selected"
    );
    assert!(tab(&tabs, "web")?.unread, "web was left unseen and changed");
    tabs.note_log_ends(&ends(30));
    assert!(tab(&tabs, "api")?.unread, "later output is unread");
    Ok(())
}

fn polled(tabs: &mut Tabs, rows: &[InstanceRow], runs: &[RunRow]) {
    tabs.sync(&view(WT, &["web"], rows.to_vec(), runs.to_vec()));
}

#[test]
fn a_newer_planned_run_does_not_fall_through_to_an_older_ended_one() -> TestResult {
    let main = main_web(Relation::ViewOnly);
    let old = run_with(RunState::Ended, &main);
    let new = run(WT, &["web"], RunState::Running, vec![plan("web")]);
    let mut tabs = Tabs::new();
    for _ in 0..3 {
        polled(
            &mut tabs,
            std::slice::from_ref(&main),
            &[old.clone(), new.clone()],
        );
        assert_eq!(
            tab(&tabs, "web")?.instance,
            None,
            "the slot waits for its own run"
        );
        assert!(is_slot(&tabs.tabs()[1], "web"));
    }
    Ok(())
}

#[test]
fn of_two_running_runs_only_the_newest_counts() -> TestResult {
    let main = main_web(Relation::ViewOnly);
    let old = run_with(RunState::Running, &main);
    let new = run(WT, &["web"], RunState::Running, vec![plan("web")]);
    let mut tabs = Tabs::new();
    for _ in 0..3 {
        polled(
            &mut tabs,
            std::slice::from_ref(&main),
            &[old.clone(), new.clone()],
        );
        assert_eq!(tab(&tabs, "web")?.instance, None);
    }
    let committed_now = run_with(RunState::Running, &main);
    polled(
        &mut tabs,
        std::slice::from_ref(&main),
        &[old, committed_now],
    );
    assert_eq!(tab(&tabs, "web@main")?.instance, Some(id_of(&main)));
    Ok(())
}

#[test]
fn a_run_with_no_step_yet_is_the_newest_run_too() -> TestResult {
    let main = main_web(Relation::ViewOnly);
    let old = run_with(RunState::Ended, &main);
    let fresh = run(WT, &["web"], RunState::Running, vec![]);
    let mut tabs = Tabs::new();
    for _ in 0..2 {
        polled(
            &mut tabs,
            std::slice::from_ref(&main),
            &[old.clone(), fresh.clone()],
        );
        assert_eq!(tab(&tabs, "web")?.instance, None);
    }
    Ok(())
}

#[test]
fn a_slot_filled_with_a_second_instance_of_this_checkout_has_its_own_name() {
    let second = row_at("web", WT, 1, Relation::Started, InstanceState::Ready);
    let run = run_with(RunState::Running, &second);
    let mut tabs = Tabs::new();
    tabs.sync(&view(WT, &["web"], vec![second.clone()], vec![run]));
    assert_eq!(names(&tabs), ["Home", "web#1"]);
    assert!(is_slot(&tabs.tabs()[1], "web"));
    let zero = ready("web", WT, Relation::Started);
    tabs.sync(&view(WT, &["web"], vec![second, zero], vec![]));
    assert_eq!(names(&tabs), ["Home", "web", "web#1"]);
}

#[test]
fn a_merge_into_the_selected_slot_carries_no_marks() -> TestResult {
    let main = main_web(Relation::Joined);
    let ends = |n: u64| [(id_of(&main), n)].into_iter().collect();
    let planned = run(WT, &["web"], RunState::Running, vec![plan("web")]);
    let mut tabs = Tabs::new();
    tabs.sync(&view(WT, &["web"], vec![], vec![planned.clone()]));
    tabs.sync(&view(WT, &["web"], vec![main.clone()], vec![planned]));
    assert_eq!(names(&tabs), ["Home", "web", "web@main"]);
    tabs.note_log_ends(&ends(1));
    tabs.note_log_ends(&ends(2));
    assert!(tab(&tabs, "web@main")?.unread);
    assert!(tabs.select(1));
    let run = run_with(RunState::Running, &main);
    tabs.sync(&view(WT, &["web"], vec![main], vec![run]));
    assert_eq!(names(&tabs), ["Home", "web@main"]);
    let slot = tab(&tabs, "web@main")?;
    assert!(
        !slot.unread && !slot.crash_unseen,
        "the slot is selected: {slot:?}"
    );
    Ok(())
}

mod random_views {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeSet;
    use timeshare_app::usecases::project_view::RunRow;
    use timeshare_domain::ids::InstanceKey;

    const SERVICES: [&str; 3] = ["api", "web", "db"];
    const CHECKOUTS: [&str; 3] = [HERE, WT, "/work/feat"];
    const STATES: [InstanceState; 3] = [
        InstanceState::Starting,
        InstanceState::Ready,
        InstanceState::Crashed,
    ];
    const RELATIONS: [Relation; 3] = [Relation::Started, Relation::Joined, Relation::ViewOnly];

    /// One slot of the grid is (service, checkout, ordinal) and may be present.
    type Cell = Option<(u8, u8)>;

    #[derive(Clone, Debug)]
    struct Step {
        enabled: Vec<bool>,
        cells: Vec<Cell>,
        runs: Vec<Option<(u8, u8, u8)>>,
        select: Option<usize>,
    }

    fn step() -> impl Strategy<Value = Step> {
        (
            prop::collection::vec(any::<bool>(), 3),
            prop::collection::vec(prop::option::of((0u8..3, 0u8..3)), 18),
            prop::collection::vec(prop::option::of((0u8..3, 0u8..3, 0u8..18)), 3),
            prop::option::of(0usize..12),
        )
            .prop_map(|(enabled, cells, runs, select)| Step {
                enabled,
                cells,
                runs,
                select,
            })
    }

    fn rows_of(step: &Step) -> Vec<InstanceRow> {
        let mut rows = Vec::new();
        for (n, cell) in step.cells.iter().enumerate() {
            let Some((state, relation)) = cell else {
                continue;
            };
            let (service, checkout, ordinal) = (n / 6, (n / 2) % 3, n % 2);
            rows.push(row_at(
                SERVICES[service],
                CHECKOUTS[checkout],
                u16::try_from(ordinal).unwrap_or(0),
                RELATIONS[usize::from(*relation)],
                STATES[usize::from(*state)],
            ));
        }
        rows
    }

    fn grid_id(n: usize) -> InstanceId {
        let key = InstanceKey::new(
            timeshare_domain::ids::ProjectId(PROJECT.into()),
            svc(SERVICES[n / 6]),
            std::path::PathBuf::from(CHECKOUTS[(n / 2) % 3]),
            u16::try_from(n % 2).unwrap_or(0),
        );
        key.id()
    }

    fn runs_of(step: &Step, here: &str) -> Vec<RunRow> {
        let mut runs = Vec::new();
        for (n, r) in step.runs.iter().enumerate() {
            let Some((state, kind, target)) = r else {
                continue;
            };
            let state = [RunState::Running, RunState::Ended, RunState::Dead][usize::from(*state)];
            let mut history = vec![plan(SERVICES[n])];
            if *kind > 0 {
                history.push(committed(SERVICES[n], &grid_id(usize::from(*target))));
            }
            runs.push(run(here, &[SERVICES[n]], state, history));
        }
        runs
    }

    fn check(tabs: &Tabs, step: &Step, here: &str, before: &TabId) -> Result<(), TestCaseError> {
        let list = tabs.tabs();
        prop_assert_eq!(&list[0].id, &TabId::Home);
        let ids: Vec<&InstanceId> = list.iter().filter_map(|t| t.instance.as_ref()).collect();
        let unique: BTreeSet<&&InstanceId> = ids.iter().collect();
        prop_assert_eq!(
            unique.len(),
            ids.len(),
            "an instance has two tabs: {:?}",
            list
        );
        let split = tabs.split();
        prop_assert!(split >= 1 && split <= list.len());
        for (i, t) in list.iter().enumerate() {
            if matches!(t.id, TabId::Here(_)) {
                prop_assert!(i >= 1 && i < split, "slot after the split: {list:?}");
            }
        }
        let ids_set: BTreeSet<&TabId> = list.iter().map(|t| &t.id).collect();
        prop_assert_eq!(ids_set.len(), list.len(), "two tabs with one id");
        let name_set: BTreeSet<&str> = list.iter().map(|t| t.name.as_str()).collect();
        prop_assert_eq!(
            name_set.len(),
            list.len(),
            "two tabs with one name: {:?}",
            list
        );
        for (n, cell) in step.cells.iter().enumerate() {
            if cell.is_none() {
                continue;
            }
            let id = grid_id(n);
            prop_assert!(ids.contains(&&id), "a live instance has no tab: {list:?}");
            let service = SERVICES[n / 6];
            let here_zero = CHECKOUTS[(n / 2) % 3] == here && n % 2 == 0;
            if here_zero && step.enabled[n / 6] {
                let slot = list.iter().find(|t| t.id == TabId::Here(svc(service)));
                prop_assert_eq!(slot.and_then(|t| t.instance.clone()), Some(id));
            }
        }
        let after = &list[tabs.selected()].id;
        if after != before {
            let merged = matches!(before, TabId::Instance(x)
                if !list.iter().any(|t| t.id == *before)
                    && list.iter().any(|t| t.instance.as_ref() == Some(x)));
            prop_assert!(
                merged,
                "selection moved from {before:?} to {after:?}: {list:?}"
            );
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn tabs_keep_their_rules_over_random_views(
            steps in prop::collection::vec(step(), 1..24),
            at_worktree in any::<bool>(),
        ) {
            let here = if at_worktree { WT } else { HERE };
            let mut tabs = Tabs::new();
            for step in steps {
                let before = tabs.tabs()[tabs.selected()].id.clone();
                let services: Vec<&str> = SERVICES
                    .iter()
                    .zip(&step.enabled)
                    .filter(|(_, on)| **on)
                    .map(|(s, _)| *s)
                    .collect();
                tabs.sync(&view(here, &services, rows_of(&step), runs_of(&step, here)));
                check(&tabs, &step, here, &before)?;
                if let Some(i) = step.select {
                    tabs.select(i);
                }
            }
        }
    }
}

#[test]
fn a_filled_slot_does_not_change_when_a_run_commits_another_instance() {
    let mut tabs = Tabs::new();
    let main = main_web(Relation::Joined);
    tabs.sync(&view(WT, &["web"], vec![main.clone()], vec![]));
    let other = ready("web", "/work/feat", Relation::Joined);
    let running = run_with(RunState::Running, &other);
    tabs.sync(&view(
        WT,
        &["web"],
        vec![main.clone(), other],
        vec![running],
    ));
    assert_eq!(names(&tabs), ["Home", "web@main", "web@feat"]);
    assert_eq!(tabs.tabs()[1].instance, Some(id_of(&main)));
    assert!(is_slot(&tabs.tabs()[1], "web"));
}
