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
use timeshare_domain::resolution::Mode as ResolveMode;
use timeshare_domain::session::{Activity, HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

/// The rows of `shot` that hold each of `texts`, in order of `texts`.
fn in_order(shot: &Shot, texts: &[&str]) -> TestResult {
    let mut last = 0;
    for text in texts {
        let y = shot.row_of(text)?;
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
            "1◆ api",
            "2◇ web",
            "human ·",
            "agent · active · hold",
            "fix-auth",
            "holds nothing",
        ],
    )?;
    let main = shot.row(shot.row_of("main")?);
    assert!(main.contains("primary checkout · you are here"), "{main}");
    let api = shot.row(shot.row_of("1◆ api")?);
    for text in [
        "ready",
        "by you",
        "https://localhost:7078",
        "held by you, s-cb87",
    ] {
        assert!(api.contains(text), "{text} in {api}");
    }
    let web = shot.row(shot.row_of("2◇ web")?);
    for text in [
        "ready",
        "by s-cb87",
        "http://localhost:5173",
        "held by s-cb87, you",
    ] {
        assert!(web.contains(text), "{text} in {web}");
    }
    assert!(
        shot.row(shot.row_of("human ·")?).contains("11h 58m left"),
        "{}",
        shot.text()
    );
    assert!(
        shot.row(shot.row_of("agent · active")?)
            .contains("hold 22m left")
    );
    let fix = shot.row(shot.row_of("fix-auth")?);
    assert!(
        fix.contains(".worktrees/fix-auth") && !fix.contains("/work/app/.worktrees"),
        "{fix}"
    );
    assert!(!fix.contains("you are here"));
    assert!(
        shot.row(shot.row_of("holds nothing")?).contains("s-44ae")
            && shot.has("agent · active · holds nothing")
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
            "1◆ api",
            "2◇ web",
            "human ·",
            "fix-auth",
            "holds nothing",
        ],
    )?;
    let api = shot.row(shot.row_of("1◆ api")?);
    assert!(
        api.contains("by you") && api.contains("held by you, s-cb87"),
        "{api}"
    );
    assert!(
        !shot.has("https://"),
        "no url below 110 columns\n{}",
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
fn the_mark_of_a_row_has_the_color_of_the_state() -> TestResult {
    let mut v = spec_view();
    v.worktrees[0].instances[1].instance.state =
        timeshare_domain::instance::InstanceState::Starting;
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
    let row = shot.row(shot.row_of("s-44ae")?);
    assert!(row.contains("holds api, web"), "{row}");
    assert!(!row.contains("holds nothing"));
    // The sessions of the primary checkout hold their own: nothing is listed.
    assert!(
        !shot
            .row(shot.row_of("agent · active · hold ")?)
            .contains("holds"),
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
        shot.row(shot.row_of("agent · idle")?).contains("idle 12m"),
        "{}",
        shot.text()
    );
    v.worktrees[0].sessions[1].liveness = Liveness::Parked;
    v.worktrees[0].sessions[1].time_left = None;
    model.update(Msg::View(Ok(snapshot(v))));
    let shot = render(&model, 124, 32)?;
    assert!(
        shot.row(shot.row_of("agent · parked")?).contains("s-cb87"),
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
    in_order(&shot, &["PROFILES", "default", "web-only", "press u"])?;
    assert!(shot.row(shot.row_of("default")?).contains("api, web"));
    assert!(!shot.has("loading"));
    Ok(())
}

#[test]
fn home_with_something_running_does_not_list_the_profiles() -> TestResult {
    let mut v = spec_view();
    v.profiles = profiles();
    let model = model_of(v, (100, 40));
    let shot = render(&model, 100, 40)?;
    assert!(!shot.has("PROFILES"), "{}", shot.text());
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
            "LAUNCHES",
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
    let row = shot.row(shot.row_of("running")?);
    for words in ["api ready", "web planned", "db starting", "cache queued"] {
        assert!(row.contains(words), "{words} in {row}");
    }
    Ok(())
}

fn ready_step(
    service: &str,
    id: &timeshare_domain::ids::InstanceId,
) -> timeshare_domain::dev_run::DevRunLine {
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
    assert!(!render(&model, 124, 40)?.has("LAUNCHES"));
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
            "holds nothing",
            "WARNINGS",
            "port 7078",
            "RECENT EVENTS",
            "crashed, exit 1",
        ],
    )?;
    let row = shot.row(shot.row_of("crashed, exit 1")?);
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
    let future = shot.row(shot.row_of("no holders; stops in")?);
    assert!(future.contains("no holders; stops in 3m"), "{future}");
    let past = shot.row(shot.row_of("api  no holders")?);
    assert!(!past.contains("stops in"), "{past}");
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
            row_at(
                "web",
                HERE,
                1,
                Relation::ViewOnly,
                timeshare_domain::instance::InstanceState::Ready,
            ),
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
    let row = shot.row(shot.row_of("detached")?);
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
                reason: timeshare_domain::instance::StopReason::LingerEnded,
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
    assert!(shot.has("web@feat-map  started"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_run_whose_starter_died_is_red() -> TestResult {
    let mut v = spec_view();
    v.runs = vec![run(HERE, &["api"], RunState::Dead, vec![plan("api")])];
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    assert_eq!(
        shot.style_of("lost its starter")?.fg,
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
    v.worktrees[0].instances[0].instance.state =
        timeshare_domain::instance::InstanceState::Starting;
    let starting_model = model_of(v, (124, 32));
    let starting = render(&starting_model, 124, 32)?;
    assert_eq!(ready.find("by you"), starting.find("by you"));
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
        shot.row(shot.row_of("agent · active")?)
            .contains("holds api"),
        "{}",
        shot.text()
    );

    // The same session in the checkout whose instance it holds: nothing to say.
    v.worktrees.iter_mut().for_each(|w| w.sessions.clear());
    v.worktrees[0].sessions = vec![session];
    let model = model_of(v, (124, 32));
    let shot = render(&model, 124, 32)?;
    assert!(
        !shot.row(shot.row_of("agent · active")?).contains("holds"),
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
    assert!(
        shot.has("web@feat-map  started"),
        "a tab knows it\n{}",
        shot.text()
    );
    // No tab knows an instance that was never seen: no guess.
    let fresh = model_of(without, (124, 32));
    let shot = render(&fresh, 124, 32)?;
    assert!(
        shot.has("web  started") && !shot.has("web@"),
        "{}",
        shot.text()
    );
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
    for needle in ["held by holder-00", "service00 queued"] {
        let row = shot.row(shot.row_of(needle)?);
        assert!(row.ends_with('…'), "{row}");
    }
    let mut hint = spec_view();
    hint.runs = vec![failed_run(&["web"])];
    hint.runs[0].record.end = Some((at(1), unresolved_end(&"w".repeat(120), 0)));
    let model = model_of(hint, (60, 40));
    let shot = render(&model, 60, 40)?;
    let row = shot.row(shot.row_of("timeshare up wwww")?);
    assert!(row.ends_with('…'), "{row}");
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
        let at = shot.row_of(profile)?;
        Ok(shot.row(at))
    };
    assert!(
        line("front")?.contains("front@fix-auth  failed"),
        "{}",
        shot.text()
    );
    assert!(
        line("solo")?.contains("solo@other  running"),
        "{}",
        shot.text()
    );
    assert!(!line("mine")?.contains('@'), "{}", shot.text());
    Ok(())
}
