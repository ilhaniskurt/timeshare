use super::super::support::*;
use super::profile_rows;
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

#[test]
fn the_title_of_a_box_is_not_dim_under_the_dim_border() -> TestResult {
    let log = FakeLog::numbered(3);
    let mut keys = model_of(spec_view(), (100, 30));
    press(&mut keys, KeyCode::Char('?'));
    let mut profiles = model_of(with_profiles(), (100, 30));
    press(&mut profiles, KeyCode::Char('u'));
    let mut restart = model_of(spec_view(), (100, 30));
    open(&mut restart, 1, &log);
    press(&mut restart, KeyCode::Char('r'));
    for (model, title) in [
        (&keys, "Keys"),
        (&profiles, "Launch a profile"),
        (&restart, "Restart"),
    ] {
        let shot = render(model, 100, 30)?;
        let corners = shot.find_all(&format!("╭ {title} "));
        let (x, y) = *corners.first().ok_or_else(|| format!("no `{title}` box"))?;
        // Every cell of the title is free of DIM; the cells of the border around it keep it.
        for dx in 2..2 + u16::try_from(title.len())? {
            assert!(
                !shot
                    .style_at(x + dx, y)
                    .add_modifier
                    .contains(Modifier::DIM),
                "`{title}` cell {dx} is dim\n{}",
                shot.text()
            );
        }
        assert!(shot.style_at(x, y).add_modifier.contains(Modifier::DIM));
    }
    Ok(())
}

/// The selected profile of the list at `limit` columns, as drawn.
fn selected_rows(p: &ProfileView, limit: u16) -> Vec<ratatui::text::Line<'static>> {
    profile_rows(p, p.name.chars().count().min(20), true, limit)
}

#[test]
fn a_selected_profile_that_wraps_is_one_uniform_block() {
    let p = ProfileView {
        name: "p".repeat(60),
        services: vec![svc("api"), svc("web"), svc("worker")],
        mode: ResolveMode::Shared,
    };
    let rows = selected_rows(&p, 68);
    assert!(rows.len() >= 2, "{rows:?}");
    for row in &rows {
        assert_eq!(
            row.width(),
            70,
            "the 68 of the text and a blank on each side: {row}"
        );
        for span in &row.spans {
            assert!(
                span.style.add_modifier.contains(Modifier::REVERSED),
                "`{}` is not marked in {row}",
                span.content
            );
        }
    }
    // A profile that is not selected has no mark in any row.
    let rows = profile_rows(&p, 20, false, 68);
    assert!(
        rows.iter()
            .flat_map(|r| &r.spans)
            .all(|s| !s.style.add_modifier.contains(Modifier::REVERSED))
    );
}

#[test]
fn a_profile_that_fills_the_row_exactly_is_one_row() {
    // The prefix is `p  ` (3 cells) in 68 columns of text, the rest `<services>  (auto) `
    // has 65: with 56 characters of services it fills them with its last blank, with 57 the
    // last blank does not fit.
    for services in [56, 57, 58] {
        let p = ProfileView {
            name: "p".into(),
            services: vec![svc(&"s".repeat(services))],
            mode: ResolveMode::Auto,
        };
        for selected in [true, false] {
            let rows = profile_rows(&p, 1, selected, 68);
            let expect = if services == 58 { 2 } else { 1 };
            assert_eq!(
                rows.len(),
                expect,
                "{services} selected={selected}: {rows:?}"
            );
        }
    }
}

#[test]
fn a_wide_profile_is_marked_through_the_whole_box_in_the_frame() -> TestResult {
    let mut v = spec_view();
    v.profiles = vec![ProfileView {
        name: "p".repeat(60),
        services: vec![svc("api"), svc("web")],
        mode: ResolveMode::Shared,
    }];
    let mut model = model_of(v, (100, 30));
    press(&mut model, KeyCode::Char('u'));
    let shot = render(&model, 100, 30)?;
    let (left, top) = shot.find("╭ Launch").ok_or("no box")?;
    let (_, bottom) = shot
        .find_all("╰")
        .into_iter()
        .find(|(x, y)| *x == left && *y > top)
        .ok_or("no box end")?;
    let marked: Vec<u16> = (top + 1..bottom)
        .filter(|y| {
            shot.style_at(left + 1, *y)
                .add_modifier
                .contains(Modifier::REVERSED)
        })
        .collect();
    assert!(marked.len() >= 2, "{}", shot.text());
    for y in marked {
        for x in left + 1..left + 71 {
            assert!(
                shot.style_at(x, y)
                    .add_modifier
                    .contains(Modifier::REVERSED),
                "cell {x},{y}\n{}",
                shot.text()
            );
        }
    }
    Ok(())
}

/// The column of the corner of the box titled `title`, and its row.
fn corner(shot: &Shot, title: &str) -> TestResult<(u16, u16)> {
    shot.find(&format!("╭ {title} "))
        .ok_or_else(|| format!("no `{title}` box:\n{}", shot.text()).into())
}

/// Whether some `needle` of `shot` starts at column `x`.
fn starts_at(shot: &Shot, needle: &str, x: u16) -> bool {
    shot.find_all(needle).iter().any(|(at, _)| *at == x)
}

#[test]
fn the_text_of_every_overlay_starts_one_blank_cell_inside_the_border() -> TestResult {
    let log = FakeLog::numbered(3);
    // Help: the first key and the closing hint.
    let mut model = model_of(spec_view(), (124, 40));
    press(&mut model, KeyCode::Char('?'));
    let shot = render(&model, 124, 40)?;
    let (left, top) = corner(&shot, "Keys")?;
    let first = HELP.first().ok_or("no help rows")?;
    assert!(starts_at(&shot, first.keys, left + 2), "{}", shot.text());
    assert!(
        starts_at(&shot, "Esc or ? closes this", left + 2),
        "{}",
        shot.text()
    );
    for y in top + 1..top + 5 {
        assert_eq!(
            shot.row(y).chars().nth(usize::from(left) + 1),
            Some(' '),
            "{}",
            shot.text()
        );
    }
    // The box is two columns wider than before where there is room.
    let right = shot
        .find_all("╮")
        .into_iter()
        .find(|(_, y)| *y == top)
        .ok_or("no corner")?
        .0;
    assert_eq!(right - left + 1, 102);
    // The restart question.
    let mut model = model_of(spec_view(), (100, 30));
    open(&mut model, 1, &log);
    press(&mut model, KeyCode::Char('r'));
    let shot = render(&model, 100, 30)?;
    let (left, _) = corner(&shot, "Restart")?;
    assert!(
        starts_at(&shot, "Restart api?", left + 2),
        "{}",
        shot.text()
    );
    assert!(starts_at(&shot, "y restart", left + 2), "{}", shot.text());
    // The profile list: the selected block spans the inside, its text starts at the same
    // column as the hint and as the other rows.
    let mut model = model_of(with_profiles(), (100, 30));
    press(&mut model, KeyCode::Char('u'));
    let shot = render(&model, 100, 30)?;
    let (left, _) = corner(&shot, "Launch a profile")?;
    for needle in ["default", "web-only", "↑↓ choose"] {
        assert!(
            starts_at(&shot, needle, left + 2),
            "{needle}\n{}",
            shot.text()
        );
    }
    let (_, y) = shot.find("default").ok_or("no default")?;
    let box_width = 72;
    for x in left + 1..left + box_width - 1 {
        assert!(
            shot.style_at(x, y)
                .add_modifier
                .contains(Modifier::REVERSED),
            "cell {x} of the selected row\n{}",
            shot.text()
        );
    }
    let (_, other) = shot.find("web-only").ok_or("no web-only")?;
    assert!(
        !shot
            .style_at(left + 1, other)
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    Ok(())
}
