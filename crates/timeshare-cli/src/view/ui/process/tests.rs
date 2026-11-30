use super::super::support::*;
use crate::view::fixtures::*;
use crate::view::model::{Effect, Model, Msg};
use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier};
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunState, TimeLeft,
};
use timeshare_domain::capability::Grant;
use timeshare_domain::dev_run::{DevRunEnd, DevRunLine, DevRunStep};
use timeshare_domain::ids::CapabilityName;
use timeshare_domain::instance::InstanceState;
use timeshare_domain::session::{HolderKind, Liveness};

fn lines(lines: &[&str]) -> FakeLog {
    FakeLog {
        lines: lines.iter().map(|l| (*l).to_owned()).collect(),
    }
}

/// The spec view with `edit` applied to the row of `api`.
fn api_with(edit: impl FnOnce(&mut InstanceRow)) -> ProjectView {
    let mut v = spec_view();
    edit(&mut v.worktrees[0].instances[0]);
    v
}

fn opened(view: ProjectView, size: (u16, u16), log: &FakeLog) -> Model {
    let mut model = model_of(view, size);
    open(&mut model, 1, log);
    model
}

#[test]
fn panel_fields() -> TestResult {
    let v = api_with(|r| {
        r.instance
            .capabilities
            .insert(CapabilityName("worker".into()), Grant::on(at(0)));
    });
    let model = opened(v, (124, 32), &FakeLog::numbered(5));
    let shot = render(&model, 124, 32)?;
    let labels = [
        "state",
        "you",
        "url",
        "branch",
        "checkout",
        "started by",
        "uptime",
        "linger",
        "capabilities",
        "holders",
    ];
    let mut last = 0;
    for label in labels {
        let y = shot.row_of(label)?;
        assert!(y >= last, "{label} is in order\n{}", shot.text());
        last = y;
    }
    let panel = shot.text();
    for value in [
        "ready",
        "◆",
        "https://localhost:7078",
        "main",
        "primary checkout",
        "1h 12m",
        "10m",
        "worker",
    ] {
        assert!(panel.contains(value), "{value}\n{panel}");
    }
    assert!(!panel.contains("restarts"), "the restarts count is dropped");
    assert!(!panel.contains("exit code"), "no exit code without a crash");
    Ok(())
}

#[test]
fn the_state_word_has_the_color_of_the_state() -> TestResult {
    let model = opened(spec_view(), (124, 32), &FakeLog::numbered(5));
    let shot = render(&model, 124, 32)?;
    let (x, y) = shot.find("state").ok_or("no state label")?;
    let (value, _) = shot
        .find_all("ready")
        .into_iter()
        .find(|(vx, vy)| *vy == y && *vx > x)
        .map(|p| (p.0, p.1))
        .ok_or("no state value")?;
    assert_eq!(shot.style_at(value, y).fg, Some(Color::Green));
    Ok(())
}

#[test]
fn your_relation_is_a_mark_and_words() -> TestResult {
    for (relation, text) in [
        (Relation::Started, "◆ you started it"),
        (Relation::Joined, "◇ you joined"),
        (Relation::ViewOnly, "○ view only"),
    ] {
        let mut v = spec_view();
        v.worktrees[0].instances[0].relation = relation;
        let model = opened(v, (124, 32), &FakeLog::numbered(5));
        let shot = render(&model, 124, 32)?;
        let y = shot.row_of("you  ")?;
        assert!(shot.row(y).contains(text), "{}", shot.row(y));
    }
    Ok(())
}

#[test]
fn started_by_says_you_or_the_label_or_unknown() -> TestResult {
    let started_by = |v: ProjectView| -> TestResult<String> {
        let model = opened(v, (124, 32), &FakeLog::numbered(5));
        let shot = render(&model, 124, 32)?;
        let y = shot.row_of("started by")?;
        Ok(shot.row(y))
    };
    let started = started_by(spec_view())?;
    assert!(
        started.ends_with("you") || started.contains("you "),
        "{started}"
    );
    assert!(!started.contains("you@pts/3"), "{started}");
    let other = started_by(api_with(|r| {
        r.relation = Relation::Joined;
        r.started_by = Some("s-cb87".into());
    }))?;
    assert!(other.contains("s-cb87"), "{other}");
    let unknown = started_by(api_with(|r| {
        r.relation = Relation::Joined;
        r.started_by = None;
    }))?;
    assert!(unknown.contains("unknown"), "{unknown}");
    // The caller started it and left: the label is the caller's label.
    let left = started_by(api_with(|r| {
        r.relation = Relation::ViewOnly;
        r.holders.clear();
    }))?;
    assert!(
        !left.contains("you@pts/3") && left.contains("you"),
        "{left}"
    );
    Ok(())
}

#[test]
fn linger_turns_into_time_left_while_it_lingers() -> TestResult {
    let v = api_with(|r| r.linger_left = Some(std::time::Duration::from_mins(3)));
    let model = opened(v, (124, 32), &FakeLog::numbered(5));
    let shot = render(&model, 124, 32)?;
    let y = shot.row_of("linger")?;
    assert!(shot.row(y).contains("3m"), "{}", shot.row(y));
    assert!(
        shot.row(y).contains("left") || shot.row(y).contains("ends in"),
        "{}",
        shot.row(y)
    );
    Ok(())
}

#[test]
fn a_crashed_instance_shows_its_exit_code() -> TestResult {
    let v = api_with(|r| {
        r.instance.state = InstanceState::Crashed;
        r.instance.exit_code = Some(137);
    });
    let model = opened(v, (124, 32), &FakeLog::numbered(5));
    let shot = render(&model, 124, 32)?;
    let y = shot.row_of("exit code")?;
    assert!(shot.row(y).contains("137"), "{}", shot.row(y));
    assert_eq!(shot.style_of("crashed")?.fg, Some(Color::Red));
    Ok(())
}

#[test]
fn holders_show_time_left_note_and_mismatch() -> TestResult {
    let v = api_with(|r| {
        r.holders[1].line.note = Some("testing map SSE".into());
        r.holders[1].line.mismatch = Some(vec!["api".into(), "config".into()]);
        let mut parked = holder("s-91d0", HolderKind::Agent, Liveness::Parked, false);
        parked.time_left = None;
        let mut idle = holder("s-77aa", HolderKind::Agent, Liveness::Live, false);
        idle.time_left = Some(TimeLeft::Park(std::time::Duration::from_mins(18)));
        r.holders.push(parked);
        r.holders.push(idle);
    });
    let model = opened(v, (124, 40), &FakeLog::numbered(5));
    let shot = render(&model, 124, 40)?;
    let me = shot.row_of("you@pts/3")?;
    assert!(
        shot.row(me).contains("live") && shot.row(me).contains("11h 58m left"),
        "{}",
        shot.row(me)
    );
    assert_eq!(
        shot.style_of("you@pts/3")?.fg,
        Some(Color::Blue),
        "the caller is blue"
    );
    let cb = shot.row_of("s-cb87")?;
    assert!(shot.row(cb).contains("hold 22m left"), "{}", shot.row(cb));
    assert!(
        shot.row(cb + 1).contains("\"testing map SSE\""),
        "the note is on its own line\n{}",
        shot.text()
    );
    assert!(
        shot.style_of("\"testing map SSE\"")?
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert!(
        shot.row(cb + 2).contains("differs: api, config"),
        "{}",
        shot.text()
    );
    assert!(shot.row(shot.row_of("s-91d0")?).contains("parked"));
    assert!(shot.row(shot.row_of("s-77aa")?).contains("parks in 18m"));
    Ok(())
}

#[test]
fn bottom_panel_keeps_state_url_holders_and_time_left() -> TestResult {
    let model = opened(spec_view(), (80, 24), &FakeLog::numbered(100));
    let shot = render(&model, 80, 24)?;
    let state = shot.row_of("state")?;
    for text in [
        "ready",
        "https://localhost:7078",
        "holders",
        "11h 58m left",
        "hold 22m left",
    ] {
        assert!(shot.has(text), "{text}\n{}", shot.text());
    }
    assert!(
        shot.row(state - 1).starts_with("──"),
        "a rule above the panel"
    );
    let rows = 22 - state;
    assert!(
        (1..=6).contains(&rows),
        "at most 6 rows: {rows}\n{}",
        shot.text()
    );
    let url = shot.row_of("https://localhost:7078")?;
    assert!(url >= state);
    Ok(())
}

#[test]
fn the_bottom_panel_shrinks_to_one_row_under_12_rows_and_goes_under_6() -> TestResult {
    let log = FakeLog::numbered(100);
    let model = opened(spec_view(), (80, 11), &log);
    let shot = render(&model, 80, 11)?;
    let state = shot.row_of("state")?;
    assert!(
        shot.row(state).contains("ready") && shot.row(state).contains("https://localhost:7078"),
        "{}",
        shot.text()
    );
    assert!(!shot.has("holders"), "{}", shot.text());
    assert_eq!(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with("line "))
            .count(),
        5
    );

    let model = opened(spec_view(), (80, 12), &log);
    let shot = render(&model, 80, 12)?;
    assert!(shot.has("holders"), "{}", shot.text());

    let model = opened(spec_view(), (80, 5), &log);
    let shot = render(&model, 80, 5)?;
    assert!(
        !shot.has("state") && !shot.has("https://"),
        "{}",
        shot.text()
    );
    assert!(shot.rows().iter().any(|r| r.starts_with("line ")));

    // From 7 rows the one row is there, with a row of log; at 6 rows the log keeps the room.
    let model = opened(spec_view(), (80, 7), &log);
    let shot = render(&model, 80, 7)?;
    assert!(shot.has("state") && shot.has("https://"), "{}", shot.text());
    assert_eq!(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with("line "))
            .count(),
        1
    );
    let model = opened(spec_view(), (80, 6), &log);
    let shot = render(&model, 80, 6)?;
    assert!(!shot.has("state"), "{}", shot.text());
    assert_eq!(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with("line "))
            .count(),
        2
    );
    Ok(())
}

#[test]
fn a_line_that_is_cut_at_the_top_shows_its_last_rows() -> TestResult {
    let wide_line: String = (0..200_u8).map(|i| char::from(b'a' + i % 26)).collect();
    let log = lines(&[&wide_line, "b", "c", "d"]);
    let model = opened(spec_view(), (80, 11), &log);
    let shot = render(&model, 80, 11)?;
    assert_eq!(
        shot.row(2),
        wide_line.chars().skip(80).take(80).collect::<String>(),
        "{}",
        shot.text()
    );
    assert_eq!(shot.row(3), wide_line.chars().skip(160).collect::<String>());
    assert_eq!(shot.row(4), "b");
    Ok(())
}

#[test]
fn a_failure_that_arrives_with_a_view_takes_rows_from_the_open_log() -> TestResult {
    let mut model = opened(
        failed_view_without_failure(),
        (124, 32),
        &FakeLog::numbered(100),
    );
    let before = model.pane_size();
    model.update(Msg::View(Ok(snapshot(failed_view()))));
    let after = model.pane_size();
    assert!(after.1 < before.1, "{before:?} then {after:?}");
    let shot = render(&model, 124, 32)?;
    assert!(shot.has("web did not become ready"), "{}", shot.text());
    Ok(())
}

fn failed_view_without_failure() -> ProjectView {
    let mut v = failed_view();
    v.runs.clear();
    v
}

fn waiting_view() -> ProjectView {
    let mut v = view(
        HERE,
        &["api", "web"],
        [row("api", HERE, Relation::Started, InstanceState::Starting)],
        vec![run(
            HERE,
            &["api", "web"],
            RunState::Running,
            vec![
                plan("api"),
                DevRunLine {
                    service: svc("web"),
                    step: DevRunStep::Planned {
                        waits_for: vec![svc("api")],
                    },
                },
            ],
        )],
    );
    v.worktrees[0].sessions.clear();
    v
}

#[test]
fn waiting_tab_names_the_dependency() -> TestResult {
    let mut model = model_of(waiting_view(), (124, 32));
    press(&mut model, KeyCode::Char('2'));
    assert_eq!(model.tabs().get(2).map(|t| t.name.as_str()), Some("web"));
    let shot = render(&model, 124, 32)?;
    assert!(shot.has("Waiting for api to be ready"), "{}", shot.text());
    assert!(
        !shot.has("holders"),
        "a planned tab has no panel: {}",
        shot.text()
    );
    Ok(())
}

#[test]
fn a_planned_tab_with_no_wait_says_it_starts() -> TestResult {
    let mut v = waiting_view();
    v.runs[0].record.history = vec![plan("api"), plan("web")];
    let mut model = model_of(v, (124, 32));
    press(&mut model, KeyCode::Char('2'));
    let shot = render(&model, 124, 32)?;
    assert!(!shot.has("Waiting for"), "{}", shot.text());
    assert!(shot.has("Starting"), "{}", shot.text());
    Ok(())
}

fn failed_view() -> ProjectView {
    let mut v = view(
        HERE,
        &["web"],
        [ready("web", HERE, Relation::Started)],
        vec![failed_run(&["web"])],
    );
    v.runs[0].record.end = Some((at(1), failure("web did not become ready")));
    v
}

#[test]
fn failed_run_shows_text_and_hints_above_the_log() -> TestResult {
    let model = opened(failed_view(), (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    let message = shot.row_of("web did not become ready")?;
    let full = shot.row_of("in full")?;
    let hint = shot.row_of("timeshare logs web")?;
    let first_log = shot.row_of("line ")?;
    assert!(
        message <= full && full < hint && hint < first_log,
        "{}",
        shot.text()
    );
    assert_eq!(shot.style_of("web did not")?.fg, Some(Color::Red));
    assert_eq!(model.pane_size().1, pane_height(&shot));
    Ok(())
}

fn pane_height(shot: &Shot) -> u16 {
    u16::try_from(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with("line "))
            .count(),
    )
    .unwrap_or(0)
}

#[test]
fn a_failed_run_with_no_instance_shows_the_failure_alone() -> TestResult {
    let mut v = failed_view();
    v.worktrees[0].instances.clear();
    let mut model = model_of(v, (124, 32));
    press(&mut model, KeyCode::Char('1'));
    let shot = render(&model, 124, 32)?;
    assert!(shot.has("web did not become ready"), "{}", shot.text());
    assert!(shot.has("timeshare logs web"));
    assert!(!shot.has("holders"));
    Ok(())
}

#[test]
fn a_run_that_ended_ok_shows_no_failure() -> TestResult {
    let mut v = failed_view();
    v.runs[0].record.end = Some((at(1), DevRunEnd::Succeeded));
    let model = opened(v, (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    assert!(!shot.has("did not become ready"));
    assert_eq!(
        model.pane_size(),
        super::super::pane_size((124, 32), true, None)
    );
    Ok(())
}

#[test]
fn long_lines_wrap() -> TestResult {
    let text: String = (0..200_u8).map(|i| char::from(b'a' + i % 26)).collect();
    let model = opened(spec_view(), (80, 24), &lines(&["short", &text]));
    let shot = render(&model, 80, 24)?;
    let first = shot.row_of("abcdefg")?;
    let rows: Vec<String> = (first..first + 3).map(|y| shot.row(y)).collect();
    assert_eq!(
        rows.iter().map(|r| r.chars().count()).collect::<Vec<_>>(),
        [80, 80, 40]
    );
    assert_eq!(rows.concat(), text);
    Ok(())
}

#[test]
fn wide_chars_do_not_overflow() -> TestResult {
    let wide = "漢".repeat(50);
    // 31 columns: 15 wide chars fit in a row and the last column stays empty.
    let model = opened(spec_view(), (31, 24), &lines(&[&wide]));
    let shot = render(&model, 31, 24)?;
    let mut total = 0;
    for y in 0..24 {
        let row = shot.row(y);
        let n = row.matches('漢').count();
        total += n;
        assert!(n <= 15, "{row}");
        if n > 0 {
            assert_eq!(
                shot.buffer.cell((30, y)).map(|c| c.symbol().to_owned()),
                Some(" ".into())
            );
        }
    }
    assert_eq!(total, 50, "{}", shot.text());
    Ok(())
}

fn answer(model: &mut Model, log: &FakeLog, effects: Vec<Effect>) {
    for effect in effects {
        if let Effect::Search(request) = effect {
            let found = model.update(Msg::Found(log.search(&request)));
            serve(model, log, found);
        }
    }
}

#[test]
fn the_current_match_and_the_other_matches_are_marked_apart() -> TestResult {
    let log = lines(&["needle one", "middle", "needle two"]);
    let mut model = opened(spec_view(), (80, 24), &log);
    press(&mut model, KeyCode::Char('/'));
    for c in "needle".chars() {
        press(&mut model, KeyCode::Char(c));
    }
    let effects = press(&mut model, KeyCode::Enter);
    answer(&mut model, &log, effects);
    let shot = render(&model, 80, 24)?;
    let styles: Vec<_> = shot
        .find_all("needle")
        .into_iter()
        .map(|(x, y)| shot.style_at(x, y))
        .collect();
    assert_eq!(styles.len(), 2, "{}", shot.text());
    let current = styles
        .iter()
        .filter(|s| s.bg == Some(Color::Yellow))
        .count();
    let others = styles
        .iter()
        .filter(|s| s.bg != Some(Color::Yellow) && s.add_modifier.contains(Modifier::REVERSED))
        .count();
    assert_eq!((current, others), (1, 1), "{styles:?}");
    Ok(())
}

#[test]
fn the_selection_is_drawn_on_whole_rows() -> TestResult {
    let log = lines(&["alpha", "beta", "gamma"]);
    let mut model = opened(spec_view(), (80, 24), &log);
    press(&mut model, KeyCode::Char('v'));
    let shot = render(&model, 80, 24)?;
    let (x, y) = shot.find("alpha").ok_or("no alpha")?;
    assert_eq!(
        shot.style_at(x, y).bg,
        Some(Color::DarkGray),
        "{}",
        shot.text()
    );
    assert_eq!(
        shot.style_at(79, y).bg,
        Some(Color::DarkGray),
        "the row is filled"
    );
    assert_ne!(shot.style_of("beta")?.bg, Some(Color::DarkGray));
    let effects = press(&mut model, KeyCode::Down);
    serve(&mut model, &log, effects);
    let shot = render(&model, 80, 24)?;
    assert_eq!(shot.style_of("beta")?.bg, Some(Color::DarkGray));
    assert_ne!(shot.style_of("gamma")?.bg, Some(Color::DarkGray));
    Ok(())
}

#[test]
fn colors_of_the_log_stay() -> TestResult {
    let log = lines(&["\x1b[31mred\x1b[0m plain"]);
    let model = opened(spec_view(), (80, 24), &log);
    let shot = render(&model, 80, 24)?;
    assert_eq!(shot.style_of("red")?.fg, Some(Color::Red));
    assert_ne!(shot.style_of("plain")?.fg, Some(Color::Red));
    Ok(())
}

#[test]
fn a_gone_instance_keeps_its_log_and_a_grey_state() -> TestResult {
    let mut model = opened(spec_view(), (124, 32), &FakeLog::numbered(5));
    let mut without = spec_view();
    without.worktrees[0].instances.remove(0);
    model.update(Msg::View(Ok(snapshot(without))));
    let shot = render(&model, 124, 32)?;
    assert!(shot.has("line 4"), "{}", shot.text());
    assert!(shot.has("state"), "{}", shot.text());
    Ok(())
}
