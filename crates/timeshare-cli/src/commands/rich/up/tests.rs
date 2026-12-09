use super::*;
use crate::commands::rich::support::{WIDTHS, assert_fits, column_of, look};
use std::collections::BTreeMap;
use timeshare_app::usecases::claims_view::HolderLine;
use timeshare_app::usecases::up::{ServiceReport, UpAction};
use timeshare_domain::ids::{CapabilityName, InstanceId, ServiceName};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::session::{HolderKind, Liveness};

fn holder(label: &str, note: Option<&str>, you: bool) -> HolderLine {
    HolderLine {
        label: label.into(),
        session_id: label.into(),
        kind: HolderKind::Agent,
        liveness: Liveness::Live,
        note: note.map(str::to_owned),
        mismatch: None,
        is_caller: you,
    }
}

fn service(name: &str, action: UpAction, readiness: Option<ReadinessOutcome>) -> ServiceView {
    ServiceView::from(&ServiceReport {
        service: ServiceName(name.into()),
        instance: InstanceId(format!("demo.{name}.1.0")),
        url: format!("http://localhost:50{}", name.len()),
        port: 7078,
        action,
        variant: None,
        readiness,
        holders: vec![
            holder("me", None, true),
            holder("s-ab12", Some("editing map SSE"), false),
        ],
        capabilities: BTreeMap::from([(CapabilityName("upstream".into()), true)]),
        stale: None,
        warnings: Vec::new(),
        waited_for: Vec::new(),
        without: Vec::new(),
    })
}

fn text(services: &[ServiceView], columns: usize) -> String {
    let look = look(columns);
    block_with(services, &look, &Took::new()).render(&look)
}

#[test]
fn a_ready_service_is_a_check_mark_its_state_url_and_what_was_done() {
    let out = text(
        &[service(
            "api",
            UpAction::Started,
            Some(ReadinessOutcome::Answered),
        )],
        100,
    );
    let first = out.lines().next().unwrap_or_default();
    assert!(first.starts_with("  ✔ api"), "{out}");
    for fact in ["ready", "http://localhost:503", "started"] {
        assert!(first.contains(fact), "{fact}: {out}");
    }
}

#[test]
fn holders_and_capabilities_are_one_dim_row() {
    let out = text(
        &[service(
            "api",
            UpAction::Joined,
            Some(ReadinessOutcome::Answered),
        )],
        100,
    );
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows.len(), 2, "{out}");
    assert_eq!(
        rows[1],
        "    held by you, s-ab12 \"editing map SSE\" · upstream: on"
    );
}

#[test]
fn a_service_that_only_listens_has_a_warning_mark_and_columns_align() {
    let out = text(
        &[
            service("api", UpAction::Started, Some(ReadinessOutcome::Answered)),
            service(
                "frontend",
                UpAction::Joined,
                Some(ReadinessOutcome::Listening),
            ),
        ],
        120,
    );
    let rows: Vec<&str> = out.lines().filter(|r| r.contains("http://")).collect();
    assert!(rows[0].starts_with("  ✔ api"), "{out}");
    assert!(rows[1].starts_with("  ! frontend"), "{out}");
    assert!(rows[1].contains("listening"), "{out}");
    let url = |row: &str| column_of(row, "http://");
    assert_eq!(url(rows[0]), url(rows[1]), "{out}");
}

#[test]
fn a_service_that_was_not_waited_for_is_starting() {
    let out = text(&[service("api", UpAction::Started, None)], 100);
    assert!(out.starts_with("  ! api"), "{out}");
    assert!(out.contains("starting"), "{out}");
}

#[test]
fn a_mismatch_join_and_the_warnings_are_rows_with_a_mark_under_the_service() {
    let mut view = service(
        "api",
        UpAction::JoinedDespiteMismatch {
            groups: vec!["deps".into(), "other".into()],
        },
        Some(ReadinessOutcome::Answered),
    );
    view.warnings = vec!["listening but not answering yet".into()];
    view.stale = Some(vec!["deps".into()]);
    let out = text(&[view], 100);
    assert!(out.starts_with("  ! api"), "{out}");
    assert!(
        out.contains("    ! joined despite mismatch (deps, other)"),
        "{out}"
    );
    assert!(out.contains("    ! stale: deps"), "{out}");
    assert!(
        out.contains("    ! listening but not answering yet"),
        "{out}"
    );
}

#[test]
fn every_row_fits_at_40_80_and_120_and_a_dropped_column_moves_its_fact_down() {
    let services = [
        service("api", UpAction::Started, Some(ReadinessOutcome::Answered)),
        service(
            "frontend",
            UpAction::Joined,
            Some(ReadinessOutcome::Listening),
        ),
    ];
    for columns in WIDTHS {
        let out = text(&services, columns);
        assert_fits(&out, columns);
        assert!(out.contains("http://localhost:508"), "{columns}: {out}");
    }
    let narrow = text(&services, 40);
    assert!(narrow.contains("listening"), "{narrow}");
}

#[test]
fn a_dropped_action_moves_to_the_row_under_the_service() {
    let out = text(
        &[service(
            "frontend",
            UpAction::Started,
            Some(ReadinessOutcome::Answered),
        )],
        40,
    );
    let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("started"), "{out}");
    assert!(flat.contains("http://localhost:508"), "{out}");
    assert_fits(&out, 40);
}

#[test]
fn a_url_that_does_not_fit_beside_a_long_name_moves_under_it_whole() {
    let mut s = service(
        "a-service-with-a-very-long-name",
        UpAction::Joined,
        Some(ReadinessOutcome::Answered),
    );
    s.url = "http://localhost:50123/with/a/path".into();
    for columns in [40, 50] {
        let out = text(std::slice::from_ref(&s), columns);
        assert!(
            out.contains("http://localhost:50123/with/a/path"),
            "{columns}: {out}"
        );
        assert!(!out.contains('…'), "{columns}: {out}");
        assert_fits(&out, columns);
    }
}

#[test]
fn a_warning_of_several_lines_keeps_its_lines() {
    let mut s = service("api", UpAction::Started, Some(ReadinessOutcome::Answered));
    s.warnings = vec!["first line\n  second line\n    ^ caret".into()];
    let out = text(&[s], 100);
    assert!(out.contains("    ! first line\n"), "{out}");
    assert!(out.contains("\n        second line\n"), "{out}");
    assert!(out.contains("\n          ^ caret"), "{out}");
}

fn took_text_of(services: &[ServiceView], took: &Took, columns: usize) -> String {
    let look = look(columns);
    block_with(services, &look, took).render(&look)
}

#[test]
fn the_summary_says_how_long_a_waited_for_service_took_and_only_that_one() {
    let ready = Some(ReadinessOutcome::Answered);
    let services = [
        service("api", UpAction::Started, ready),
        service("web", UpAction::Joined, ready),
    ];
    let took = Took::from([("api".to_owned(), Duration::from_millis(4300))]);
    let out = took_text_of(&services, &took, 100);
    let rows: Vec<&str> = out.lines().filter(|r| r.contains("✔")).collect();
    assert!(rows[0].ends_with("started  4.3s"), "{out}");
    assert!(rows[1].trim_end().ends_with("joined"), "{out}");
    assert!(!rows[1].contains("0."), "{out}");
}

#[test]
fn without_times_the_summary_is_what_it_was() {
    let ready = Some(ReadinessOutcome::Answered);
    let services = [service("api", UpAction::Started, ready)];
    let with = took_text_of(&services, &Took::new(), 100);
    assert!(!with.contains("TOOK") && !with.contains("0."), "{with}");
}

#[test]
fn the_time_is_the_last_column_to_stay_when_the_terminal_is_narrow() {
    let ready = Some(ReadinessOutcome::Answered);
    let services = [service("api", UpAction::Started, ready)];
    let took = Took::from([("api".to_owned(), Duration::from_millis(4300))]);
    let wide = took_text_of(&services, &took, 100);
    let narrow = took_text_of(&services, &took, 40);
    assert!(
        wide.lines().next().unwrap_or_default().contains("4.3s"),
        "{wide}"
    );
    assert!(
        narrow.lines().next().unwrap_or_default().contains("4.3s"),
        "{narrow}"
    );
    assert!(
        !narrow
            .lines()
            .next()
            .unwrap_or_default()
            .contains("started"),
        "{narrow}"
    );
}

#[test]
fn the_note_of_a_dev_run_service_is_a_dim_fact_before_the_rest() {
    let ready = Some(ReadinessOutcome::Answered);
    let mut api = service("api", UpAction::Started, ready);
    api.holders.clear();
    api.capabilities.clear();
    api.note = Some("started by s-ab12".into());
    let out = text(&[api], 100);
    let row = out.lines().nth(1).unwrap_or_default();
    assert_eq!(row.trim(), "started by s-ab12", "{out}");
}

#[test]
fn a_variant_instance_shows_its_variant_beside_the_service() {
    let mut view = service("api", UpAction::Started, Some(ReadinessOutcome::Answered));
    view.variant = Some("testdb".into());
    for width in WIDTHS {
        let out = text(std::slice::from_ref(&view), width);
        assert!(out.contains("testdb"), "{width}: {out}");
        assert_fits(&out, width);
    }
    let plain = text(
        &[service(
            "api",
            UpAction::Started,
            Some(ReadinessOutcome::Answered),
        )],
        100,
    );
    assert!(!plain.contains("testdb"), "{plain}");
}

#[test]
fn a_service_without_a_dependency_has_it_dim_after_its_name_and_a_reconnect_is_reconnected() {
    let mut view = service(
        "api",
        UpAction::Reconnected { despite: None },
        Some(ReadinessOutcome::Answered),
    );
    view.without = vec!["db".into(), "cache".into()];
    for width in WIDTHS {
        let out = text(std::slice::from_ref(&view), width);
        assert!(out.contains("api (without db, cache)"), "{width}: {out}");
        assert_fits(&out, width);
    }
    let first = text(std::slice::from_ref(&view), 100);
    let first = first.lines().next().unwrap_or_default();
    assert!(first.contains("reconnected"), "{first}");
    assert!(!first.contains("restarted"), "{first}");
    let plain = text(
        &[service(
            "api",
            UpAction::Joined,
            Some(ReadinessOutcome::Answered),
        )],
        100,
    );
    assert!(!plain.contains("without"), "{plain}");
}

#[test]
fn the_without_part_is_dim_and_the_name_is_not() {
    let mut view = service("api", UpAction::Started, Some(ReadinessOutcome::Answered));
    view.without = vec!["db".into()];
    let line = service_name(&view);
    let colored = Look {
        rich: true,
        color: true,
        width: 80,
    };
    let out = line.render(&colored);
    let dim = "\x1b[2m";
    assert!(out.contains(&format!("{dim} (without db)")), "{out:?}");
    assert!(!out.contains(&format!("{dim}api")), "{out:?}");
}

#[test]
fn a_reconnect_despite_a_mismatch_says_reconnected_and_the_groups_in_a_warning_row() {
    let view = service(
        "api",
        UpAction::Reconnected {
            despite: Some(vec!["deps".into()]),
        },
        Some(ReadinessOutcome::Answered),
    );
    let out = text(std::slice::from_ref(&view), 100);
    let rows: Vec<&str> = out.lines().collect();
    assert!(
        rows[0].contains("reconnected") && rows[0].starts_with("  ! api"),
        "{out}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("! reconnected despite mismatch (deps)")),
        "{out}"
    );
    assert!(!out.contains("joined"), "{out}");
}
