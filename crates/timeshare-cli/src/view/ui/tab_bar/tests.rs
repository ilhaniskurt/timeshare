use super::super::support::*;
use super::label;
use crate::view::fixtures::*;
use crate::view::model::{Msg, Snapshot};
use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier, Style};
use std::collections::BTreeMap;
use timeshare_app::testing::TestResult;
use timeshare_app::usecases::project_view::{ProjectView, Relation, RunState};
use timeshare_domain::instance::InstanceState;

const FEAT: &str = "/work/app/.worktrees/feat-map";

fn marks_view(feat_web: InstanceState) -> ProjectView {
    view(
        HERE,
        &["api", "web"],
        [
            ready("api", HERE, Relation::Started),
            row("web", HERE, Relation::Joined, InstanceState::Starting),
            ready("api", FEAT, Relation::ViewOnly),
            row("web", FEAT, Relation::ViewOnly, feat_web),
        ],
        Vec::new(),
    )
}

#[test]
fn marks_and_colors() -> TestResult {
    let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let shot = render(&model, 124, 30)?;
    assert!(shot.has("0 Home"));
    assert_eq!(
        shot.style_of("◆")?.fg,
        Some(Color::Green),
        "{}",
        shot.text()
    );
    assert_eq!(shot.style_of("◇")?.fg, Some(Color::Yellow));
    let ring: Vec<_> = shot
        .find_all("○")
        .into_iter()
        .filter(|(_, y)| *y == 0)
        .collect();
    assert_eq!(ring.len(), 2);
    let (x, y) = *ring.first().ok_or("no view only mark")?;
    assert_eq!(shot.style_at(x, y).fg, Some(Color::Green));
    assert!(
        !shot.style_at(x, y).add_modifier.contains(Modifier::DIM),
        "no dim on a mark"
    );
    let (x, y) = shot.find("api@feat-map").ok_or("no foreign tab")?;
    assert!(!shot.style_at(x, y).add_modifier.contains(Modifier::DIM));
    let (x, y) = shot.find("api ").ok_or("no tab")?;
    assert!(shot.style_at(x, y).add_modifier.contains(Modifier::BOLD));

    // A crash while another tab is selected: red mark, a red `!` after the name.
    let mut crashed = marks_view(InstanceState::Crashed);
    crashed.worktrees[1].instances[0].instance.exit_code = Some(1);
    model.update(Msg::View(Ok(snapshot(crashed))));
    let shot = render(&model, 124, 30)?;
    let ring: Vec<_> = shot
        .find_all("○")
        .into_iter()
        .filter(|(_, y)| *y == 0)
        .collect();
    let (x, y) = *ring.get(1).ok_or("no second view only mark")?;
    assert_eq!(shot.style_at(x, y).fg, Some(Color::Red));
    assert_eq!(shot.style_of("!")?.fg, Some(Color::Red), "{}", shot.text());
    Ok(())
}

#[test]
fn a_stopped_or_gone_instance_is_grey() -> TestResult {
    let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
    // The instance of web leaves the view: its tab stays, grey.
    let mut without = marks_view(InstanceState::Ready);
    without.worktrees[0]
        .instances
        .retain(|r| r.instance.key.service.0 != "web");
    model.update(Msg::View(Ok(snapshot(without))));
    let shot = render(&model, 124, 30)?;
    assert_eq!(
        shot.style_of("◇")?.fg,
        Some(Color::DarkGray),
        "{}",
        shot.text()
    );
    Ok(())
}

#[test]
fn unread_output_has_a_dot_and_a_look_clears_it() -> TestResult {
    let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let view = marks_view(InstanceState::Ready);
    let api = id_of(&view.worktrees[0].instances[0]);
    for end in [1_u64, 9] {
        let log_ends = BTreeMap::from([(api.clone(), end)]);
        model.update(Msg::View(Ok(Snapshot {
            view: view.clone(),
            log_ends,
        })));
    }
    let shot = render(&model, 124, 30)?;
    assert!(shot.has("•"), "{}", shot.text());
    let digit = KeyCode::Char('1');
    press(&mut model, digit);
    let shot = render(&model, 124, 30)?;
    assert!(!shot.has("•"), "{}", shot.text());
    Ok(())
}

#[test]
fn a_bar_between_the_groups() -> TestResult {
    let model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let shot = render(&model, 124, 30)?;
    let (bar, _) = shot.find("┊").ok_or("no separator")?;
    let (web, _) = shot.find("web ").ok_or("no web tab")?;
    let (foreign, _) = shot.find("api@feat-map").ok_or("no foreign tab")?;
    assert!(web < bar && bar < foreign, "{}", shot.row(0));
    assert_eq!(shot.find_all("┊").len(), 1);
    Ok(())
}

#[test]
fn no_bar_without_tabs_of_other_checkouts() -> TestResult {
    let model = model_of(spec_view(), (124, 30));
    assert!(!render(&model, 124, 30)?.has("┊"));
    Ok(())
}

fn many(n: usize) -> ProjectView {
    let names: Vec<String> = (1..=n).map(|i| format!("svc{i:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    view(
        HERE,
        &refs,
        names.iter().map(|n| ready(n, HERE, Relation::Started)),
        Vec::new(),
    )
}

#[test]
fn tab_bar_scrolls_to_the_selected_tab() -> TestResult {
    let mut model = model_of(many(19), (80, 24));
    let first = render(&model, 80, 24)?;
    assert!(first.has("0 Home"));
    assert!(first.has("›") && !first.has("‹"), "{}", first.row(0));
    for _ in 0..15 {
        press(&mut model, KeyCode::Right);
    }
    let middle = render(&model, 80, 24)?;
    assert_eq!(model.selected(), 15);
    assert!(
        middle.has("15 ") && middle.has("svc15"),
        "{}",
        middle.row(0)
    );
    assert!(!middle.has("0 Home"));
    assert!(middle.row(0).starts_with('‹'), "{}", middle.row(0));
    assert!(middle.row(0).ends_with('›'), "{}", middle.row(0));
    for _ in 0..4 {
        press(&mut model, KeyCode::Right);
    }
    let last = render(&model, 80, 24)?;
    assert!(last.has("svc19"));
    assert!(last.has("‹") && !last.has("›"), "{}", last.row(0));
    for (columns, _) in &last.hits.cells {
        assert!(columns.end <= 80);
    }
    Ok(())
}

#[test]
fn the_tab_after_the_selected_one_is_in_view() -> TestResult {
    for width in [30_u16, 40, 55, 80] {
        let mut model = model_of(many(12), (width, 12));
        for tab in 0..12 {
            let shot = render(&model, width, 12)?;
            let next = shot.hits.cells.iter().any(|(_, t)| *t == tab + 1);
            assert!(
                next,
                "tab {} after {tab} at {width}: {}",
                tab + 1,
                shot.row(0)
            );
            press(&mut model, KeyCode::Right);
        }
    }
    Ok(())
}

#[test]
fn every_tab_of_the_bar_can_be_the_selected_one() -> TestResult {
    for width in [20_u16, 40, 80] {
        let mut model = model_of(many(12), (width, 12));
        for tab in 0..=12 {
            let shot = render(&model, width, 12)?;
            let hit = shot.hits.cells.iter().any(|(_, t)| *t == tab);
            assert!(hit, "tab {tab} of 12 at {width}: {}", shot.row(0));
            press(&mut model, KeyCode::Right);
        }
    }
    Ok(())
}

#[test]
fn the_selected_tab_is_reversed() -> TestResult {
    let mut model = model_of(spec_view(), (124, 30));
    press(&mut model, KeyCode::Char('2'));
    let shot = render(&model, 124, 30)?;
    assert!(
        shot.style_of("web")?
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        !shot
            .style_of("api")?
            .add_modifier
            .contains(Modifier::REVERSED)
    );
    Ok(())
}

/// The style that the whole selected label has.
fn selected_style() -> Style {
    Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

/// Every cell of the label of tab `index` on row 0 has one style, and it is `selected_style`.
fn assert_uniform(shot: &Shot, index: usize) -> TestResult {
    let (columns, _) = shot
        .hits
        .cells
        .iter()
        .find(|(_, t)| *t == index)
        .ok_or("the tab has no label")?;
    assert!(columns.end > columns.start);
    let first = shot.style_at(columns.start, 0);
    assert_eq!(first.add_modifier, Modifier::REVERSED | Modifier::BOLD);
    assert!(matches!(first.fg, None | Some(Color::Reset)), "{first:?}");
    assert!(matches!(first.bg, None | Some(Color::Reset)), "{first:?}");
    for x in columns.clone() {
        assert_eq!(
            shot.style_at(x, 0),
            first,
            "cell {x} of tab {index}: {}",
            shot.row(0)
        );
    }
    Ok(())
}

#[test]
fn the_whole_label_of_a_selected_tab_has_one_style() -> TestResult {
    // started, joined, view only (this and another checkout)
    for index in 1..=4 {
        let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
        press(
            &mut model,
            KeyCode::Char(char::from_digit(index, 10).ok_or("digit")?),
        );
        let shot = render(&model, 124, 30)?;
        assert_uniform(&shot, usize::try_from(index)?)?;
    }
    // crashed
    let mut model = model_of(marks_view(InstanceState::Crashed), (124, 30));
    press(&mut model, KeyCode::Char('4'));
    assert_uniform(&render(&model, 124, 30)?, 4)?;
    // gone
    let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let mut without = marks_view(InstanceState::Ready);
    without.worktrees[0]
        .instances
        .retain(|r| r.instance.key.service.0 != "web");
    model.update(Msg::View(Ok(snapshot(without))));
    press(&mut model, KeyCode::Char('2'));
    assert_uniform(&render(&model, 124, 30)?, 2)?;
    // planned, with a run that plans it
    let mut v = marks_view(InstanceState::Ready);
    v.worktrees.truncate(1);
    v.worktrees[0].instances.truncate(1);
    v.services = vec![svc("api"), svc("web")];
    v.runs = vec![run(HERE, &["web"], RunState::Running, vec![plan("web")])];
    let mut model = model_of(v, (124, 30));
    press(&mut model, KeyCode::Char('2'));
    assert_uniform(&render(&model, 124, 30)?, 2)?;
    Ok(())
}

#[test]
fn the_pieces_of_a_selected_label_do_not_keep_their_colors() -> TestResult {
    // A selected tab never has the unread or crash signs; the label draws them the same
    // way if the model ever kept them, so ask the label itself.
    let model = model_of(marks_view(InstanceState::Crashed), (124, 30));
    let mut tab = model.tabs().get(4).ok_or("no tab 4")?.clone();
    tab.unread = true;
    tab.crash_unseen = true;
    let mut model = model;
    press(&mut model, KeyCode::Char('4'));
    let label = label(&model, 4, &tab);
    assert!(label.pieces.iter().any(|p| p.text.contains('!')));
    assert!(label.pieces.iter().any(|p| p.text.contains('•')));
    for piece in &label.pieces {
        assert_eq!(piece.style, selected_style(), "{:?}", piece.text);
    }
    Ok(())
}

#[test]
fn a_tab_that_is_not_selected_has_no_dim_on_a_name_or_a_mark() -> TestResult {
    let model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let shot = render(&model, 124, 30)?;
    for needle in ["api@feat-map", "○", "◆", "◇"] {
        let style = shot.style_of(needle)?;
        assert!(
            !style.add_modifier.contains(Modifier::DIM),
            "{needle}: {}",
            shot.row(0)
        );
    }
    // Held names are bold, view-only names are normal.
    assert!(shot.style_of("api ")?.add_modifier.contains(Modifier::BOLD));
    assert!(
        !shot
            .style_of("api@feat-map")?
            .add_modifier
            .contains(Modifier::BOLD)
    );
    Ok(())
}

#[test]
fn the_gap_before_and_after_the_bar_is_the_same() -> TestResult {
    let model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let shot = render(&model, 124, 30)?;
    let row = shot.row(0);
    let chars: Vec<char> = row.chars().collect();
    let at = chars.iter().position(|c| *c == '┊').ok_or("no bar")?;
    let blanks = |range: &mut dyn Iterator<Item = usize>| {
        range.take_while(|i| chars.get(*i) == Some(&' ')).count()
    };
    let before = blanks(&mut (0..at).rev());
    let after = blanks(&mut (at + 1..chars.len()));
    assert_eq!(before, after, "{row}");
    Ok(())
}

#[test]
fn a_planned_tab_has_no_mark_and_its_name_tells_if_a_run_plans_it() -> TestResult {
    let mut v = marks_view(InstanceState::Ready);
    v.worktrees.truncate(1);
    v.worktrees[0].instances.truncate(1);
    v.services = vec![svc("api"), svc("web")];
    v.runs = vec![run(HERE, &["web"], RunState::Running, vec![plan("web")])];
    let mut model = model_of(v.clone(), (124, 30));
    let shot = render(&model, 124, 30)?;
    let row = shot.row(0);
    assert!(row.contains(" 2 web"), "{row}");
    assert_eq!(shot.style_of("web")?.fg, Some(Color::Yellow));

    // The run ends: the tab keeps its place, and its name is dim.
    v.runs[0].state = RunState::Dead;
    model.update(Msg::View(Ok(snapshot(v))));
    let shot = render(&model, 124, 30)?;
    let style = shot.style_of("web")?;
    assert_ne!(style.fg, Some(Color::Yellow), "{}", shot.row(0));
    assert!(
        style.add_modifier.contains(Modifier::DIM),
        "{}",
        shot.row(0)
    );
    Ok(())
}

#[test]
fn the_hit_map_ranges_cover_the_labels_and_do_not_overlap() -> TestResult {
    let model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let shot = render(&model, 124, 30)?;
    let mut end = 0;
    for (n, (columns, tab)) in shot.hits.cells.iter().enumerate() {
        assert_eq!(*tab, n);
        assert!(columns.start >= end && columns.end > columns.start);
        end = columns.end;
    }
    assert_eq!(shot.hits.cells.len(), 5);
    Ok(())
}

#[test]
fn a_crash_and_unread_output_both_show() -> TestResult {
    let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let first = marks_view(InstanceState::Ready);
    let web = id_of(&first.worktrees[1].instances[1]);
    let ends = |end| BTreeMap::from([(web.clone(), end)]);
    model.update(Msg::View(Ok(Snapshot {
        view: first,
        log_ends: ends(1),
    })));
    model.update(Msg::View(Ok(Snapshot {
        view: marks_view(InstanceState::Crashed),
        log_ends: ends(9),
    })));
    let shot = render(&model, 124, 30)?;
    let row = shot.row(0);
    assert!(row.contains("web@feat-map ! •"), "{row}");
    Ok(())
}

#[test]
fn the_name_of_a_gone_tab_is_grey_too() -> TestResult {
    let mut model = model_of(marks_view(InstanceState::Ready), (124, 30));
    let mut without = marks_view(InstanceState::Ready);
    without.worktrees[0]
        .instances
        .retain(|r| r.instance.key.service.0 != "web");
    model.update(Msg::View(Ok(snapshot(without))));
    let shot = render(&model, 124, 30)?;
    let (x, y) = shot
        .find_all("web")
        .into_iter()
        .find(|(_, y)| *y == 0)
        .ok_or("no web tab")?;
    assert_eq!(
        shot.style_at(x, y).fg,
        Some(Color::DarkGray),
        "{}",
        shot.row(0)
    );
    Ok(())
}
