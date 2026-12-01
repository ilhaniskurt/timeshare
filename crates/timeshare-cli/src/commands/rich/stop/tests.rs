use super::*;
use crate::commands::dev_text::down_view;
use crate::commands::rich::support::{WIDTHS, assert_fits, look};
use crate::commands::stop::StopView;
use timeshare_app::usecases::claims_view::HolderLine;
use timeshare_app::usecases::dev::{DownReport, DownTarget};
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::session::{HolderKind, Liveness};

fn text(block: &Block, columns: usize) -> String {
    block.render(&look(columns))
}

fn target(service: &str) -> DownTarget {
    DownTarget {
        service: ServiceName(service.into()),
        instance: InstanceId(format!("demo.{service}.1.0")),
    }
}

fn holder(label: &str) -> HolderLine {
    HolderLine {
        label: label.into(),
        session_id: label.into(),
        kind: HolderKind::Agent,
        liveness: Liveness::Live,
        note: Some("busy".into()),
        mismatch: None,
        is_caller: false,
    }
}

#[test]
fn stop_says_what_stops_and_what_stays_up_for_its_holders() {
    let view = StopView::from(timeshare_app::usecases::stop::StopReport {
        stopped: vec![InstanceId("demo.api.1.0".into())],
        kept: vec![(InstanceId("demo.web.1.0".into()), vec![holder("s-ab12")])],
        warnings: vec!["could not signal x".into()],
    });
    let out = text(&one(&view), 100);
    assert!(out.contains("  ✔ stopping demo.api.1.0"), "{out}");
    assert!(out.contains("  ✔ left demo.web.1.0"), "{out}");
    assert!(out.contains("    keeps running for s-ab12 \"busy\""), "{out}");
    assert!(out.contains("  ! could not signal x"), "{out}");
}

#[test]
fn down_has_a_row_for_each_service_and_a_hint_for_what_is_still_held() {
    let report = DownReport {
        cancelled: vec![],
        stopped: vec![target("api")],
        kept: vec![(target("web"), vec![holder("alice")])],
        still_held: vec![ServiceName("db".into())],
        warnings: vec!["note".into()],
    };
    let out = text(&down(&down_view(&report)), 100);
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows[0], "  ✔ api  stopped", "{out}");
    assert!(rows[1].starts_with("  ○ web  kept"), "{out}");
    assert!(rows[1].contains("for alice \"busy\""), "{out}");
    assert!(out.contains("  ! db is still held by you"), "{out}");
    assert!(out.contains("try  timeshare dev down --all"), "{out}");
    assert!(out.contains("  ! note"), "{out}");
    for columns in WIDTHS {
        assert_fits(&text(&down(&down_view(&report)), columns), columns);
    }
}

#[test]
fn nothing_to_stop_and_cancelled_launches() {
    assert_eq!(text(&down(&down_view(&DownReport::default())), 80), "  Nothing to stop.");
    assert_eq!(text(&nothing(), 80), "  Nothing stopped.");
    let one = DownReport {
        cancelled: vec![timeshare_domain::dev_run::DevRunId("r1".into())],
        ..DownReport::default()
    };
    assert_eq!(text(&down(&down_view(&one)), 80), "  ✔ cancelled 1 launch");
}

#[test]
fn the_hint_for_what_is_still_held_is_given_once_and_indented() {
    let report = DownReport {
        still_held: vec![ServiceName("db".into()), ServiceName("cache".into())],
        ..DownReport::default()
    };
    let out = text(&down(&down_view(&report)), 100);
    assert_eq!(out.matches("try  timeshare dev down --all").count(), 1, "{out}");
    assert!(out.ends_with("\n    try  timeshare dev down --all"), "{out}");
}
