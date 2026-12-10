use super::super::support::*;
use super::failure_lines;
use crate::view::fixtures::*;
use crate::view::model::{Effect, Model, Msg};
use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier};
use timeshare_app::error::AppError;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunState, TimeLeft,
};
use timeshare_domain::capability::Grant;
use timeshare_domain::dev_run::{DevRunEnd, DevRunFailure, DevRunLine, DevRunStep};
use timeshare_domain::ids::CapabilityName;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::{Blocker, Hold, InstanceState};
use timeshare_domain::session::{HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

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
    let fields = [
        ("state", "ready"),
        ("you", "◆ you started it"),
        ("url", "https://localhost:7078"),
        ("branch", "main"),
        ("checkout", "primary checkout"),
        ("started by", "you"),
        ("uptime", "1h 12m"),
        ("linger", "10m after last holder"),
        ("capabilities", "worker"),
        ("holders", ""),
    ];
    let mut last = 0;
    for (label, value) in fields {
        let y = shot.row_of(label)?;
        assert!(y >= last, "{label} is in order\n{}", shot.text());
        assert!(
            shot.row(y).contains(label) && shot.row(y).contains(value),
            "{label} has {value}: {}",
            shot.row(y)
        );
        last = y;
    }
    let panel = shot.text();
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
fn the_state_of_a_held_instance_says_what_it_waits_for() -> TestResult {
    let mut v = spec_view();
    let row = &mut v.worktrees[0].instances[0];
    row.instance.state = InstanceState::Restarting;
    row.instance.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: row.instance.generation.clone(),
            service: svc("api"),
        }],
        until: Timestamp(9),
    });
    let model = opened(v, (100, 32), &FakeLog::numbered(5));
    let shot = render(&model, 100, 32)?;
    assert!(shot.has("restarting (waiting for api)"), "{}", shot.text());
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
    assert!(shot.has("holders"), "the holders follow in the same row");
    assert_eq!(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with(" line "))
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
    assert!(shot.rows().iter().any(|r| r.starts_with(" line ")));

    // From 7 rows the one row is there, with a row of log; at 6 rows the log keeps the room.
    let model = opened(spec_view(), (80, 7), &log);
    let shot = render(&model, 80, 7)?;
    assert!(shot.has("state") && shot.has("https://"), "{}", shot.text());
    assert_eq!(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with(" line "))
            .count(),
        1
    );
    let model = opened(spec_view(), (80, 6), &log);
    let shot = render(&model, 80, 6)?;
    assert!(!shot.has("state"), "{}", shot.text());
    assert_eq!(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with(" line "))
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
        format!(
            " {}",
            wide_line.chars().skip(79).take(79).collect::<String>()
        ),
        "{}",
        shot.text()
    );
    assert_eq!(
        shot.row(3),
        format!(" {}", wide_line.chars().skip(158).collect::<String>())
    );
    assert_eq!(shot.row(4), " b");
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
    assert!(shot.has("running instances differ"), "{}", shot.text());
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
    v.runs[0].record.end = Some((at(1), unresolved_end("web", 2)));
    v
}

#[test]
fn failed_run_shows_text_and_hints_above_the_log() -> TestResult {
    let model = opened(failed_view(), (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    let message = shot.row_of("running instances differ from this checkout: web")?;
    let candidate = shot.row_of("differs in deps")?;
    let note = shot.row_of("s-00: \"note 0\"")?;
    let shared = shot.row_of("timeshare up web --shared")?;
    let here = shot.row_of("timeshare up web --here")?;
    let first_log = shot.row_of("line ")?;
    assert!(
        message < candidate
            && candidate < note
            && note < shared
            && shared < here
            && here < first_log,
        "{}",
        shot.text()
    );
    assert_eq!(
        shot.style_of("running instances differ")?.fg,
        Some(Color::Red)
    );
    assert_eq!(model.pane_size().1, pane_height(&shot));
    Ok(())
}

#[test]
fn each_line_of_a_failure_shows_once() -> TestResult {
    for (w, h) in [(124, 32), (80, 24)] {
        let model = opened(failed_view(), (w, h), &FakeLog::numbered(100));
        let shot = render(&model, w, h)?;
        for text in [
            "running instances differ from this checkout: web",
            "differs in deps",
            "s-01: \"note 1\"",
            "timeshare up web --shared",
            "timeshare up web --here",
        ] {
            assert_eq!(shot.count(text), 1, "{text} at {w}x{h}\n{}", shot.text());
        }
        assert!(!shot.has("timeshare: "), "no prefix of the command line");
        assert!(
            !shot.has("try:"),
            "the hints are listed once, without `try:`"
        );
    }
    Ok(())
}

#[test]
fn a_readiness_failure_over_a_log_drops_the_repeated_tail() -> TestResult {
    let mut v = failed_view();
    v.runs[0].record.end = Some((at(1), readiness_end("web", 20)));
    let model = opened(v, (80, 24), &FakeLog::numbered(100));
    let shot = render(&model, 80, 24)?;
    assert_eq!(
        shot.count("web did not become ready: timed out"),
        1,
        "{}",
        shot.text()
    );
    assert!(
        shot.has("a retry on another port may be running"),
        "{}",
        shot.text()
    );
    assert!(
        !shot.has("tail 0") && !shot.has("log:"),
        "the log is below: {}",
        shot.text()
    );
    assert_eq!(model.pane_size().1, pane_height(&shot));
    Ok(())
}

#[test]
fn a_long_failure_keeps_the_message_and_the_hints_when_it_is_cut() -> TestResult {
    let mut v = failed_view();
    v.runs[0].record.end = Some((at(1), unresolved_end("web", 20)));
    let model = opened(v, (80, 24), &FakeLog::numbered(100));
    let shot = render(&model, 80, 24)?;
    assert_eq!(shot.count("running instances differ"), 1, "{}", shot.text());
    assert_eq!(
        shot.count("timeshare up web --shared"),
        1,
        "{}",
        shot.text()
    );
    assert_eq!(shot.count("timeshare up web --here"), 1, "{}", shot.text());
    assert!(shot.has("…"), "the cut is shown: {}", shot.text());
    assert!(!shot.has("note 19"), "{}", shot.text());
    let here = shot.row_of("timeshare up web --here")?;
    let first_log = shot.row_of("line ")?;
    assert!(here < first_log, "{}", shot.text());
    let drawn = pane_height(&shot);
    assert_eq!(model.pane_size().1, drawn);
    assert!(drawn >= 6, "the log keeps half of its area: {drawn}");
    Ok(())
}

#[test]
fn a_failure_with_no_instance_gets_the_whole_area() -> TestResult {
    let mut model = planned_then_failed(readiness_end("web", 20), (80, 24));
    press(&mut model, KeyCode::Char('1'));
    let shot = render(&model, 80, 24)?;
    assert!(
        shot.has("did not become ready: timed out"),
        "{}",
        shot.text()
    );
    assert!(
        shot.has("log:") && shot.has("tail 0"),
        "no log below: keep the tail\n{}",
        shot.text()
    );
    assert!(
        shot.has("tail 15"),
        "more than half of the area: {}",
        shot.text()
    );
    Ok(())
}

/// A model where tab 1 is planned by a running run, which then ends with `end`.
fn planned_then_failed(end: DevRunEnd, size: (u16, u16)) -> Model {
    let running = view(
        HERE,
        &["web"],
        [],
        vec![run(HERE, &["web"], RunState::Running, vec![plan("web")])],
    );
    let mut model = model_of(running.clone(), size);
    assert_eq!(model.tabs().len(), 2, "the run plans a tab");
    let mut ended = running;
    ended.runs[0].state = RunState::Ended;
    ended.runs[0].record.end = Some((at(1), end));
    model.update(Msg::View(Ok(snapshot(ended))));
    model
}
fn pane_height(shot: &Shot) -> u16 {
    u16::try_from(
        shot.rows()
            .iter()
            .filter(|r| r.starts_with(" line "))
            .count(),
    )
    .unwrap_or(0)
}

#[test]
fn a_failed_run_with_no_instance_shows_the_failure_alone() -> TestResult {
    let mut model = planned_then_failed(unresolved_end("web", 2), (124, 32));
    press(&mut model, KeyCode::Char('1'));
    let shot = render(&model, 124, 32)?;
    assert_eq!(shot.count("running instances differ"), 1, "{}", shot.text());
    assert!(shot.has("timeshare up web --here"), "{}", shot.text());
    assert!(!shot.has("holders"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_readiness_failure_that_released_a_dependency_shows_each_line_once() -> TestResult {
    let end = failed_end(&AppError::Readiness {
        service: svc("web"),
        outcome: timeshare_domain::instance::ReadinessOutcome::TimedOut,
        log_tail: Vec::new(),
        released: vec![timeshare_app::error::Released {
            service: svc("api"),
            instance: InstanceId("demo.api.1.0".into()),
            stops_at: None,
            failed: false,
        }],
    });
    let mut model = planned_then_failed(end, (124, 32));
    press(&mut model, KeyCode::Char('1'));
    let shot = render(&model, 124, 32)?;
    assert_eq!(shot.count("web did not become ready"), 1, "{}", shot.text());
    assert_eq!(shot.count("api stays up"), 1, "{}", shot.text());
    Ok(())
}

#[test]
fn a_bare_message_of_a_plain_failure_shows_once() -> TestResult {
    // The text that `plain_failure` stores for a failed spawn has no `timeshare: ` prefix.
    let message = "cannot start the dev run: no such file";
    let end = DevRunEnd::Failed(DevRunFailure {
        code: "spawn".into(),
        exit_code: 1,
        message: message.into(),
        text: message.into(),
        hint_commands: Vec::new(),
    });
    let mut model = planned_then_failed(end, (124, 32));
    press(&mut model, KeyCode::Char('1'));
    let shot = render(&model, 124, 32)?;
    assert_eq!(shot.count(message), 1, "{}", shot.text());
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
        [80, 80, 43]
    );
    let letters: String = rows.iter().map(|r| r.trim_start()).collect();
    assert_eq!(letters, text);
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
    assert_eq!(shot.style_at(x, y).bg, Some(Color::Blue), "{}", shot.text());
    assert_eq!(
        shot.style_at(79, y).bg,
        Some(Color::Blue),
        "the row is filled"
    );
    assert_ne!(shot.style_of("beta")?.bg, Some(Color::Blue));
    let effects = press(&mut model, KeyCode::Down);
    serve(&mut model, &log, effects);
    let shot = render(&model, 80, 24)?;
    assert_eq!(shot.style_of("beta")?.bg, Some(Color::Blue));
    assert_ne!(shot.style_of("gamma")?.bg, Some(Color::Blue));
    Ok(())
}

#[test]
fn a_dark_gray_line_stays_readable_when_it_is_selected() -> TestResult {
    let log = lines(&["\x1b[90mquiet line", "other"]);
    let mut model = opened(spec_view(), (80, 24), &log);
    press(&mut model, KeyCode::Char('v'));
    let shot = render(&model, 80, 24)?;
    let style = shot.style_of("quiet")?;
    assert!(style.fg.is_some() && style.bg.is_some(), "{style:?}");
    assert_ne!(style.fg, style.bg, "{style:?}");
    assert_ne!(style.fg, Some(Color::DarkGray), "{style:?}");
    Ok(())
}

#[test]
fn the_current_match_stays_marked_in_a_selected_row() -> TestResult {
    let log = lines(&["needle here", "other"]);
    let mut model = opened(spec_view(), (80, 24), &log);
    press(&mut model, KeyCode::Char('/'));
    for c in "needle".chars() {
        press(&mut model, KeyCode::Char(c));
    }
    let effects = press(&mut model, KeyCode::Enter);
    answer(&mut model, &log, effects);
    press(&mut model, KeyCode::Char('v'));
    let shot = render(&model, 80, 24)?;
    assert_eq!(
        shot.style_of("needle")?.bg,
        Some(Color::Yellow),
        "{}",
        shot.text()
    );
    assert_eq!(shot.style_of("here")?.bg, Some(Color::Blue));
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
    let y = shot.row_of("state")?;
    assert!(shot.row(y).contains("stopped · gone"), "{}", shot.row(y));
    let (x, _) = shot.find("stopped · gone").ok_or("no state")?;
    assert_eq!(
        shot.style_at(x, y).fg,
        Some(Color::DarkGray),
        "{}",
        shot.text()
    );
    Ok(())
}
#[test]
fn a_gone_instance_shows_no_countdown() -> TestResult {
    let v = api_with(|r| {
        r.holders.clear();
        r.linger_left = Some(std::time::Duration::from_mins(3));
    });
    for (w, h) in [(80, 24), (124, 32)] {
        let mut model = opened(v.clone(), (w, h), &FakeLog::numbered(5));
        let mut without = v.clone();
        without.worktrees[0].instances.remove(0);
        model.update(Msg::View(Ok(snapshot(without))));
        let shot = render(&model, w, h)?;
        assert!(shot.has("stopped"), "{w}x{h}\n{}", shot.text());
        assert!(
            !shot.has("ends in") && !shot.has("stops in"),
            "{w}x{h}\n{}",
            shot.text()
        );
        assert!(!shot.has("ready"), "{w}x{h}\n{}", shot.text());
    }
    Ok(())
}

#[test]
fn the_bottom_panel_shows_how_long_an_instance_without_holders_lingers() -> TestResult {
    let v = api_with(|r| {
        r.holders.clear();
        r.linger_left = Some(std::time::Duration::from_mins(3));
    });
    for (w, h) in [(80, 24), (124, 32)] {
        let model = opened(v.clone(), (w, h), &FakeLog::numbered(5));
        let shot = render(&model, w, h)?;
        assert!(
            shot.has("no holders · stops in 3m"),
            "{w}x{h}\n{}",
            shot.text()
        );
    }
    Ok(())
}

#[test]
fn the_one_row_panel_ends_with_the_holders_cut_with_an_ellipsis() -> TestResult {
    let log = FakeLog::numbered(50);
    let model = opened(spec_view(), (80, 11), &log);
    let shot = render(&model, 80, 11)?;
    let row = shot.row(shot.row_of("state")?);
    assert!(row.contains("https://localhost:7078"), "{row}");
    assert!(row.contains("you@pts/3 live · 11h 58m left"), "{row}");
    assert!(row.ends_with('…'), "{row}");
    let model = opened(spec_view(), (109, 11), &log);
    let shot = render(&model, 109, 11)?;
    let row = shot.row(shot.row_of("state")?);
    assert!(row.contains("hold 22m left") && !row.contains('…'), "{row}");
    Ok(())
}

#[test]
fn the_url_is_never_clipped_without_a_sign() -> TestResult {
    let log = FakeLog::numbered(50);
    let model = opened(spec_view(), (60, 20), &log);
    let shot = render(&model, 60, 20)?;
    let row = shot.row(shot.row_of("https://localhost:7078")?);
    assert!(
        row.starts_with(" url"),
        "the url has a row of its own: {row}"
    );
    assert!(shot.has("state") && shot.has("holders"), "{}", shot.text());

    let url = format!("https://{}.example/", "x".repeat(90));
    let v = api_with(|r| r.instance.url = url.clone());
    let model = opened(v.clone(), (60, 20), &log);
    let shot = render(&model, 60, 20)?;
    assert!(
        shot.row(shot.row_of("https://xxx")?).ends_with('…'),
        "{}",
        shot.text()
    );
    // In the side panel it wraps, and every part is there.
    let model = opened(v, (124, 40), &log);
    let shot = render(&model, 124, 40)?;
    let panel: String = shot
        .rows()
        .iter()
        .filter_map(|r| r.split_once('│').map(|(_, rest)| rest.trim().to_owned()))
        .collect();
    assert!(panel.replace(' ', "").contains(&url), "{panel}");
    assert!(!panel.contains('…'));
    Ok(())
}

#[test]
fn the_side_panel_cuts_the_holders_with_a_count() -> TestResult {
    let v = api_with(|r| {
        r.holders = (0..12)
            .map(|i| {
                holder(
                    &format!("h{i:02}"),
                    HolderKind::Agent,
                    Liveness::Live,
                    false,
                )
            })
            .collect();
    });
    let model = opened(v, (124, 22), &FakeLog::numbered(5));
    let shot = render(&model, 124, 22)?;
    let shown = shot
        .rows()
        .iter()
        .filter(|r| r.contains("│ h0") || r.contains("│ h1"))
        .count();
    let row = shot.row(shot.row_of(" more")?);
    let more: usize = row
        .split('+')
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("no count in {row}"))?;
    assert!(
        shown > 0 && shown + more == 12,
        "{shown} + {more}\n{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn newlines_and_controls_in_the_texts_become_spaces() -> TestResult {
    let v = api_with(|r| {
        r.holders[1].line.label = "bad\nlabel".into();
        r.holders[1].line.note = Some("two\nlines\x1b[31m".into());
        r.instance.branch = Some("feat\nbranch".into());
    });
    let model = opened(v, (124, 40), &FakeLog::numbered(5));
    let shot = render(&model, 124, 40)?;
    for text in ["bad label", "\"two lines [31m\"", "feat branch"] {
        assert!(shot.has(text), "{text}\n{}", shot.text());
    }
    Ok(())
}

#[test]
fn a_cluster_of_several_characters_is_one_unit_at_the_edge() -> TestResult {
    let line = "❤\u{fe0f}".repeat(20);
    // 31 columns: 15 hearts of two cells fit in a row, nothing is cut in two.
    let model = opened(spec_view(), (31, 24), &lines(&[&line]));
    let shot = render(&model, 31, 24)?;
    let total: usize = shot
        .rows()
        .iter()
        .map(|r| r.matches("❤\u{fe0f}").count())
        .sum();
    assert_eq!(total, 20, "{}", shot.text());
    Ok(())
}

#[test]
fn a_dark_gray_line_stays_readable_with_a_search_too() -> TestResult {
    let log = lines(&["\x1b[90mquiet needle", "other"]);
    let mut model = opened(spec_view(), (80, 24), &log);
    press(&mut model, KeyCode::Char('/'));
    for c in "needle".chars() {
        press(&mut model, KeyCode::Char(c));
    }
    let effects = press(&mut model, KeyCode::Enter);
    answer(&mut model, &log, effects);
    press(&mut model, KeyCode::Char('v'));
    let shot = render(&model, 80, 24)?;
    let style = shot.style_of("quiet")?;
    assert_eq!(
        (style.fg, style.bg),
        (Some(Color::White), Some(Color::Blue)),
        "{style:?}"
    );
    Ok(())
}

#[test]
fn a_failed_run_of_another_checkout_is_not_the_failure_of_this_tab() -> TestResult {
    let mut v = failed_view();
    v.runs[0].record.checkout = std::path::PathBuf::from("/work/elsewhere");
    let model = opened(v, (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    assert!(!shot.has("timeshare up web --here"), "{}", shot.text());
    assert_eq!(
        model.pane_size(),
        super::super::pane_size((124, 32), true, None)
    );
    Ok(())
}

#[test]
fn the_full_bottom_panel_leaves_half_of_a_small_body_to_the_log() -> TestResult {
    let model = opened(spec_view(), (80, 12), &FakeLog::numbered(100));
    let shot = render(&model, 80, 12)?;
    let log_rows = shot
        .rows()
        .iter()
        .filter(|r| r.starts_with(" line "))
        .count();
    assert_eq!(log_rows, 4, "{}", shot.text());
    Ok(())
}

#[test]
fn a_failure_older_than_the_ready_instance_takes_no_rows_from_the_log() -> TestResult {
    let mut v = failed_view();
    v.worktrees[0].instances[0].instance.started_at = at(5);
    let model = opened(v, (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    assert!(
        !shot.has("running instances differ") && !shot.has("timeshare up web"),
        "{}",
        shot.text()
    );
    assert_eq!(
        model.pane_size(),
        super::super::pane_size((124, 32), true, None)
    );
    Ok(())
}

#[test]
fn a_run_that_ended_ok_shows_no_failure_on_the_tab() -> TestResult {
    let mut v = failed_view();
    v.runs[0].record.end = Some((at(1), DevRunEnd::Succeeded));
    let model = opened(v, (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    assert!(
        !shot.has("running instances differ") && !shot.has("timeshare up web"),
        "{}",
        shot.text()
    );
    assert_eq!(
        model.pane_size(),
        super::super::pane_size((124, 32), true, None)
    );
    Ok(())
}

fn failure_of_end(end: DevRunEnd) -> TestResult<DevRunFailure> {
    match end {
        DevRunEnd::Failed(f) => Ok(f),
        DevRunEnd::Succeeded | DevRunEnd::Cancelled => Err("not a failure".into()),
    }
}

fn row_texts(lines: &[ratatui::text::Line<'_>]) -> Vec<String> {
    lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn a_multi_line_message_is_shown_once_and_without_the_command_prefix() -> TestResult {
    let end = failed_end(&AppError::Usage("one\ntwo".into()));
    let mut v = failed_view();
    v.runs[0].record.end = Some((at(1), end));
    let model = opened(v, (124, 32), &FakeLog::numbered(100));
    let shot = render(&model, 124, 32)?;
    assert_eq!(shot.count("one two"), 1, "{}", shot.text());
    assert_eq!(shot.count("two"), 1, "{}", shot.text());
    assert!(!shot.has("timeshare: "), "{}", shot.text());
    Ok(())
}

#[test]
fn a_cut_failure_block_always_ends_with_an_ellipsis() -> TestResult {
    let failure = failure_of_end(unresolved_end("web", 6))?;
    let whole = failure_lines(&failure, 80, 100, true);
    let total = whole.len();
    assert!(
        !row_texts(&whole).last().is_some_and(|l| l.ends_with('…')),
        "nothing is cut"
    );
    for cap in 1..total {
        let lines = failure_lines(&failure, 80, cap, true);
        let texts = row_texts(&lines);
        assert!(lines.len() <= cap, "cap {cap}: {texts:?}");
        assert!(
            texts.last().is_some_and(|l| l.ends_with('…')),
            "cap {cap}: {texts:?}"
        );
    }
    // The message needs more rows than there are.
    let long = failure_of_end(failed_end(&AppError::Usage("word ".repeat(60))))?;
    for cap in 1..4 {
        let texts = row_texts(&failure_lines(&long, 40, cap, true));
        assert!(
            texts.last().is_some_and(|l| l.ends_with('…')),
            "cap {cap}: {texts:?}"
        );
    }
    Ok(())
}

#[test]
fn the_message_and_the_hints_stay_when_the_block_is_cut() -> TestResult {
    let failure = failure_of_end(unresolved_end("web", 6))?;
    let texts = row_texts(&failure_lines(&failure, 80, 5, true));
    assert!(
        texts[0].starts_with("running instances differ"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|l| l.contains("--shared")), "{texts:?}");
    assert!(texts.iter().any(|l| l.contains("--here")), "{texts:?}");
    assert_eq!(
        texts.last().map(String::as_str),
        Some("…"),
        "the sign has its own row: {texts:?}"
    );
    assert!(
        texts.contains(&"  timeshare up web --here".to_owned()),
        "{texts:?}"
    );
    Ok(())
}

#[test]
fn a_left_cell_never_touches_the_right_label() -> TestResult {
    // 54 columns: half is 27, and `you  ◆ you started it` is 27 cells wide.
    let model = opened(spec_view(), (54, 24), &FakeLog::numbered(100));
    let shot = render(&model, 54, 24)?;
    assert!(shot.has("you started it"), "{}", shot.text());
    assert!(!shot.text().contains("itbranch"), "{}", shot.text());
    Ok(())
}

fn rendered_log_rows(model: &Model, shot: &Shot, w: u16, h: u16) -> usize {
    let screen = super::super::areas((w, h));
    let index = model.selected();
    let log = super::areas(
        screen.body,
        h,
        model.tabs().row(index).is_some(),
        model.failure_of(index),
    )
    .log;
    (log.top()..log.bottom())
        .filter(|y| {
            (log.left()..log.right()).any(|x| {
                shot.buffer
                    .cell((x, *y))
                    .is_some_and(|c| c.symbol().trim() != "")
            })
        })
        .count()
}

#[test]
fn a_search_inside_a_cluster_draws_the_rows_the_model_counted() -> TestResult {
    let cases: [(String, &str); 5] = [
        ("⚠\u{fe0f}".repeat(20), "⚠"),
        ("1\u{fe0f}\u{20e3}".repeat(20), "1"),
        ("👩\u{200d}💻".repeat(20), "👩"),
        (
            format!("{}x{}", "👩\u{200d}💻".repeat(29), "👩\u{200d}💻"),
            "👩",
        ),
        (format!("{}x{}", "⚠\u{fe0f}".repeat(30), "⚠\u{fe0f}"), "⚠"),
    ];
    for (text, needle) in &cases {
        let log = lines(&[text]);
        let mut model = opened(spec_view(), (31, 24), &log);
        let before = render(&model, 31, 24)?;
        let expected = rendered_log_rows(&model, &before, 31, 24);
        press(&mut model, KeyCode::Char('/'));
        for c in needle.chars() {
            press(&mut model, KeyCode::Char(c));
        }
        let effects = press(&mut model, KeyCode::Enter);
        answer(&mut model, &log, effects);
        let shot = render(&model, 31, 24)?;
        assert_eq!(
            rendered_log_rows(&model, &shot, 31, 24),
            expected,
            "{needle} in {text}\n{}",
            shot.text()
        );
        press(&mut model, KeyCode::Char('v'));
        let shot = render(&model, 31, 24)?;
        assert_eq!(
            rendered_log_rows(&model, &shot, 31, 24),
            expected,
            "selected: {needle} in {text}"
        );
    }
    Ok(())
}

/// The column of the first cell of every row that holds `needle`.
fn columns_of(shot: &Shot, needle: &str) -> Vec<u16> {
    shot.find_all(needle).into_iter().map(|(x, _)| x).collect()
}

#[test]
fn the_log_the_failure_the_panel_and_the_footer_start_in_column_one() -> TestResult {
    for (w, h) in [(124, 32), (80, 24)] {
        let model = opened(failed_view(), (w, h), &FakeLog::numbered(100));
        let shot = render(&model, w, h)?;
        assert_eq!(columns_of(&shot, "line 9").first(), Some(&1), "{w}x{h}");
        for needle in [
            "running instances differ from this checkout: web",
            "←→ 0-9 tabs",
        ] {
            assert_eq!(
                columns_of(&shot, needle).first(),
                Some(&1),
                "{needle} at {w}x{h}\n{}",
                shot.text()
            );
        }
        // Every row of the body leaves column 0 blank, except the rules.
        for y in 2..h - 1 {
            let row = shot.row(y);
            let first = row.chars().next();
            assert!(
                matches!(first, None | Some(' ' | '─')),
                "row {y} at {w}x{h}: {row}"
            );
        }
    }
    let model = opened(spec_view(), (80, 24), &FakeLog::numbered(100));
    let shot = render(&model, 80, 24)?;
    for label in ["state", "holders"] {
        assert_eq!(
            columns_of(&shot, label).first(),
            Some(&1),
            "{label}\n{}",
            shot.text()
        );
    }
    Ok(())
}

#[test]
fn the_holders_of_the_side_panel_use_the_value_column() -> TestResult {
    let v = api_with(|r| {
        r.holders[1].line.note = Some("testing the map stream with a long note".into());
        r.holders[1].line.mismatch = Some(vec![
            "api".into(),
            "config".into(),
            "dependencies".into(),
            "something-long".into(),
        ]);
    });
    let model = opened(v, (124, 40), &FakeLog::numbered(5));
    let shot = render(&model, 124, 40)?;
    let (value, _) = shot.find("ready").ok_or("no state value")?;
    let (label, _) = shot.find("state").ok_or("no state label")?;
    let (holders, heading_row) = shot.find("holders").ok_or("no heading")?;
    assert_eq!(holders, label, "the heading is at the label column");
    let above: String = shot
        .row(heading_row - 1)
        .chars()
        .skip(usize::from(label))
        .collect();
    assert!(
        above.trim().is_empty(),
        "a blank row above the heading\n{}",
        shot.text()
    );
    assert!(
        shot.style_of("holders")?
            .add_modifier
            .contains(Modifier::DIM),
        "dim like a header of Home"
    );
    let cb = shot.row_of("s-cb87")?;
    let (status, _) = shot.find("live · hold 22m left").ok_or("no status")?;
    assert_eq!(status, value, "the status is at the value column");
    let first_row = usize::from(cb) + 1;
    let rows = shot.rows();
    // The note and the differs list wrap, and every row keeps the value column.
    let mut seen = 0;
    for row in rows.iter().skip(first_row).take(6) {
        let cells: Vec<char> = row.chars().collect();
        let start = usize::from(value);
        if cells.iter().take(start).any(|c| *c != ' ' && *c != '│') {
            break;
        }
        if cells.iter().skip(start).all(|c| *c == ' ') {
            break;
        }
        assert_eq!(cells.get(start - 1), Some(&' '), "{row}");
        assert_ne!(cells.get(start), Some(&' '), "{row}");
        seen += 1;
    }
    assert!(
        seen >= 3,
        "the note and the list wrap over rows\n{}",
        shot.text()
    );
    assert!(shot.has("differs: api"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_holder_label_with_control_characters_is_cleaned_before_it_is_padded() -> TestResult {
    let v = api_with(|r| {
        r.holders[1].line.label = "s-ab\ncd\x1b[0m".into();
        r.holders[1].line.note = Some("n".into());
    });
    let model = opened(v, (124, 40), &FakeLog::numbered(5));
    let shot = render(&model, 124, 40)?;
    let (value, _) = shot.find("ready").ok_or("no state value")?;
    let row = shot.row_of("s-ab cd")?;
    let (status, _) = shot
        .find_all("live · hold 22m")
        .into_iter()
        .find(|(_, y)| *y == row)
        .ok_or("no status on the row of the holder")?;
    assert_eq!(status, value, "{}", shot.text());
    let (note, _) = shot
        .find_all("\"n\"")
        .into_iter()
        .find(|(_, y)| *y == row + 1)
        .ok_or("the note is not below")?;
    assert_eq!(note, value, "{}", shot.text());
    Ok(())
}
