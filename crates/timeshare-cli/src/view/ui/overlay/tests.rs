use super::super::support::*;
use crate::view::fixtures::*;
use crate::view::keys::HELP;
use crossterm::event::KeyCode;
use ratatui::style::Modifier;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_domain::resolution::Mode as ResolveMode;

fn with_profiles() -> timeshare_app::usecases::project_view::ProjectView {
    let mut v = spec_view();
    v.profiles = vec![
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
    ];
    v
}

#[test]
fn the_help_lists_every_key_of_the_table() -> TestResult {
    let mut model = model_of(spec_view(), (124, 40));
    press(&mut model, KeyCode::Char('?'));
    let shot = render(&model, 124, 40)?;
    for row in HELP {
        assert!(shot.has(row.keys), "{}\n{}", row.keys, shot.text());
        let first: String = row
            .action
            .split_whitespace()
            .take(3)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(shot.has(&first), "{first}\n{}", shot.text());
    }
    assert!(shot.has("Esc"), "{}", shot.text());
    Ok(())
}

#[test]
fn the_help_fits_a_small_terminal_by_wrapping() -> TestResult {
    let mut model = model_of(spec_view(), (60, 30));
    press(&mut model, KeyCode::Char('?'));
    let shot = render(&model, 60, 30)?;
    for row in shot.rows() {
        assert!(row.chars().count() <= 60);
    }
    assert!(shot.has("Search"), "{}", shot.text());
    Ok(())
}

#[test]
fn the_restart_question_names_the_instance_and_the_other_holders() -> TestResult {
    let log = FakeLog::numbered(3);
    let mut model = model_of(spec_view(), (100, 30));
    open(&mut model, 1, &log);
    press(&mut model, KeyCode::Char('r'));
    let shot = render(&model, 100, 30)?;
    assert!(shot.has("Restart api?"), "{}", shot.text());
    assert!(shot.has("s-cb87"), "{}", shot.text());
    assert!(shot.has("y restart") && shot.has("Esc"), "{}", shot.text());
    Ok(())
}

#[test]
fn the_profile_list_marks_the_selected_profile() -> TestResult {
    let mut model = model_of(with_profiles(), (100, 30));
    press(&mut model, KeyCode::Char('u'));
    let shot = render(&model, 100, 30)?;
    assert!(
        shot.has("default") && shot.has("web-only"),
        "{}",
        shot.text()
    );
    let selected = shot.style_of("default")?;
    assert!(
        selected.add_modifier.contains(Modifier::REVERSED),
        "{}",
        shot.text()
    );
    assert!(
        !shot
            .style_of("web-only")?
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(shot.has("api, web") && shot.has("here"), "{}", shot.text());
    assert!(shot.has("Enter"), "{}", shot.text());
    press(&mut model, KeyCode::Down);
    let shot = render(&model, 100, 30)?;
    assert!(
        shot.style_of("web-only")?
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        !shot
            .style_of("default")?
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    Ok(())
}

#[test]
fn the_search_box_is_the_footer_line() -> TestResult {
    let log = FakeLog::numbered(3);
    let mut model = model_of(spec_view(), (100, 30));
    open(&mut model, 1, &log);
    press(&mut model, KeyCode::Char('/'));
    for c in "abc".chars() {
        press(&mut model, KeyCode::Char(c));
    }
    let shot = render(&model, 100, 30)?;
    let footer = shot.row(29);
    assert!(footer.starts_with("/ abc"), "{footer}");
    assert!(
        footer.contains("Enter") && footer.contains("Esc"),
        "{footer}"
    );
    Ok(())
}

#[test]
fn an_overlay_covers_the_tab_but_not_the_tab_bar() -> TestResult {
    let mut model = model_of(spec_view(), (100, 30));
    press(&mut model, KeyCode::Char('?'));
    let shot = render(&model, 100, 30)?;
    assert!(shot.row(0).contains("0 Home"), "{}", shot.row(0));
    Ok(())
}

fn many_profiles(n: usize) -> timeshare_app::usecases::project_view::ProjectView {
    let mut v = spec_view();
    v.profiles = (0..n)
        .map(|i| ProfileView {
            name: format!("profile-{i:02}"),
            services: vec![svc("api")],
            mode: ResolveMode::Auto,
        })
        .collect();
    v
}

#[test]
fn the_profile_list_scrolls_to_the_selected_profile_and_keeps_its_hint() -> TestResult {
    let mut model = model_of(many_profiles(15), (100, 14));
    press(&mut model, KeyCode::Char('u'));
    for _ in 0..12 {
        press(&mut model, KeyCode::Down);
    }
    let shot = render(&model, 100, 14)?;
    assert!(shot.has("profile-12"), "{}", shot.text());
    assert!(
        shot.style_of("profile-12")?
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(!shot.has("profile-00"), "{}", shot.text());
    assert!(shot.has("Esc cancel"), "the hint stays: {}", shot.text());
    Ok(())
}

#[test]
fn a_short_screen_keeps_the_last_lines_of_every_box() -> TestResult {
    let log = FakeLog::numbered(3);
    let mut help = model_of(spec_view(), (100, 10));
    press(&mut help, KeyCode::Char('?'));
    assert!(render(&help, 100, 10)?.has("Esc or ? closes"), "help");
    let mut confirm = model_of(spec_view(), (100, 9));
    open(&mut confirm, 1, &log);
    press(&mut confirm, KeyCode::Char('r'));
    let shot = render(&confirm, 100, 9)?;
    assert!(shot.has("y restart"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_long_profile_name_wraps_with_its_services_and_stays_marked() -> TestResult {
    let mut v = spec_view();
    let name = "p".repeat(60);
    v.profiles = vec![ProfileView {
        name: name.clone(),
        services: vec![svc("api"), svc("web")],
        mode: ResolveMode::Shared,
    }];
    let mut model = model_of(v, (100, 30));
    press(&mut model, KeyCode::Char('u'));
    let shot = render(&model, 100, 30)?;
    let (x, y) = shot.find(&name).ok_or("the name is cut")?;
    assert!(
        shot.style_at(x, y)
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        shot.has("api,") && shot.has("web") && shot.has("shared"),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn the_search_box_shows_the_end_of_a_long_needle_with_the_cursor() -> TestResult {
    let log = FakeLog::numbered(3);
    let mut model = model_of(spec_view(), (60, 24));
    open(&mut model, 1, &log);
    press(&mut model, KeyCode::Char('/'));
    for c in format!("{}END", "x".repeat(100)).chars() {
        press(&mut model, KeyCode::Char(c));
    }
    let shot = render(&model, 60, 24)?;
    let footer = shot.row(23);
    assert!(
        footer.starts_with('/') && footer.contains("xxEND▏"),
        "{footer}"
    );
    assert!(footer.chars().count() <= 60);
    Ok(())
}

#[test]
fn a_profile_list_that_loses_its_profiles_while_open_still_draws() -> TestResult {
    let mut model = model_of(many_profiles(3), (100, 20));
    press(&mut model, KeyCode::Char('u'));
    model.update(crate::view::model::Msg::View(Ok(snapshot(spec_view()))));
    let shot = render(&model, 100, 20)?;
    assert!(shot.has("Launch a profile"), "{}", shot.text());
    Ok(())
}

#[test]
fn the_boxes_have_rounded_dim_borders_like_the_boxes_of_home() -> TestResult {
    let mut model = model_of(spec_view(), (100, 30));
    press(&mut model, KeyCode::Char('?'));
    let shot = render(&model, 100, 30)?;
    let (x, y) = shot.find("╭").ok_or("no rounded corner")?;
    assert!(shot.has("╯"), "{}", shot.text());
    assert!(!shot.has("┌"), "{}", shot.text());
    assert!(
        shot.style_at(x, y).add_modifier.contains(Modifier::DIM),
        "the border is dim"
    );
    Ok(())
}
