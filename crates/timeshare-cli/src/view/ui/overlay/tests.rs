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
