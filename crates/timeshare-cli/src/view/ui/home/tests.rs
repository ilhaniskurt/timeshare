use super::super::support::*;
use crate::view::fixtures::*;
use crate::view::model::Msg;
use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier};
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_app::usecases::project_view::{ProjectView, Relation, RunState};
use timeshare_domain::dev_run::{DevRunEnd, DevRunStep};
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::{Blocker, Hold, InstanceState, StopReason};
use timeshare_domain::resolution::Mode as ResolveMode;
use timeshare_domain::session::{Activity, HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

/// A row of a box without its right border.
fn inner(row: &str) -> &str {
    row.trim_end_matches('│').trim_end()
}

/// The first row below the tab bar that holds `needle`.
fn body_row(shot: &Shot, needle: &str) -> TestResult<u16> {
    shot.find_all(needle)
        .into_iter()
        .map(|(_, y)| y)
        .find(|y| *y >= 2)
        .ok_or_else(|| format!("`{needle}` is not drawn in the body:\n{}", shot.text()).into())
}

/// The rows of `shot` that hold each of `texts`, in order of `texts`.
fn in_order(shot: &Shot, texts: &[&str]) -> TestResult {
    let mut last = 0;
    for text in texts {
        let y = body_row(shot, text)?;
        assert!(y >= last, "`{text}` is out of order:\n{}", shot.text());
        last = y;
    }
    Ok(())
}

#[test]
fn home_groups_by_worktree_wide() -> TestResult {
    let model = model_of(spec_view(), (124, 32));
    let shot = render(&model, 124, 32)?;
    in_order(
        &shot,
        &[
            "app",
            "main",
            "1 ◆ api",
            "2 ◇ web",
            "human",
            "agent",
            "fix-auth",
            "nothing",
        ],
    )?;
    let main = shot.row(body_row(&shot, "main ·")?);
    assert!(main.contains("primary checkout · you are here"), "{main}");
    let api = shot.row(body_row(&shot, "1 ◆ api")?);
    for text in ["ready", "https://localhost:7078", "you  ", "you, s-cb87"] {
        assert!(api.contains(text), "{text} in {api}");
    }
    assert!(!api.contains("held by") && !api.contains(" by "), "{api}");
    let web = shot.row(body_row(&shot, "2 ◇ web")?);
    for text in ["ready", "s-cb87  ", "http://localhost:5173", "s-cb87, you"] {
        assert!(web.contains(text), "{text} in {web}");
    }
    let human = shot.row(body_row(&shot, "human")?);
    assert!(
        human.contains("here") && human.contains("11h 58m") && !human.contains("left"),
        "{human}"
    );
    let agent = shot.row(body_row(&shot, "agent")?);
    assert!(
        agent.contains("active") && agent.contains("hold 22m") && !agent.contains("left"),
        "{agent}"
    );
    let fix = shot.row(body_row(&shot, "fix-auth")?);
    assert!(
        fix.contains(".worktrees/fix-auth") && !fix.contains("/work/app/.worktrees"),
        "{fix}"
    );
    assert!(!fix.contains("you are here"));
    let last = shot.row(body_row(&shot, "nothing")?);
    assert!(
        last.contains("s-44ae") && last.contains("agent") && last.contains("active"),
        "{last}"
    );
    Ok(())
}

#[test]
fn home_groups_by_worktree_narrow() -> TestResult {
    let model = model_of(spec_view(), (80, 24));
    let shot = render(&model, 80, 24)?;
    in_order(
        &shot,
        &[
            "app",
            "main",
            "1 ◆ api",
            "2 ◇ web",
            "human",
            "fix-auth",
            "nothing",
        ],
    )?;
    let api = shot.row(body_row(&shot, "1 ◆ api")?);
    assert!(api.contains("you") && api.contains("you, s-cb87"), "{api}");
    assert!(
        !shot.has("https://") && !shot.has("url"),
        "no url below 110 columns\n{}",
        shot.text()
    );
    assert!(
        shot.has("agent · active"),
        "the activity joins the kind\n{}",
        shot.text()
    );
    for row in shot.rows() {
        assert!(row.chars().count() <= 80);
    }
    Ok(())
}

#[test]
fn the_header_has_the_project_in_bold_and_the_path_dim() -> TestResult {
    let model = model_of(spec_view(), (124, 32));
    let shot = render(&model, 124, 32)?;
    let name = shot.style_of("app")?;
    assert!(name.add_modifier.contains(Modifier::BOLD));
    assert!(
        shot.style_of("/work/app")?
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert!(
        shot.style_of("fix-auth")?
            .add_modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(shot.style_of("you@pts/3")?.fg, Some(Color::Blue));
    assert_eq!(
        shot.style_of("you,")?.fg,
        Some(Color::Blue),
        "the caller in a held-by list"
    );
    Ok(())
}

#[test]
fn a_variant_instance_is_a_row_of_its_own_that_names_the_variant() -> TestResult {
    let mut v = spec_view();
    let default = v.worktrees[0].instances[1].instance.key.service.clone();
    let mut in_testdb = row_in_variant(
        &default.0,
        &v.worktrees[0].root.to_string_lossy(),
        "testdb",
        Relation::ViewOnly,
        InstanceState::Ready,
    );
    in_testdb.instance.url = "http://localhost:5999".into();
    v.worktrees[0].instances.push(in_testdb);
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let row = shot.row(body_row(&shot, "http://localhost:5999")?);
    assert!(row.contains(&format!("{} (testdb)", default.0)), "{row}");
    // The tab and the row; the default instance of the service shows no variant.
    assert_eq!(shot.find_all("(testdb)").len(), 2, "{}", shot.text());
    Ok(())
}

#[test]
fn a_held_instance_says_waiting_and_one_without_a_dependency_says_so() -> TestResult {
    let mut v = spec_view();
    let held = &mut v.worktrees[0].instances[0];
    held.instance.state = InstanceState::Starting;
    held.instance.url = "http://localhost:5801".into();
    held.instance.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: held.instance.generation.clone(),
            service: svc("api"),
        }],
        until: Timestamp(9),
    });
    let lonely = &mut v.worktrees[0].instances[1];
    lonely.instance.url = "http://localhost:5802".into();
    lonely.instance.missing_deps = vec![svc("db")];
    let lonely_name = lonely.instance.key.service.0.clone();
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let row = shot.row(body_row(&shot, "http://localhost:5801")?);
    assert!(
        row.contains("waiting") && !row.contains("starting"),
        "{row}"
    );
    let row = shot.row(body_row(&shot, "http://localhost:5802")?);
    assert!(
        row.contains(&format!("{lonely_name} (without db)")),
        "{row}"
    );
    Ok(())
}

#[test]
fn a_stale_hold_of_a_stopping_instance_shows_plain_stopping() -> TestResult {
    let mut v = spec_view();
    let row = &mut v.worktrees[0].instances[0];
    row.instance.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    row.instance.url = "http://localhost:5801".into();
    row.instance.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: row.instance.generation.clone(),
            service: svc("api"),
        }],
        until: Timestamp(9),
    });
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let row = shot.row(body_row(&shot, "http://localhost:5801")?);
    assert!(
        row.contains("stopping") && !row.contains("waiting"),
        "{row}"
    );
    Ok(())
}

#[test]
fn the_mark_of_a_row_has_the_color_of_the_state() -> TestResult {
    let mut v = spec_view();
    v.worktrees[0].instances[1].instance.state = InstanceState::Starting;
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let (x, y) = shot.find("◇").ok_or("no mark")?;
    assert_eq!(shot.style_at(x, y).fg, Some(Color::Yellow));
    let (x, y) = shot.find("starting").ok_or("no state")?;
    assert_eq!(shot.style_at(x, y).fg, Some(Color::Yellow));
    Ok(())
}

#[test]
fn a_session_that_holds_services_of_another_checkout_says_so() -> TestResult {
    let mut v = spec_view();
    v.worktrees[1].sessions[0].holds = vec![svc("api"), svc("web")];
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let row = shot.row(body_row(&shot, "s-44ae")?);
    assert!(row.contains("api, web"), "{row}");
    assert!(!row.contains("nothing"));
    // The sessions of the primary checkout hold their own: nothing is listed.
    let own = shot.row(body_row(&shot, "hold 22m")?);
    assert!(
        inner(&own).ends_with("hold 22m") && !own.contains("nothing"),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn idle_and_parked_sessions_say_how_long() -> TestResult {
    let mut v = spec_view();
    v.worktrees[0].sessions[1].activity = Activity::Idle { since: at(0) };
    let mut model = model_of(v.clone(), (124, 32));
    model.update(Msg::Tick(at(12 * 60_000)));
    let shot = render(&model, 124, 32)?;
    assert!(
        shot.row(body_row(&shot, "idle 12m")?).contains("s-cb87"),
        "{}",
        shot.text()
    );
    v.worktrees[0].sessions[1].liveness = Liveness::Parked;
    v.worktrees[0].sessions[1].time_left = None;
    model.update(Msg::View(Ok(snapshot(v))));
    let shot = render(&model, 124, 32)?;
    assert!(
        shot.row(body_row(&shot, "parked")?).contains("s-cb87"),
        "{}",
        shot.text()
    );
    Ok(())
}

fn profiles() -> Vec<ProfileView> {
    vec![
        ProfileView {
            name: "default".into(),
            services: vec![svc("api"), svc("web")],
            mode: ResolveMode::Auto,
        },
        ProfileView {
            name: "web-only".into(),
            services: vec![svc("web")],
            mode: ResolveMode::Here,
        },
    ]
}

#[test]
fn empty_home_lists_profiles_and_u() -> TestResult {
    let mut v = view(HERE, &["api", "web"], [], Vec::new());
    v.profiles = profiles();
    let model = model_of(v, (100, 24));
    let shot = render(&model, 100, 24)?;
    in_order(&shot, &["profiles", "default", "web-only", "press u"])?;
    assert!(shot.row(body_row(&shot, "default")?).contains("api, web"));
    assert!(!shot.has("loading"));
    Ok(())
}

#[test]
fn home_with_something_running_does_not_list_the_profiles() -> TestResult {
    let mut v = spec_view();
    v.profiles = profiles();
    let model = model_of(v, (100, 40));
    let shot = render(&model, 100, 40)?;
    assert!(!shot.has("profiles"), "{}", shot.text());
    Ok(())
}

#[test]
fn home_shows_config_error() -> TestResult {
    let mut model = Model::new((100, 24), at(0));
    model.update(Msg::View(Err(AppError::Config(ConfigError::message(
        "bad toml".into(),
    )))));
    let shot = render(&model, 100, 24)?;
    assert!(
        shot.has("config error") || shot.has("bad toml"),
        "{}",
        shot.text()
    );
    assert!(shot.has("could not read the state"));
    assert!(!shot.has("loading…"), "{}", shot.text());
    assert_eq!(shot.style_of("could not read")?.fg, Some(Color::Yellow));
    Ok(())
}

use crate::view::model::Model;

#[test]
fn launches_that_run_or_failed_come_after_the_header_and_before_the_worktrees() -> TestResult {
    let mut v = spec_view();
    v.runs = vec![
        failed_run(&["web"]),
        run(HERE, &["api", "web"], RunState::Running, vec![plan("api")]),
    ];
    v.runs[0].record.end = Some((at(1), unresolved_end("web", 0)));
    let model = model_of(v, (124, 40));
    let shot = render(&model, 124, 40)?;
    in_order(
        &shot,
        &[
            "launches",
            "running",
            "failed",
            "running instances differ",
            "timeshare up web --shared",
            "main",
        ],
    )?;
    assert_eq!(shot.style_of("failed")?.fg, Some(Color::Red));
    assert_eq!(shot.style_of("running")?.fg, Some(Color::Yellow));
    Ok(())
}

#[test]
fn a_running_launch_says_where_each_service_is() -> TestResult {
    let mut v = spec_view();
    let api = id_of(&v.worktrees[0].instances[0]);
    v.runs = vec![run(
        HERE,
        &["api", "web", "db", "cache"],
        RunState::Running,
        vec![plan("web"), committed("db", &api), ready_step("api", &api)],
    )];
    let model = model_of(v, (124, 40));
    let shot = render(&model, 124, 40)?;
    let row = shot.row(body_row(&shot, "running")?);
    for words in ["api ready", "web planned", "db starting", "cache queued"] {
        assert!(row.contains(words), "{words} in {row}");
    }
    Ok(())
}

#[test]
fn a_held_service_of_a_launch_says_waiting_after_it_was_committed() -> TestResult {
    let mut v = spec_view();
    let api = id_of(&v.worktrees[0].instances[0]);
    let waiting = timeshare_domain::dev_run::DevRunLine {
        service: svc("db"),
        step: DevRunStep::Waiting {
            waits_for: vec![svc("api")],
        },
    };
    v.runs = vec![run(
        HERE,
        &["api", "db"],
        RunState::Running,
        vec![plan("db"), committed("db", &api), waiting],
    )];
    let model = model_of(v, (124, 40));
    let shot = render(&model, 124, 40)?;
    let row = shot.row(body_row(&shot, "running")?);
    assert!(row.contains("db waiting"), "{row}");
    assert!(
        !row.contains("db planned") && !row.contains("db starting"),
        "{row}"
    );
    Ok(())
}

fn ready_step(service: &str, id: &InstanceId) -> timeshare_domain::dev_run::DevRunLine {
    timeshare_domain::dev_run::DevRunLine {
        service: svc(service),
        step: DevRunStep::Ready {
            instance: id.clone(),
            outcome: timeshare_domain::instance::ReadinessOutcome::Answered,
            after_ms: 5,
        },
    }
}

#[test]
fn a_succeeded_or_cancelled_run_is_not_listed() -> TestResult {
    let mut v = spec_view();
    let mut done = run(HERE, &["api"], RunState::Ended, vec![plan("api")]);
    done.record.end = Some((at(1), DevRunEnd::Succeeded));
    v.runs = vec![done];
    let model = model_of(v, (124, 40));
    assert!(!render(&model, 124, 40)?.has("launches"));
    Ok(())
}

#[test]
fn warnings_and_events_come_last() -> TestResult {
    let mut v = spec_view();
    v.warnings = vec!["port 7078 is used by another program".into()];
    v.events = vec![event(EventKind::Crashed { code: Some(1) }, "web", 0)];
    let mut model = model_of(v, (124, 40));
    model.update(Msg::Tick(Timestamp(3 * 60_000)));
    let shot = render(&model, 124, 40)?;
    in_order(
        &shot,
        &[
            "nothing",
            "warnings",
            "port 7078",
            "recent events",
            "crashed, exit 1",
        ],
    )?;
    let row = shot.row(body_row(&shot, "crashed, exit 1")?);
    assert!(row.contains("3m ago") && row.contains("web"), "{row}");
    assert!(!shot.has("UTC"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_lingering_event_says_when_the_instance_stops() -> TestResult {
    let mut v = spec_view();
    let until = |ms| EventKind::Lingering {
        until: Timestamp(ms),
    };
    v.events = vec![
        event(until(10 * 60_000), "web", 0),
        event(until(60_000), "api", 0),
    ];
    let mut model = model_of(v, (124, 40));
    model.update(Msg::Tick(Timestamp(7 * 60_000)));
    let shot = render(&model, 124, 40)?;
    let future = shot.row(body_row(&shot, "no holders; stops in")?);
    assert!(future.contains("no holders; stops in 3m"), "{future}");
    let rows = shot.rows();
    let past = rows
        .iter()
        .find(|r| r.contains("no holders") && !r.contains("stops in"))
        .ok_or("no row of a lingering event that is over")?;
    assert!(past.contains("api"), "{past}");
    Ok(())
}
#[test]
fn home_scrolls_when_higher_than_the_screen() -> TestResult {
    let mut v = spec_view();
    v.warnings = (0..30).map(|i| format!("warning number {i}")).collect();
    let mut model = model_of(v, (80, 12));
    let top = render(&model, 80, 12)?;
    assert!(
        top.has("app") && !top.has("warning number 29"),
        "{}",
        top.text()
    );
    for _ in 0..3 {
        press(&mut model, KeyCode::Down);
    }
    let moved = render(&model, 80, 12)?;
    assert!(moved.row(0).contains("0 Home"), "the tab bar stays");
    assert!(moved.row(2) != top.row(2), "{}", moved.text());
    press(&mut model, KeyCode::End);
    let end = render(&model, 80, 12)?;
    assert!(end.has("warning number 29"), "{}", end.text());
    assert_eq!(
        model.home_scroll(),
        crate::view::ui::home::max_scroll(&model)
    );
    // Past the end, one key up already moves.
    for _ in 0..5 {
        press(&mut model, KeyCode::Down);
    }
    assert_eq!(
        model.home_scroll(),
        crate::view::ui::home::max_scroll(&model)
    );
    press(&mut model, KeyCode::Up);
    let up = render(&model, 80, 12)?;
    assert_ne!(up.row(9), end.row(9), "{}", up.text());
    press(&mut model, KeyCode::Home);
    let back = render(&model, 80, 12)?;
    assert_eq!(back.rows(), top.rows());
    Ok(())
}

#[test]
fn page_keys_and_the_wheel_scroll_home_too() -> TestResult {
    let mut v = spec_view();
    v.warnings = (0..30).map(|i| format!("warning number {i}")).collect();
    let mut model = model_of(v, (80, 12));
    let top = render(&model, 80, 12)?;
    press(&mut model, KeyCode::PageDown);
    let page = render(&model, 80, 12)?;
    assert_ne!(page.rows(), top.rows());
    model.update(Msg::Mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollUp,
        column: 1,
        row: 5,
        modifiers: crossterm::event::KeyModifiers::NONE,
    }));
    let wheel = render(&model, 80, 12)?;
    assert_ne!(wheel.rows(), page.rows());
    Ok(())
}

#[test]
fn a_home_that_fits_does_not_scroll() -> TestResult {
    let mut model = model_of(spec_view(), (124, 40));
    let before = render(&model, 124, 40)?;
    press(&mut model, KeyCode::Down);
    press(&mut model, KeyCode::PageDown);
    assert_eq!(render(&model, 124, 40)?.rows(), before.rows());
    Ok(())
}

#[test]
fn a_view_with_a_second_instance_shows_its_ordinal() -> TestResult {
    let v: ProjectView = view(
        HERE,
        &["web"],
        [
            ready("web", HERE, Relation::Started),
            row_at("web", HERE, 1, Relation::ViewOnly, InstanceState::Ready),
        ],
        Vec::new(),
    );
    let model = model_of(v, (124, 24));
    let shot = render(&model, 124, 24)?;
    assert!(shot.has("web#1"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_worktree_header_has_the_branch_or_detached_and_the_path() -> TestResult {
    let mut v = spec_view();
    v.worktrees[1].branch = None;
    v.worktrees[1].root = std::path::PathBuf::from("/elsewhere/checkout");
    v.worktrees[1].is_here = true;
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let row = shot.row(body_row(&shot, "detached")?);
    assert!(row.contains("/elsewhere/checkout · you are here"), "{row}");
    assert!(
        shot.style_of("detached")?
            .add_modifier
            .contains(Modifier::BOLD)
    );
    Ok(())
}

#[test]
fn an_event_of_another_checkout_names_it_and_the_kinds_have_words() -> TestResult {
    let feat = ready("web", "/work/app/.worktrees/feat-map", Relation::ViewOnly);
    let mut v = view(HERE, &["web"], [feat.clone()], Vec::new());
    let kinds = [
        (EventKind::Started, "started"),
        (
            EventKind::Restarted {
                note: Some("new DTO".into()),
            },
            "restarted by a session (\"new DTO\")",
        ),
        (
            EventKind::Stopped {
                reason: StopReason::LingerEnded,
            },
            "stopped (linger ended)",
        ),
        (EventKind::HolderJoined, "a session joined"),
        (EventKind::Crashed { code: None }, "crashed"),
    ];
    v.events = kinds
        .iter()
        .map(|(kind, _)| {
            let mut e = event(kind.clone(), "web", 0);
            e.instance = id_of(&feat);
            e
        })
        .collect();
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    for (_, words) in kinds {
        assert!(shot.has(words), "{words}\n{}", shot.text());
    }
    let row = shot.row(body_row(&shot, "@feat-map")?);
    assert!(
        row.contains("web") && row.contains("started"),
        "{}",
        shot.text()
    );
    assert!(!shot.has("web@feat-map") || shot.row(0).contains("web@feat-map"));
    let (x, y) = shot
        .find_all("@feat-map")
        .into_iter()
        .find(|(_, y)| *y >= 2)
        .ok_or("no suffix")?;
    assert!(
        shot.style_at(x, y).add_modifier.contains(Modifier::DIM),
        "the checkout is a dim suffix\n{}",
        shot.text()
    );
    let started = shot.row(y);
    assert!(
        started.find("started") < started.find("@feat-map"),
        "the suffix follows the message: {started}"
    );
    Ok(())
}

#[test]
fn a_run_whose_starter_died_is_red() -> TestResult {
    let mut v = spec_view();
    v.runs = vec![run(HERE, &["api"], RunState::Dead, vec![plan("api")])];
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    assert_eq!(
        shot.style_of("lost starter")?.fg,
        Some(Color::Red),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn the_state_column_keeps_its_width_when_a_state_changes() -> TestResult {
    let mut v = spec_view();
    let ready_model = model_of(v.clone(), (124, 32));
    let ready = render(&ready_model, 124, 32)?;
    v.worktrees[0].instances[0].instance.state = InstanceState::Starting;
    let starting_model = model_of(v, (124, 32));
    let starting = render(&starting_model, 124, 32)?;
    let url = ready.find("https://localhost:7078");
    assert!(url.is_some(), "{}", ready.text());
    assert_eq!(url, starting.find("https://localhost:7078"));
    Ok(())
}

#[test]
fn a_session_hides_a_service_only_when_an_instance_of_this_checkout_lists_it() -> TestResult {
    let feat = "/work/app/.worktrees/fix-auth";
    // `api` runs in both checkouts. The session s-44ae works in fix-auth and holds the
    // api of the primary checkout; the api of fix-auth is held by another session.
    let mut mine = ready("api", HERE, Relation::Joined);
    mine.holders = vec![holder("s-44ae", HolderKind::Agent, Liveness::Live, false)];
    let mut theirs = ready("api", feat, Relation::ViewOnly);
    theirs.holders = vec![holder("s-99zz", HolderKind::Agent, Liveness::Live, false)];
    let mut v = view(HERE, &["api"], [mine, theirs], Vec::new());
    let session = session_row(
        "s-44ae",
        HolderKind::Agent,
        Activity::Active { since: at(0) },
        None,
        &["api"],
    );
    let in_feat = v
        .worktrees
        .iter_mut()
        .find(|w| w.root.ends_with("fix-auth"))
        .ok_or("no fix-auth")?;
    in_feat.sessions = vec![session.clone()];
    let model = model_of(v.clone(), (124, 32));
    let shot = render(&model, 124, 32)?;
    assert!(
        shot.row(body_row(&shot, "active")?).contains("api"),
        "{}",
        shot.text()
    );

    // The same session in the checkout whose instance it holds: nothing to say.
    v.worktrees.iter_mut().for_each(|w| w.sessions.clear());
    v.worktrees[0].sessions = vec![session];
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    assert!(
        !shot.row(body_row(&shot, "active")?).contains("api"),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn an_event_of_a_gone_instance_keeps_its_checkout_only_when_a_tab_knows_it() -> TestResult {
    let feat = ready("web", "/work/app/.worktrees/feat-map", Relation::ViewOnly);
    let mut with = view(HERE, &["web"], [feat.clone()], Vec::new());
    let mut e = event(EventKind::Started, "web", 0);
    e.instance = id_of(&feat);
    with.events = vec![e.clone()];
    let mut model = model_of(with, (124, 32));
    let mut without = view(HERE, &["web"], [], Vec::new());
    without.events = vec![e];
    model.update(Msg::View(Ok(snapshot(without.clone()))));
    let shot = render(&model, 124, 32)?;
    let row = shot.row(body_row(&shot, "@feat-map")?);
    assert!(
        row.contains("web") && row.contains("started"),
        "a tab knows it\n{}",
        shot.text()
    );
    // No tab knows an instance that was never seen: no guess.
    let fresh = model_of(without, (124, 32));
    let shot = render(&fresh, 124, 32)?;
    let row = shot.row(body_row(&shot, "started")?);
    assert!(row.contains("web") && !shot.has("@feat"), "{}", shot.text());
    Ok(())
}

#[test]
fn columns_are_padded_by_display_cells() -> TestResult {
    let wide = "漢字";
    let mut v = view(
        HERE,
        &["api", wide],
        [
            ready("api", HERE, Relation::Started),
            ready(wide, HERE, Relation::Started),
        ],
        Vec::new(),
    );
    v.name = "app".into();
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    let columns: Vec<u16> = shot.find_all("ready").into_iter().map(|(x, _)| x).collect();
    assert_eq!(columns.len(), 2, "{}", shot.text());
    assert_eq!(columns[0], columns[1], "{}", shot.text());
    Ok(())
}

#[test]
fn clipped_lines_end_with_an_ellipsis() -> TestResult {
    let mut v = spec_view();
    v.worktrees[0].instances[0].holders = (0..12)
        .map(|i| {
            holder(
                &format!("holder-{i:02}"),
                HolderKind::Agent,
                Liveness::Live,
                false,
            )
        })
        .collect();
    let names: Vec<String> = (0..12).map(|i| format!("service{i:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    v.runs = vec![run(HERE, &refs, RunState::Running, vec![plan("api")])];
    let model = model_of(v, (80, 40));
    let shot = render(&model, 80, 40)?;
    let row = shot.row(body_row(&shot, "holder-00")?);
    assert!(inner(&row).ends_with('…'), "{row}");
    // The steps of a run wrap, and the last one is there.
    assert!(shot.has("service11 queued"), "{}", shot.text());
    let mut hint = spec_view();
    hint.runs = vec![failed_run(&["web"])];
    hint.runs[0].record.end = Some((at(1), unresolved_end(&"w".repeat(120), 0)));
    let model = model_of(hint, (60, 40));
    let shot = render(&model, 60, 40)?;
    let row = shot.row(body_row(&shot, "timeshare up wwww")?);
    assert!(inner(&row).ends_with('…'), "{row}");
    Ok(())
}

#[test]
fn newlines_in_labels_notes_and_messages_become_spaces_on_home() -> TestResult {
    let mut v = spec_view();
    v.worktrees[0].sessions[1].label = "multi\nline".into();
    v.warnings = vec!["two\nlines".into()];
    v.runs = vec![failed_run(&["web"])];
    v.runs[0].record.end = Some((at(1), failure("one\ntwo")));
    let model = model_of(v, (124, 40));
    let shot = render(&model, 124, 40)?;
    for text in ["multi line", "two lines", "one two"] {
        assert!(shot.has(text), "{text}\n{}", shot.text());
    }
    Ok(())
}

#[test]
fn a_launch_of_another_checkout_names_its_branch_or_its_directory() -> TestResult {
    let mut v = spec_view();
    let mut elsewhere = run(
        "/work/other",
        &["web"],
        RunState::Running,
        vec![plan("web")],
    );
    elsewhere.record.profile = "solo".into();
    let mut failed = run(
        "/work/app/.worktrees/fix-auth",
        &["api"],
        RunState::Ended,
        vec![],
    );
    failed.record.id = timeshare_domain::dev_run::DevRunId("run-2".into());
    failed.record.profile = "front".into();
    failed.record.end = Some((at(1), unresolved_end("api", 0)));
    let mut here = run(HERE, &["api"], RunState::Running, vec![plan("api")]);
    here.record.profile = "mine".into();
    v.runs = vec![failed, elsewhere, here];
    let model = model_of(v, (124, 40));
    let shot = render(&model, 124, 40)?;
    let line = |profile: &str| -> TestResult<String> {
        let at = body_row(&shot, profile)?;
        Ok(shot.row(at))
    };
    let front = line("front")?;
    assert!(
        front.contains("front@fix-auth") && front.contains("failed"),
        "{}",
        shot.text()
    );
    let solo = line("solo")?;
    assert!(
        solo.contains("solo@other") && solo.contains("running"),
        "{}",
        shot.text()
    );
    assert!(!line("mine")?.contains('@'), "{}", shot.text());
    Ok(())
}

/// The columns of the first cell of every `needle` below the tab bar.
fn xs(shot: &Shot, needle: &str) -> Vec<u16> {
    shot.find_all(needle)
        .into_iter()
        .filter(|(_, y)| *y >= 2)
        .map(|(x, _)| x)
        .collect()
}

/// The one column where every `needle` starts.
fn column(shot: &Shot, needles: &[&str]) -> TestResult<u16> {
    let mut found: Vec<u16> = Vec::new();
    for needle in needles {
        let here = xs(shot, needle);
        assert!(
            !here.is_empty(),
            "`{needle}` is not drawn:\n{}",
            shot.text()
        );
        found.extend(here);
    }
    let first = *found.first().ok_or("nothing found")?;
    assert!(
        found.iter().all(|x| *x == first),
        "{needles:?} start at {found:?}:\n{}",
        shot.text()
    );
    Ok(first)
}

#[test]
fn every_box_has_the_same_columns_at_every_width() -> TestResult {
    for width in [190_u16, 124, 110, 100, 80, 79, 49] {
        let mut model = model_of(busy_view(), (width, 80));
        model.update(Msg::Tick(Timestamp(1_000_000 + 12 * 60_000)));
        let shot = render(&model, width, 80)?;
        // A: the service, the session, the profile of a run, the age of an event.
        let a = column(&shot, &["service ", "you@pts/3", "default ", "27m ago"])?;
        let b = column(&shot, &["state", "kind", "running"])?;
        assert!(b > a, "{width}");
        // The services of the events are in B too, and only the service.
        let mut services = 0;
        for row in shot.rows().iter().filter(|r| r.contains(" ago ")) {
            let from: String = row.chars().skip(usize::from(b)).collect();
            let word: String = from.chars().take_while(|c| *c != ' ').collect();
            assert!(
                ["api", "web", "worker"].contains(&word.as_str()),
                "{width}: {row}"
            );
            services += 1;
        }
        assert_eq!(services, 10, "{width}\n{}", shot.text());
        // C, from 110 columns: url, activity, the steps of a run and the text of an event.
        let spans = column(&shot, &["api queued", "crashed,"])?;
        if width >= 110 {
            let c = column(&shot, &["url", "activity"])?;
            assert_eq!(c, spans, "{width}");
            // The cells of C start there in every box.
            let cells = [
                "https://localhost:7078",
                "https://localhost:7079",
                "http://localhost:5173",
                "http://localhost:7180",
                "active",
                "idle 12m",
            ];
            assert_eq!(column(&shot, &cells)?, c, "{width}");
        } else {
            assert!(!shot.has("url") && !shot.has("activity"), "{width}");
            assert!(shot.has("agent · "), "{width}");
        }
        // D, from 80 columns, is where the spanning text starts when C is gone.
        if width >= 80 {
            let d = column(&shot, &["started by  ", "time left"])?;
            if width < 110 {
                assert_eq!(d, spans, "{width}");
            }
            assert!(d > b, "{width}");
            // And the cells of D.
            assert_eq!(
                column(&shot, &["11h 58m", "hold 22m", "parks 18m"])?,
                d,
                "{width}"
            );
        } else {
            assert!(
                !shot.has("started by  ") && !shot.has("time left"),
                "{width}"
            );
        }
        // E: held by, holds.
        let e = column(&shot, &["held by", "holds"])?;
        if width < 80 {
            assert_eq!(e, spans, "{width}");
        }
        assert!(e >= b, "{width}");
        // And the cells of E.
        assert_eq!(
            column(&shot, &["you, s-c", "s-cb87, ", "no holders"])?,
            e,
            "{width}"
        );
        for row in shot.rows() {
            assert!(row.chars().count() <= usize::from(width), "{width}: {row}");
        }
    }
    Ok(())
}

#[test]
fn a_long_name_label_and_url_are_cut_in_their_cells_and_the_columns_stay() -> TestResult {
    for width in [190_u16, 124, 100, 79, 49] {
        let mut v = busy_view();
        let long = "x".repeat(60);
        v.worktrees[0].instances[0].instance.key.service = svc(&long);
        v.worktrees[0].instances[0].instance.url = format!("https://{long}.example/{long}");
        v.worktrees[0].sessions[0].label = long.clone();
        v.worktrees[1].instances[0].started_by = Some(long);
        let model = model_of(v, (width, 80));
        let shot = render(&model, width, 80)?;
        column(&shot, &["service ", "default "])?;
        column(&shot, &["state", "kind"])?;
        column(&shot, &["held by", "holds"])?;
        if width >= 110 {
            column(&shot, &["url", "activity"])?;
        }
        if width >= 80 {
            column(&shot, &["started by  ", "time left"])?;
        }
        let cut: Vec<String> = shot
            .rows()
            .into_iter()
            .skip(2)
            .filter(|r| r.contains("xxxx"))
            .collect();
        assert!(!cut.is_empty(), "{}", shot.text());
        for row in cut {
            assert!(row.contains("…"), "{row}");
        }
    }
    Ok(())
}

#[test]
fn ready_is_followed_by_exactly_the_gap_when_all_states_are_short() -> TestResult {
    let model = model_of(spec_view(), (124, 32));
    let shot = render(&model, 124, 32)?;
    let (x, y) = shot
        .find_all("ready")
        .into_iter()
        .find(|(_, y)| *y >= 2)
        .ok_or("no ready")?;
    let row: Vec<char> = shot.row(y).chars().collect();
    let after = usize::from(x) + "ready".len();
    let blanks = row[after..].iter().take_while(|c| **c == ' ').count();
    // The column is eight cells wide at least, and the gap is three.
    assert_eq!(blanks, (8 - "ready".len()) + 3, "{}", shot.row(y));
    Ok(())
}

#[test]
fn a_long_state_widens_the_state_column_of_every_box() -> TestResult {
    let model = model_of(busy_view(), (124, 60));
    let shot = render(&model, 124, 60)?;
    let (x, _) = shot.find("https://localhost:7078").ok_or("no url")?;
    let plain_model = model_of(spec_view(), (124, 60));
    let plain_shot = render(&plain_model, 124, 60)?;
    let (plain_x, _) = plain_shot.find("https://localhost:7078").ok_or("no url")?;
    assert!(x > plain_x, "{x} {plain_x}");
    // And it is the same x in the box that has no long state.
    let urls = xs(&shot, "https://");
    assert!(urls.iter().all(|u| *u == x), "{urls:?}");
    Ok(())
}

#[test]
fn the_sections_are_rounded_dim_boxes_with_the_title_in_the_border() -> TestResult {
    let mut model = model_of(busy_view(), (124, 60));
    model.update(Msg::Tick(Timestamp(1_000_000 + 12 * 60_000)));
    let shot = render(&model, 124, 60)?;
    let corners = shot.find_all("╭");
    assert_eq!(
        corners.len(),
        4,
        "launches, two worktrees, events\n{}",
        shot.text()
    );
    for (x, y) in &corners {
        assert_eq!(*x, 1);
        assert!(shot.style_at(*x, *y).add_modifier.contains(Modifier::DIM));
        assert!(
            shot.row(y - 1).trim().is_empty(),
            "one blank row between boxes"
        );
    }
    assert_eq!(shot.find_all("╮").len(), 4);
    assert!(shot.find_all("╮").iter().all(|(x, _)| *x == 122));
    assert_eq!(shot.find_all("╰").len(), 4);
    assert_eq!(shot.find_all("╯").len(), 4);
    for title in ["launches", "recent events"] {
        let (x, y) = shot.find(&format!("╭ {title}")).ok_or(title)?;
        assert_eq!(
            shot.row(y)
                .chars()
                .nth(usize::from(x) + 2 + title.len() + 1),
            Some('─')
        );
        // The title is not dim like the border that it sits on.
        for dx in 0..u16::try_from(title.len())? {
            assert!(
                !shot
                    .style_at(x + 2 + dx, y)
                    .add_modifier
                    .contains(Modifier::DIM)
            );
        }
    }
    let (x, y) = shot.find("main").ok_or("no main")?;
    assert!(shot.style_at(x, y).add_modifier.contains(Modifier::BOLD));
    let (x, y) = shot.find("primary checkout").ok_or("no checkout")?;
    assert!(shot.style_at(x, y).add_modifier.contains(Modifier::DIM));
    let (x, y) = shot.find("│ ").ok_or("no side border")?;
    assert!(shot.style_at(x, y).add_modifier.contains(Modifier::DIM));
    Ok(())
}

#[test]
fn below_50_columns_the_sections_have_title_lines_and_no_boxes() -> TestResult {
    let model = model_of(busy_view(), (49, 80));
    let shot = render(&model, 49, 80)?;
    assert!(
        !shot.has("╭") && !shot.has("│") && !shot.has("╰"),
        "{}",
        shot.text()
    );
    in_order(&shot, &["launches", "main", "feat-worker", "recent events"])?;
    let (x, _) = shot.find("main ·").ok_or("no title")?;
    assert_eq!(x, 1);
    let model = model_of(busy_view(), (50, 80));
    assert!(render(&model, 50, 80)?.has("╭"));
    Ok(())
}

#[test]
fn a_title_that_is_too_long_is_cut_in_the_border() -> TestResult {
    let mut v = busy_view();
    v.worktrees[0].branch = Some("b".repeat(200));
    let model = model_of(v, (124, 60));
    let shot = render(&model, 124, 60)?;
    let row = shot.row(body_row(&shot, "bbbb")?);
    assert!(row.contains('…') && row.ends_with('╮'), "{row}");
    assert_eq!(row.chars().count(), 123, "{row}");
    Ok(())
}

#[test]
fn a_table_with_no_rows_has_no_header_and_two_tables_have_a_blank_row_between() -> TestResult {
    // fix-auth of the spec view has sessions but no instances.
    let model = model_of(spec_view(), (124, 40));
    let shot = render(&model, 124, 40)?;
    assert_eq!(shot.count("service"), 1, "{}", shot.text());
    assert_eq!(shot.count("session"), 2, "{}", shot.text());
    let service = body_row(&shot, "service")?;
    let session = body_row(&shot, "session")?;
    let between = shot.row(session - 1);
    assert!(
        between.trim().trim_matches('│').trim().is_empty(),
        "a blank row between the tables: {between}"
    );
    assert!(service < session);
    // A worktree with instances only has no session header.
    let mut v = spec_view();
    v.worktrees.iter_mut().for_each(|w| w.sessions.clear());
    let model = model_of(v, (124, 40));
    let shot = render(&model, 124, 40)?;
    assert!(
        shot.has("service") && !shot.has("session"),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn no_name_or_state_of_home_is_dim_and_held_names_are_bold() -> TestResult {
    let model = model_of(busy_view(), (124, 60));
    let shot = render(&model, 124, 60)?;
    for needle in [
        "api ",
        "web ",
        "ready",
        "crashed (137)",
        "s-cb87",
        "you@pts/3",
    ] {
        let hits: Vec<(u16, u16)> = shot
            .find_all(needle)
            .into_iter()
            .filter(|(_, y)| *y >= 2)
            .collect();
        assert!(!hits.is_empty(), "{needle}");
        for (x, y) in hits {
            let style = shot.style_at(x, y);
            assert!(
                !style.add_modifier.contains(Modifier::DIM),
                "`{needle}` at {x},{y} is dim\n{}",
                shot.text()
            );
        }
    }
    let held = body_row(&shot, "◆ api")?;
    let (x, _) = shot
        .find_all("◆ api")
        .into_iter()
        .find(|(_, y)| *y == held)
        .ok_or("no held")?;
    assert!(
        shot.style_at(x + 2, held)
            .add_modifier
            .contains(Modifier::BOLD)
    );
    let far = body_row(&shot, "○ api")?;
    let (x, _) = shot
        .find_all("○ api")
        .into_iter()
        .find(|(_, y)| *y == far)
        .ok_or("no far")?;
    assert!(
        !shot
            .style_at(x + 2, far)
            .add_modifier
            .contains(Modifier::BOLD),
        "a view-only name is normal"
    );
    // The mark has the color of the state without dim.
    assert_eq!(shot.style_at(x, far).fg, Some(Color::Green));
    assert!(!shot.style_at(x, far).add_modifier.contains(Modifier::DIM));
    let (x, y) = shot.find("○ worker").ok_or("no worker")?;
    assert_eq!(shot.style_at(x, y).fg, Some(Color::Red));
    assert!(!shot.style_at(x + 2, y).add_modifier.contains(Modifier::DIM));
    Ok(())
}

#[test]
fn the_headers_are_dim_and_no_holders_and_nothing_are_dim() -> TestResult {
    let mut v = busy_view();
    v.worktrees[1].sessions[0].holds.clear();
    let model = model_of(v, (124, 60));
    let shot = render(&model, 124, 60)?;
    for needle in [
        "service",
        "state",
        "url",
        "started by",
        "held by",
        "session",
        "kind",
        "activity",
        "time left",
        "holds",
        "no holders",
        "nothing",
    ] {
        let (x, y) = shot
            .find_all(needle)
            .into_iter()
            .find(|(_, y)| *y >= 2)
            .ok_or(needle)?;
        assert!(
            shot.style_at(x, y).add_modifier.contains(Modifier::DIM),
            "{needle}"
        );
    }
    Ok(())
}

#[test]
fn a_session_row_has_activity_time_left_and_holds_in_columns() -> TestResult {
    let mut model = model_of(busy_view(), (124, 60));
    model.update(Msg::Tick(Timestamp(1_000_000 + 12 * 60_000)));
    let shot = render(&model, 124, 60)?;
    let idle = shot.row(body_row(&shot, "idle 12m")?);
    assert!(
        idle.contains("parks 18m") && idle.contains("agent"),
        "{idle}"
    );
    let human = shot.row(body_row(&shot, "human")?);
    assert!(
        human.contains("11h 58m") && human.contains("human"),
        "{human}"
    );
    Ok(())
}

/// Every line of Home at `width` fits, and a row of a box closes at the column of the box.
fn assert_lines_fit(model: &Model, width: u16) {
    for line in &crate::view::ui::home::lines(model, width) {
        assert!(line.width() <= usize::from(width), "{width}: {line}");
        let text = line.to_string();
        if width >= 50 && text.starts_with(" │") {
            assert!(text.ends_with(" │"), "{width}: {text}");
            assert_eq!(line.width(), usize::from(width) - 1, "{width}: {text}");
        }
    }
}

#[test]
fn home_lines_fit_every_width_and_the_boxes_close_at_the_same_column() {
    for width in 0..=130_u16 {
        for view in [busy_view(), hostile_view(false), spec_view()] {
            assert_lines_fit(&model_of(view, (width, 40)), width);
        }
    }
}

#[test]
fn an_event_names_another_checkout_in_a_dim_suffix_and_only_then() -> TestResult {
    let model = model_of(busy_view(), (124, 60));
    let shot = render(&model, 124, 60)?;
    let rows = shot.rows();
    let crashed = rows
        .iter()
        .find(|r| r.contains("crashed, exit 137"))
        .ok_or("no crashed event")?;
    assert!(
        crashed.contains("crashed, exit 137  @feat-worker"),
        "{crashed}"
    );
    // Three events of the worktree, none of this checkout.
    assert_eq!(shot.count("@feat-worker"), 3 + 1 + 1, "{}", shot.text());
    assert!(!shot.has("@main"), "{}", shot.text());
    Ok(())
}

#[test]
fn home_says_crashed_with_the_code_in_short_and_stopped_without_the_reason() -> TestResult {
    let model = model_of(busy_view(), (124, 60));
    let shot = render(&model, 124, 60)?;
    assert!(shot.has("crashed (137)"), "{}", shot.text());
    assert!(!shot.has("(exit"), "{}", shot.text());
    let mut v = busy_view();
    v.events.clear();
    v.worktrees[1].instances[1].instance.exit_code = None;
    v.worktrees[0].instances[1].instance.state = InstanceState::Stopped {
        reason: StopReason::LingerEnded,
    };
    let model = model_of(v, (124, 60));
    let shot = render(&model, 124, 60)?;
    let rows = shot.rows();
    assert!(
        rows.iter()
            .any(|r| r.contains("worker") && r.contains("crashed") && !r.contains('(')),
        "{}",
        shot.text()
    );
    let stopped = rows
        .iter()
        .find(|r| r.contains("stopped"))
        .ok_or("no stopped state")?;
    assert!(
        !stopped.contains("linger") && !stopped.contains('('),
        "{stopped}"
    );
    // The panel keeps the long words.
    let mut model = model_of(busy_view(), (124, 40));
    open(&mut model, 5, &FakeLog::numbered(3));
    assert!(render(&model, 124, 40)?.has("crashed (exit 137)"));
    Ok(())
}

/// `busy_view` with an event whose service has a long name.
fn long_event_view() -> ProjectView {
    let mut v = busy_view();
    v.events[0].service = svc(&"s".repeat(40));
    v
}

#[test]
fn the_state_column_is_14_cells_at_most_from_110_columns_and_16_below() -> TestResult {
    for (width, most) in [(190_u16, 14_u16), (124, 14), (110, 14), (100, 16), (80, 16)] {
        let model = model_of(long_event_view(), (width, 60));
        let shot = render(&model, width, 60)?;
        let b = column(&shot, &["state", "kind"])?;
        let next = if width >= 110 {
            column(&shot, &["url", "activity"])?
        } else {
            column(&shot, &["started by  ", "time left"])?
        };
        assert_eq!(next - b, most + 3, "{width}\n{}", shot.text());
        let service = shot
            .rows()
            .into_iter()
            .find(|r| r.contains("sssss"))
            .ok_or("no long service")?;
        assert!(service.contains('…'), "{width}: {service}");
    }
    // With short words the column is as wide as its longest cell: `crashed (137)`.
    let model = model_of(busy_view(), (124, 60));
    let shot = render(&model, 124, 60)?;
    let b = column(&shot, &["state", "kind"])?;
    assert_eq!(column(&shot, &["url", "activity"])? - b, 13 + 3);
    Ok(())
}

/// The column where `needle` starts on row `y`.
fn x_on(shot: &Shot, y: u16, needle: &str) -> TestResult<u16> {
    shot.find_all(needle)
        .into_iter()
        .find(|(_, row)| *row == y)
        .map(|(x, _)| x)
        .ok_or_else(|| format!("`{needle}` is not on row {y}:\n{}", shot.text()).into())
}

#[test]
fn wide_characters_cut_in_the_middle_of_a_cell_keep_every_column() -> TestResult {
    let wide = "漢字".repeat(20);
    for width in [190_u16, 124, 110, 100, 80] {
        let mut v = busy_view();
        // A: a service of 40 wide characters. C: an url of wide characters. D: a starter.
        // B: the service of an event. The words after each cut must stay where they are.
        v.worktrees[0].instances[0].instance.key.service = svc(&wide);
        v.worktrees[0].instances[1].instance.url = format!("http://{wide}");
        v.worktrees[1].instances[0].started_by = Some("字漢".repeat(20));
        v.events[0].service = svc(&wide);
        v.worktrees[0].sessions[0].label = wide.clone();
        let mut model = model_of(v, (width, 80));
        model.update(Msg::Tick(Timestamp(1_000_000 + 12 * 60_000)));
        let shot = render(&model, width, 80)?;
        let state = column(&shot, &["state", "kind"])?;
        let held = column(&shot, &["held by", "holds"])?;
        // A is cut: the state of that row is still in B.
        let name_row = body_row(&shot, "漢")?;
        assert_eq!(
            x_on(&shot, name_row, "ready")?,
            state,
            "{width}\n{}",
            shot.text()
        );
        // C is cut (from 110 columns): the next column is still in D, or in E.
        if width >= 110 {
            let url_row = shot
                .rows()
                .iter()
                .position(|r| r.contains("http://漢"))
                .ok_or("no wide url")?;
            let started = column(&shot, &["started by  ", "time left"])?;
            assert_eq!(
                x_on(&shot, u16::try_from(url_row)?, "s-cb87")?,
                started,
                "{width}"
            );
        }
        // D is cut: the holder after it is in E.
        let starter_row = shot
            .rows()
            .iter()
            .position(|r| r.contains("│ ") && r.contains("○ api") && r.contains("字漢"))
            .map(u16::try_from)
            .transpose()?;
        if let Some(y) = starter_row {
            assert_eq!(x_on(&shot, y, "s-44ae")?, held, "{width}\n{}", shot.text());
        }
        // B is cut (the event): its message is still at the start of the next column.
        let event_row = shot
            .rows()
            .iter()
            .position(|r| r.contains("ago") && r.contains("started") && r.contains("漢"))
            .map(u16::try_from)
            .transpose()?
            .ok_or("no wide event")?;
        let spans = column(&shot, &["api queued"])?;
        assert_eq!(x_on(&shot, event_row, "started")?, spans, "{width}");
        // Every row fits, and a cut ends with the sign.
        for row in shot.rows() {
            assert!(row.chars().count() <= usize::from(width), "{width}: {row}");
        }
        assert!(shot.has("…"));
    }
    Ok(())
}
