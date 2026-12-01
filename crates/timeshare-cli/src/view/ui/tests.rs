use super::support::*;
use super::*;
use crate::view::fixtures::*;
use crate::view::model::Msg;
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use proptest::prelude::*;
use timeshare_app::error::AppError;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_app::usecases::project_view::{Relation, RunState};
use timeshare_domain::dev_run::DevRunEnd;
use timeshare_domain::resolution::Mode as ResolveMode;

#[test]
fn first_frame_without_data_shows_home_and_loading() -> TestResult {
    let model = Model::new((80, 24), at(0));
    let shot = render(&model, 80, 24)?;
    assert!(shot.has("0 Home"), "{}", shot.text());
    assert!(shot.has("loading…"), "{}", shot.text());
    assert!(shot.has("q quit · ^Q leave + quit"), "{}", shot.text());
    Ok(())
}

#[test]
fn the_screen_is_a_tab_bar_a_rule_the_body_a_rule_and_the_footer() {
    let a = areas((80, 24));
    assert_eq!((a.tabs.y, a.tabs.height), (0, 1));
    assert_eq!((a.top_rule.y, a.top_rule.height), (1, 1));
    assert_eq!((a.body.y, a.body.height), (2, 20));
    assert_eq!((a.bottom_rule.y, a.bottom_rule.height), (22, 1));
    assert_eq!((a.footer.y, a.footer.height), (23, 1));
    assert_eq!(a.body.width, 80);
}

fn view_with_instance() -> timeshare_app::usecases::project_view::ProjectView {
    spec_view()
}

#[test]
fn panel_is_right_at_110_and_bottom_at_109() -> TestResult {
    let log = FakeLog::numbered(100);
    let mut wide = model_of(view_with_instance(), (110, 30));
    open(&mut wide, 1, &log);
    let shot = render(&wide, 110, 30)?;
    let (x, y) = shot.find("state").ok_or("no state label")?;
    assert!(
        x >= 110 - SIDE_PANEL_MIN / 3,
        "the panel is at the right: {x}\n{}",
        shot.text()
    );
    assert!(y < 8, "the panel starts at the top of the body: {y}");

    let mut narrow = model_of(view_with_instance(), (109, 30));
    open(&mut narrow, 1, &log);
    let shot = render(&narrow, 109, 30)?;
    let (x, y) = shot.find("state").ok_or("no state label")?;
    assert!(
        x < 5,
        "the panel is at the bottom, from the left: {x}\n{}",
        shot.text()
    );
    assert!(y > 20, "below the log: {y}");
    Ok(())
}

#[test]
fn the_side_panel_has_a_rule_to_its_left_and_the_bottom_panel_above() -> TestResult {
    let log = FakeLog::numbered(100);
    let mut wide = model_of(view_with_instance(), (124, 30));
    open(&mut wide, 1, &log);
    let shot = render(&wide, 124, 30)?;
    let (x, y) = shot.find("│").ok_or("no vertical rule")?;
    assert_eq!(x, 124 - 38, "{}", shot.text());
    assert!(y >= 2);
    let mut narrow = model_of(view_with_instance(), (80, 30));
    open(&mut narrow, 1, &log);
    let shot = render(&narrow, 80, 30)?;
    let (_, y) = shot.find("state").ok_or("no state label")?;
    assert!(shot.row(y - 1).starts_with("──"), "{}", shot.text());
    Ok(())
}

/// The rows that show a log line, and the last of them.
fn log_rows(shot: &Shot) -> Vec<String> {
    shot.rows()
        .into_iter()
        .filter(|row| row.starts_with(" line "))
        .collect()
}

#[test]
fn the_model_and_the_screen_agree_on_the_log_area() -> TestResult {
    let log = FakeLog::numbered(300);
    for (w, h) in [
        (124, 32),
        (110, 30),
        (109, 30),
        (80, 24),
        (80, 11),
        (60, 8),
        (40, 5),
    ] {
        let mut model = model_of(view_with_instance(), (w, h));
        open(&mut model, 1, &log);
        let (pane_w, pane_h) = model.pane_size();
        let shot = render(&model, w, h)?;
        let rows = log_rows(&shot);
        assert_eq!(rows.len(), usize::from(pane_h), "{w}x{h}\n{}", shot.text());
        let log_part = |r: &String| {
            r.chars()
                .skip(1)
                .take(usize::from(pane_w))
                .collect::<String>()
        };
        let last = rows.last().map(|r| log_part(r).trim_end().to_owned());
        assert_eq!(last.as_deref(), Some("line 299"), "{w}x{h}");
        for row in &rows {
            let rest: String = row.chars().skip(usize::from(pane_w) + 1).collect();
            assert!(
                rest.trim().is_empty() || rest.trim_start().starts_with('│'),
                "{rest}"
            );
        }
        let a = areas((w, h));
        assert!(pane_w <= a.body.width && pane_h <= a.body.height, "{w}x{h}");
    }
    Ok(())
}

#[test]
fn a_resize_moves_the_pane_size_with_the_layout() {
    let log = FakeLog::numbered(10);
    let mut model = model_of(view_with_instance(), (124, 32));
    open(&mut model, 1, &log);
    let wide = model.pane_size();
    assert_eq!(wide, pane_size((124, 32), true, None));
    model.update(Msg::Resize(80, 24));
    assert_eq!(model.pane_size(), pane_size((80, 24), true, None));
    assert_ne!(model.pane_size(), wide);
}

#[test]
fn a_failure_text_takes_rows_from_the_log() {
    let failure = match failed_run(&["web"]).record.end {
        Some((_, DevRunEnd::Failed(f))) => Some(f),
        _ => None,
    };
    let plain = pane_size((124, 32), true, None);
    let with = pane_size((124, 32), true, failure.as_ref());
    assert_eq!(with.0, plain.0);
    assert!(with.1 < plain.1, "{with:?} < {plain:?}");
    assert!(with.1 >= plain.1 / 2, "{with:?} keeps half of {plain:?}");
}

#[test]
fn a_tab_without_an_instance_has_the_whole_body() {
    let (w, h) = pane_size((124, 32), false, None);
    assert_eq!((w, h), (124 - GUTTER, areas((124, 32)).body.height));
}

#[test]
fn the_panel_comes_at_110_columns() {
    assert_eq!(SIDE_PANEL_MIN, 110);
    assert_eq!(pane_size((110, 30), true, None).0, 110 - 38 - GUTTER);
    assert_eq!(pane_size((109, 30), true, None).0, 109 - GUTTER);
}

#[test]
fn the_footer_shows_the_status_in_place_of_the_keys() -> TestResult {
    let mut model = model_of(spec_view(), (100, 24));
    let shot = render(&model, 100, 24)?;
    assert!(shot.row(23).starts_with(" ←→ 0-9 tabs"), "{}", shot.row(23));
    assert!(shot.row(23).ends_with("q quit · ^Q leave + quit"));
    // `j` on Home does nothing; `r` on a tab with no instance says so.
    press(&mut model, KeyCode::Char('u'));
    let shot = render(&model, 100, 24)?;
    assert!(
        shot.row(23).starts_with(" this project has no profiles"),
        "{}",
        shot.row(23)
    );
    assert!(
        shot.row(23).ends_with("q quit · ^Q leave + quit"),
        "the right side stays"
    );
    Ok(())
}

#[test]
fn the_keys_of_the_footer_follow_the_tab() -> TestResult {
    let log = FakeLog::numbered(5);
    let mut v = spec_view();
    v.worktrees[0].instances[1].relation = Relation::ViewOnly;
    let mut model = model_of(v, (124, 24));
    open(&mut model, 1, &log);
    assert!(
        render(&model, 124, 24)?
            .row(23)
            .starts_with(" ←→ 0-9 tabs · r restart · / search · f follow")
    );
    open(&mut model, 2, &log);
    assert!(
        render(&model, 124, 24)?
            .row(23)
            .starts_with(" ←→ 0-9 tabs · j join · / search")
    );
    press(&mut model, KeyCode::Char('v'));
    assert!(
        render(&model, 124, 24)?
            .row(23)
            .starts_with(" ↑↓ extend · y copy · Esc cancel")
    );
    Ok(())
}

#[test]
fn a_planned_tab_has_only_the_tab_keys() -> TestResult {
    let mut v = spec_view();
    v.services.push(svc("db"));
    v.runs = vec![run(HERE, &["db"], RunState::Running, vec![plan("db")])];
    let mut model = model_of(v, (124, 24));
    press(&mut model, KeyCode::Char('3'));
    let shot = render(&model, 124, 24)?;
    assert!(
        shot.row(23).starts_with(" ←→ 0-9 tabs · ? help"),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn a_failed_read_shows_a_warning_on_home_and_in_the_footer() -> TestResult {
    let mut model = model_of(spec_view(), (100, 24));
    model.update(Msg::View(Err(AppError::Config(ConfigError::message(
        "bad toml".into(),
    )))));
    let shot = render(&model, 100, 24)?;
    let warning = shot.row_of("could not read the state")?;
    assert!(
        warning < 8,
        "the warning is on Home near the top: {}",
        shot.text()
    );
    assert!(
        shot.row(23).contains("could not read the state"),
        "{}",
        shot.row(23)
    );
    assert!(shot.has("showing the last data"));
    assert!(shot.has("api"), "the last good data stays");
    Ok(())
}

#[test]
fn the_hit_map_is_the_tab_bar_and_a_click_selects() -> TestResult {
    let log = FakeLog::numbered(5);
    let mut model = model_of(spec_view(), (100, 24));
    open(&mut model, 1, &log);
    let shot = render(&model, 100, 24)?;
    assert_eq!(shot.hits.row, 0);
    let (columns, tab) = shot.hits.cells.get(2).cloned().ok_or("no third tab")?;
    assert_eq!(tab, 2);
    model.set_hit_map(shot.hits);
    model.update(Msg::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: columns.start + 1,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(model.selected(), 2);
    Ok(())
}

/// The rows of the log that were drawn, and the rows that the model counts for them.
fn drawn_log_rows(model: &Model, shot: &Shot, w: u16, h: u16) -> (usize, usize) {
    let Some(pane) = model.pane() else {
        return (0, 0);
    };
    let index = model.selected();
    let body = areas((w, h)).body;
    let has = model.tabs().row(index).is_some();
    let log = process::areas(body, h, has, model.failure_of(index)).log;
    // A cluster of two cells has no room in one column: the row is counted and not drawn.
    if log.width < 2 || log.height == 0 {
        return (0, 0);
    }
    let visible = pane.visible(log.height);
    let counted: usize = visible.lines.iter().map(|l| l.rows).sum::<usize>()
        - visible
            .skip
            .min(visible.lines.first().map_or(0, |l| l.rows));
    let counted = counted.min(usize::from(log.height));
    let drawn = (log.top()..log.bottom())
        .filter(|y| {
            (log.left()..log.right()).any(|x| {
                shot.buffer
                    .cell((x, *y))
                    .is_some_and(|c| !c.symbol().trim().is_empty())
            })
        })
        .count();
    (drawn, counted)
}

fn every_screen(w: u16, h: u16, overlay: usize, tab: usize) -> TestResult {
    let mut view = hostile_view(false);
    view.profiles = vec![ProfileView {
        name: "default\nprofile".into(),
        services: vec![svc("api"), svc("web")],
        mode: ResolveMode::Auto,
    }];
    let log = FakeLog {
        lines: vec![
            "a\u{301}❤\u{fe0f}漢".repeat(30),
            "\x1b[31mred\x1b[0m".into(),
        ],
    };
    let mut model = model_of(view, (w, h));
    model.update(Msg::View(Ok(snapshot(hostile_view(true)))));
    assert_eq!(
        model.tabs().len(),
        21,
        "Home and 20 services (10 of them gone)"
    );
    for _ in 0..tab {
        let effects = press(&mut model, KeyCode::Right);
        serve(&mut model, &log, effects);
    }
    if tab > 0 {
        // A real search: the marks must not change the rows that the model counted.
        press(&mut model, KeyCode::Char('/'));
        press(&mut model, KeyCode::Char('a'));
        let effects = press(&mut model, KeyCode::Enter);
        for effect in effects {
            if let crate::view::model::Effect::Search(request) = effect {
                let found = model.update(Msg::Found(log.search(&request)));
                serve(&mut model, &log, found);
            }
        }
        let shot = render(&model, w, h)?;
        let drawn = drawn_log_rows(&model, &shot, w, h);
        assert_eq!(
            drawn.0, drawn.1,
            "rows drawn against rows counted at {w}x{h}"
        );
    }
    let keys: &[KeyCode] = match overlay % 5 {
        0 => &[],
        1 => &[KeyCode::Char('/'), KeyCode::Char('x')],
        2 => &[KeyCode::Char('?')],
        3 => &[KeyCode::Char('r')],
        _ => &[KeyCode::Char('u')],
    };
    for key in keys {
        press(&mut model, *key);
    }
    let shot = render(&model, w, h)?;
    for row in 0..h {
        for x in 0..w {
            let symbol = shot.buffer.cell((x, row)).map(|c| c.symbol().to_owned());
            assert!(
                symbol.is_some_and(|s| !s.chars().any(char::is_control)),
                "a control character at {x},{row}"
            );
        }
    }
    Ok(())
}
proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn tiny_terminals_do_not_panic(
        w in 0u16..=130,
        h in 0u16..=40,
        overlay in 0usize..5,
        tab in 0usize..21,
    ) {
        prop_assert!(every_screen(w, h, overlay, tab).is_ok());
    }

    #[test]
    fn the_areas_never_overlap_and_stay_inside(w in 0u16..=200, h in 0u16..=60) {
        let a = areas((w, h));
        let screen = Rect::new(0, 0, w, h);
        let parts = [a.tabs, a.top_rule, a.body, a.bottom_rule, a.footer];
        for (i, p) in parts.iter().enumerate() {
            prop_assert!(p.area() == 0 || screen.contains((p.x, p.y).into()));
            prop_assert!(p.right() <= w && p.bottom() <= h);
            for q in &parts[i + 1..] {
                prop_assert!(p.intersection(*q).area() == 0, "{p:?} {q:?}");
            }
        }
        let total: u16 = parts.iter().map(|p| p.height).sum();
        prop_assert!(total <= h);
    }

    #[test]
    fn the_pane_never_exceeds_the_body(w in 0u16..=200, h in 0u16..=60, has in any::<bool>(), tail in 0usize..30) {
        let failure = if let DevRunEnd::Failed(f) = readiness_end("web", tail) {
            Some(f)
        } else {
            None
        };
        let body = areas((w, h)).body;
        for failure in [None, failure.as_ref()] {
            let (pw, ph) = pane_size((w, h), has, failure);
            prop_assert!(pw <= body.width && ph <= body.height);
            if let Some(f) = failure {
                let a = process::areas(body, h, has, Some(f));
                let cap = if has { body.height / 2 + 1 } else { body.height };
                prop_assert!(a.failure.height <= cap);
                prop_assert!(a.failure.height + a.log.height <= body.height);
            }
        }
    }
}
