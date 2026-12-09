use super::*;
use crate::view::ui::text::width;
use timeshare_app::testing::TestResult;
use timeshare_domain::dev_run::DevRunVerb;

fn look(columns: usize) -> Look {
    Look {
        rich: true,
        color: false,
        width: columns,
    }
}

fn name(s: &str) -> ServiceName {
    ServiceName(s.into())
}

fn id(service: &str) -> InstanceId {
    InstanceId(format!("demo.{service}.1.0"))
}

fn plan(board: &Board) {
    board
        .planned(&[
            (name("api"), vec![]),
            (name("web"), vec![name("api")]),
            (name("worker"), vec![name("api"), name("web")]),
        ])
        .ok();
}

fn step(service: &str, url: &str) -> CommittedStep {
    CommittedStep {
        service: name(service),
        instance: id(service),
        url: url.into(),
        branch: None,
        action: UpAction::Started,
        started_by: None,
    }
}

fn tick(frame: usize, elapsed: Duration, columns: usize) -> Tick {
    Tick {
        frame,
        elapsed,
        width: columns,
        rows: 24,
    }
}

fn texts(lines: &[Line], columns: usize) -> Vec<String> {
    lines.iter().map(|l| l.render(&look(columns))).collect()
}

/// api is ready after 4.3 s, web has run for 12 s, worker waits.
fn mid_run(columns: usize) -> (Vec<String>, Instant) {
    let start = Instant::now();
    let board = Board::new();
    plan(&board);
    board.commit(
        ("api", &id("api")),
        "http://localhost:7078",
        "started",
        start,
    );
    board.settle(
        "api",
        ReadinessOutcome::Answered,
        None,
        start + Duration::from_millis(4300),
    );
    let at = start + Duration::from_millis(4300);
    board.commit(("web", &id("web")), "http://localhost:5199", "started", at);
    board.set_log("web", Some("vite: pre-bundling dependencies".into()));
    let now = at + Duration::from_secs(12);
    let lines = rows_lines(&board.rows(), 2, columns, now);
    (texts(&lines, columns), now)
}

#[test]
fn rows_at_120_columns_have_every_column() {
    let (rows, _) = mid_run(120);
    assert_eq!(
        rows,
        [
            "  ✔ api     ready     http://localhost:7078  started  4.3s",
            "  ⠹ web     starting  http://localhost:5199           12s",
            "    │ vite: pre-bundling dependencies",
            "  ○ worker  waits for api, web",
        ]
    );
}

#[test]
fn rows_at_80_columns_still_have_every_column() {
    let (rows, _) = mid_run(80);
    assert!(rows[0].contains("started  4.3s"), "{rows:?}");
    assert!(rows[1].ends_with("12s"), "{rows:?}");
}

#[test]
fn rows_at_40_columns_drop_the_action_then_the_state_word_then_the_time() {
    let (rows, _) = mid_run(50);
    assert_eq!(rows[0], "  ✔ api     ready     http://localhost:7078  4.3s");
    let (rows, _) = mid_run(40);
    assert_eq!(rows[0], "  ✔ api     http://localhost:7078  4.3s");
    assert_eq!(rows[1], "  ⠹ web     http://localhost:5199  12s");
    let (rows, _) = mid_run(34);
    assert_eq!(rows[0], "  ✔ api     http://localhost:7078");
}

#[test]
fn no_row_is_wider_than_the_terminal_at_any_width() {
    // The area clips a row one column short of the terminal: a row that fits there loses
    // nothing.
    for columns in [40, 50, 80, 120] {
        let (rows, _) = mid_run(columns);
        for row in &rows {
            assert!(width(row) < columns, "{columns}: {row:?}");
        }
    }
    for columns in [1, 2, 8, 20, 30] {
        let (rows, _) = mid_run(columns);
        for row in &rows {
            assert!(width(row) <= columns, "{columns}: {row:?}");
        }
    }
}

#[test]
fn a_starting_row_always_has_its_log_row_so_the_area_keeps_its_height() {
    let start = Instant::now();
    let board = Board::new();
    board.plan(&[("web".into(), vec![])]);
    board.commit(("web", &id("web")), "http://localhost:1", "started", start);
    let before = rows_lines(&board.rows(), 0, 80, start).len();
    board.set_log("web", Some("listening".into()));
    let after = rows_lines(&board.rows(), 0, 80, start).len();
    assert_eq!((before, after), (2, 2));
}

#[test]
fn the_log_row_shows_the_last_line_with_text_and_cleans_it() {
    let lines = [
        "old".to_owned(),
        "  last one  ".to_owned(),
        "  ".to_owned(),
        String::new(),
    ];
    assert_eq!(last_text(lines.to_vec()).as_deref(), Some("last one"));
    assert_eq!(last_text(vec![String::new(), " ".into()]), None);
    let start = Instant::now();
    let board = Board::new();
    board.commit(("web", &id("web")), "http://localhost:1", "started", start);
    board.set_log("web", Some("\x1b[31mred\x07 text\x1b[0m".into()));
    let rows = texts(&rows_lines(&board.rows(), 0, 80, start), 80);
    assert!(rows[1].contains("│ "), "{rows:?}");
    assert!(
        !rows[1].contains('\x1b') && !rows[1].contains('\x07'),
        "{rows:?}"
    );
}

#[test]
fn a_log_that_cannot_be_read_keeps_the_last_line() {
    let start = Instant::now();
    let board = Board::new();
    board.commit(("web", &id("web")), "http://localhost:1", "started", start);
    board.set_log("web", Some("first".into()));
    board.set_log("web", None);
    let rows = texts(&rows_lines(&board.rows(), 0, 80, start), 80);
    assert!(rows[1].contains("first"), "{rows:?}");
}

#[test]
fn a_log_is_read_at_most_every_500_ms_for_each_starting_instance() {
    let start = Instant::now();
    let board = Board::new();
    plan(&board);
    board.commit(("api", &id("api")), "http://a", "started", start);
    board.commit(("web", &id("web")), "http://w", "started", start);
    let due = |at: Duration| board.due_logs(start + at).len();
    assert_eq!(due(Duration::from_millis(0)), 2);
    assert_eq!(due(Duration::from_millis(100)), 0);
    assert_eq!(due(Duration::from_millis(499)), 0);
    assert_eq!(due(Duration::from_millis(500)), 2);
    board.settle(
        "api",
        ReadinessOutcome::Answered,
        None,
        start + Duration::from_secs(1),
    );
    assert_eq!(due(Duration::from_millis(1000)), 1);
}

#[test]
fn before_the_plan_there_is_one_spinner_row_with_the_label() {
    let board = Board::new();
    let rows = texts(
        &board.lines(
            "Resolving services",
            &tick(3, Duration::ZERO, 80),
            Instant::now(),
        ),
        80,
    );
    assert_eq!(rows, ["  ⠸ Resolving services"]);
    let later = tick(3, Duration::from_secs(5), 80);
    let rows = texts(
        &board.lines("Resolving services", &later, Instant::now()),
        80,
    );
    assert_eq!(rows, ["  ⠸ Resolving services  5s"]);
}

#[test]
fn a_failed_service_is_a_cross_and_its_outcome() {
    let start = Instant::now();
    let board = Board::new();
    board.commit(("api", &id("api")), "http://a", "started", start);
    board.settle(
        "api",
        ReadinessOutcome::Exited { code: Some(3) },
        None,
        start + Duration::from_secs(2),
    );
    let rows = texts(&rows_lines(&board.rows(), 0, 80, start), 80);
    assert!(rows[0].starts_with("  ✖ api"), "{rows:?}");
    assert!(rows[0].contains("exited"), "{rows:?}");
}

#[test]
fn a_listening_service_is_a_warning_mark() {
    let start = Instant::now();
    let board = Board::new();
    board.commit(("api", &id("api")), "http://a", "joined", start);
    board.settle(
        "api",
        ReadinessOutcome::Listening,
        None,
        start + Duration::from_secs(2),
    );
    let rows = texts(&rows_lines(&board.rows(), 0, 80, start), 80);
    assert!(rows[0].starts_with("  ! api"), "{rows:?}");
    assert!(rows[0].contains("listening"), "{rows:?}");
}

#[test]
fn a_service_that_was_ready_at_once_has_no_time() -> TestResult {
    let start = Instant::now();
    let board = Board::new();
    board.committed(&step("api", "http://a"))?;
    board.ready(&name("api"), ReadinessOutcome::Answered)?;
    let rows = board.rows();
    assert!(took_of(&rows).is_empty(), "{rows:?}");
    board.settle(
        "api",
        ReadinessOutcome::Answered,
        Some(Duration::from_millis(2300)),
        start,
    );
    assert_eq!(
        took_of(&board.rows()).get("api"),
        Some(&Duration::from_millis(2300))
    );
    Ok(())
}

#[test]
fn the_observer_follows_up_and_is_never_cancelled() -> TestResult {
    let board = Board::new();
    plan(&board);
    assert_eq!(board.rows().len(), 3);
    board.committed(&step("api", "http://a"))?;
    assert!(matches!(board.rows()[0].stage, Stage::Starting { .. }));
    board.ready(&name("api"), ReadinessOutcome::Answered)?;
    assert!(matches!(board.rows()[0].stage, Stage::Done { .. }));
    assert!(!board.cancelled()?);
    Ok(())
}

#[test]
fn a_dev_run_feeds_the_same_rows() {
    let board = Board::new();
    let now = Instant::now();
    let line = |service: &str, step: DevRunStep| DevRunLine {
        service: name(service),
        step,
    };
    board.apply(&line("api", DevRunStep::Planned { waits_for: vec![] }), now);
    board.apply(
        &line(
            "web",
            DevRunStep::Planned {
                waits_for: vec![name("api")],
            },
        ),
        now,
    );
    board.apply(
        &line(
            "api",
            DevRunStep::Committed {
                instance: id("api"),
                url: "http://a".into(),
                branch: None,
                verb: DevRunVerb::Joined,
                started_by: None,
            },
        ),
        now,
    );
    board.apply(
        &line(
            "api",
            DevRunStep::Ready {
                instance: id("api"),
                outcome: ReadinessOutcome::Answered,
                after_ms: 2500,
            },
        ),
        now,
    );
    let rows = board.rows();
    assert_eq!(rows[1].waits_for, ["api"]);
    assert_eq!(
        took_of(&rows).get("api"),
        Some(&Duration::from_millis(2500))
    );
    assert!(
        matches!(
            &rows[0].stage,
            Stage::Done {
                action: "joined",
                ..
            }
        ),
        "{rows:?}"
    );
    assert_eq!(rows[1].stage, Stage::Pending);
}

#[test]
fn a_held_row_says_what_it_waits_for_until_it_is_ready() -> TestResult {
    let board = Board::new();
    plan(&board);
    board.committed(&step("api", "http://a"))?;
    board.committed(&step("web", "http://w"))?;
    board.waiting(&name("web"), &[name("api"), name("db")])?;

    let rows = texts(&rows_lines(&board.rows(), 2, 80, Instant::now()), 80);

    assert!(
        rows.iter().any(|r| r == "  ⠹ web     waiting for api, db"),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("worker  waits for api, web")),
        "a planned row still says waits: {rows:?}"
    );
    board.ready(&name("web"), ReadinessOutcome::Answered)?;
    assert_eq!(board.rows()[1].waiting_for, None);
    let done = texts(&rows_lines(&board.rows(), 2, 80, Instant::now()), 80);
    assert!(!done.iter().any(|r| r.contains("waiting")), "{done:?}");
    Ok(())
}

#[test]
fn a_held_row_with_no_names_does_not_dangle() -> TestResult {
    let board = Board::new();
    board.committed(&step("web", "http://w"))?;
    board.waiting(&name("web"), &[])?;

    let rows = texts(&rows_lines(&board.rows(), 2, 80, Instant::now()), 80);

    assert!(rows[0].ends_with("web  waiting"), "{rows:?}");
    Ok(())
}

#[test]
fn a_held_row_keeps_the_height_of_a_starting_row_and_ends_when_the_hold_does() -> TestResult {
    let board = Board::new();
    board.committed(&step("web", "http://w"))?;
    board.waiting(&name("web"), &[name("api")])?;
    let held = rows_lines(&board.rows(), 0, 80, Instant::now());
    assert_eq!(held.len(), 2);
    assert!(board.held("web"));
    board.release("web");
    assert!(!board.held("web"));
    let launched = rows_lines(&board.rows(), 0, 80, Instant::now());
    assert_eq!(launched.len(), 2);
    assert!(texts(&launched, 80)[0].contains("starting"));
    Ok(())
}

#[test]
fn a_dev_run_line_that_waits_feeds_the_held_row() {
    let board = Board::new();
    let now = Instant::now();
    let line = |step: DevRunStep| DevRunLine {
        service: name("web"),
        step,
    };
    board.apply(&line(DevRunStep::Planned { waits_for: vec![] }), now);
    board.apply(
        &line(DevRunStep::Committed {
            instance: id("web"),
            url: "http://w".into(),
            branch: None,
            verb: DevRunVerb::Started,
            started_by: None,
        }),
        now,
    );
    board.apply(
        &line(DevRunStep::Waiting {
            waits_for: vec![name("api")],
        }),
        now,
    );
    assert_eq!(board.rows()[0].waiting_for, Some(vec!["api".to_owned()]));
    assert_eq!(board.rows()[0].waits_for, Vec::<String>::new());
}

#[test]
fn a_reconnect_is_told_as_reconnected() {
    assert_eq!(
        action_word(&UpAction::Reconnected { despite: None }),
        "reconnected"
    );
    assert_eq!(action_word(&UpAction::Restarted), "restarted");
}

#[test]
fn times_read_as_tenths_then_minutes() {
    assert_eq!(took_text(Duration::from_millis(4350)), "4.4s");
    assert_eq!(took_text(Duration::from_millis(4349)), "4.3s");
    assert_eq!(took_text(Duration::from_millis(59_960)), "1m 00s");
    assert_eq!(took_text(Duration::from_secs(65)), "1m 05s");
    assert_eq!(clock_text(Duration::from_millis(12_900)), "12s");
    assert_eq!(clock_text(Duration::from_secs(125)), "2m 05s");
}

#[test]
fn the_note_of_a_service_is_who_started_a_joined_instance_else_the_branch() -> TestResult {
    let board = Board::new();
    let joined = CommittedStep {
        action: UpAction::Joined,
        started_by: Some("s-ab12".into()),
        branch: Some("main".into()),
        ..step("api", "http://a")
    };
    board.committed(&joined)?;
    let started = CommittedStep {
        branch: Some("feature".into()),
        started_by: Some("ignored".into()),
        ..step("web", "http://w")
    };
    board.committed(&started)?;
    let notes: Vec<Option<String>> = board.rows().into_iter().map(|r| r.note).collect();
    assert_eq!(
        notes,
        [
            Some("started by s-ab12".to_owned()),
            Some("feature".to_owned())
        ]
    );
    Ok(())
}

#[test]
fn a_dev_run_line_keeps_the_note_too() {
    let board = Board::new();
    board.apply(
        &DevRunLine {
            service: name("api"),
            step: DevRunStep::Committed {
                instance: id("api"),
                url: "http://a".into(),
                branch: Some("main".into()),
                verb: DevRunVerb::Started,
                started_by: None,
            },
        },
        Instant::now(),
    );
    assert_eq!(board.rows()[0].note.as_deref(), Some("main"));
}

fn many(done: usize, starting: usize, pending: usize) -> Board {
    let start = Instant::now();
    let board = Board::new();
    let names: Vec<String> = (0..done + starting + pending)
        .map(|n| format!("s{n}"))
        .collect();
    for (n, service) in names.iter().enumerate() {
        board.plan(&[(service.clone(), vec![])]);
        if n < done + starting {
            board.commit((service, &id(service)), "http://x", "started", start);
        }
        if n < done {
            board.settle(service, ReadinessOutcome::Answered, None, start);
        }
    }
    board
}

#[test]
fn a_terminal_that_is_too_short_loses_finished_rows_first_and_says_how_many() {
    let board = many(3, 1, 2);
    let now = Instant::now();
    let rows = |height: usize| -> Vec<String> {
        let t = Tick {
            rows: height,
            ..tick(0, Duration::ZERO, 80)
        };
        texts(&rows_fitted(&board.rows(), &t, now), 80)
    };
    // 3 done + 1 starting (2 rows) + 2 pending = 7 rows: fits in 8 (a row is kept free).
    assert_eq!(rows(8).len(), 7);
    let six = rows(6);
    assert!(
        six.iter()
            .any(|r| r.contains("s3") && r.contains("starting")),
        "{six:?}"
    );
    assert!(
        six.iter().any(|r| r.contains("s4")) && six.iter().any(|r| r.contains("s5")),
        "{six:?}"
    );
    assert!(!six.iter().any(|r| r.contains("s0")), "{six:?}");
    assert_eq!(six.last().map(String::as_str), Some("  +3 more"), "{six:?}");
    let four = rows(4);
    assert!(four.iter().any(|r| r.contains("starting")), "{four:?}");
    assert!(four.len() <= 3, "{four:?}");
    assert!(four.last().is_some_and(|r| r.contains("more")), "{four:?}");
}

#[test]
fn a_wait_of_half_a_second_or_less_is_not_shown_as_in_the_plain_lines() {
    let start = Instant::now();
    let board = Board::new();
    for (service, ms) in [("a", 500), ("b", 501)] {
        board.commit((service, &id(service)), "http://x", "started", start);
        board.settle(
            service,
            ReadinessOutcome::Answered,
            None,
            start + Duration::from_millis(ms),
        );
    }
    let took = took_of(&board.rows());
    assert_eq!(took.keys().map(String::as_str).collect::<Vec<_>>(), ["b"]);
}
