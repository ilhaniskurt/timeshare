use super::*;
use crate::commands::rich::support::{WIDTHS, assert_fits, column_of, look};
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_app::testing::instance;
use timeshare_app::usecases::claims_view::HolderLine;
use timeshare_app::usecases::list::{InstanceView, ListReport};
use timeshare_domain::ids::{InstanceKey, ServiceName};
use timeshare_domain::instance::InstanceState;
use timeshare_domain::session::{HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

fn holder(label: &str, kind: HolderKind, note: Option<&str>, you: bool) -> HolderLine {
    HolderLine {
        label: label.into(),
        session_id: label.into(),
        kind,
        liveness: Liveness::Live,
        note: note.map(str::to_owned),
        mismatch: None,
        is_caller: you,
    }
}

fn shown(
    project: &str,
    service: &str,
    state: InstanceState,
    holders: Vec<HolderLine>,
) -> InstanceView {
    let key = InstanceKey::new(
        ProjectId(project.into()),
        ServiceName(service.into()),
        format!("/w/{project}").into(),
        0,
    );
    let mut inst = instance(key, Timestamp(0));
    inst.state = state;
    inst.url = format!("http://localhost:5{}", service.len());
    InstanceView {
        instance: inst,
        holders,
        fingerprint_now: None,
        stale: None,
        lingering_left: None,
        human_time_left: None,
        free_slots: BTreeMap::default(),
        uptime: Duration::ZERO,
    }
}

fn list(instances: Vec<InstanceView>) -> ListView {
    ListView::from(ListReport {
        instances,
        ..ListReport::default()
    })
}

fn text(v: &ListView, all: bool, columns: usize) -> String {
    let look = look(columns);
    block(v, all, &look).render(&look)
}

fn two() -> ListView {
    list(vec![
        shown(
            "rota-1a2b3c4d",
            "api",
            InstanceState::Ready,
            vec![holder("me", HolderKind::Agent, None, true)],
        ),
        shown(
            "rota-1a2b3c4d",
            "frontend",
            InstanceState::Starting,
            Vec::new(),
        ),
    ])
}

#[test]
fn a_table_has_a_header_and_a_row_for_each_instance_with_aligned_columns() {
    let out = text(&two(), false, 100);
    let rows: Vec<&str> = out.lines().collect();
    assert!(rows[0].trim_start().starts_with("SERVICE"), "{out}");
    for word in ["STATE", "URL", "HELD BY", "CHECKOUT"] {
        assert!(rows[0].contains(word), "{out}");
    }
    let (api, web) = (rows[1], rows[2]);
    assert!(
        api.contains("api") && api.contains("● ready") && api.contains("you"),
        "{out}"
    );
    assert!(
        web.contains("frontend") && web.contains("● starting"),
        "{out}"
    );
    let url = |row: &str| column_of(row, "http://");
    assert_eq!(url(api), url(web), "{out}");
    assert_eq!(column_of(rows[0], "URL"), url(api), "{out}");
    assert!(api.contains("/w/rota-1a2b3c4d"), "{out}");
}

#[test]
fn what_does_not_fit_a_column_is_a_dim_row_under_the_instance() {
    let mut a = shown(
        "rota-1a2b3c4d",
        "api",
        InstanceState::Ready,
        vec![
            holder("me", HolderKind::Agent, None, true),
            holder("alice", HolderKind::Human, Some("on it"), false),
        ],
    );
    a.lingering_left = Some(Duration::from_mins(5));
    a.human_time_left = Some(Duration::from_hours(2));
    a.stale = Some(vec!["deps".into()]);
    let out = text(&list(vec![a]), false, 120);
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows.len(), 3, "{out}");
    assert!(rows[1].contains("you, alice"), "{out}");
    for fact in [
        "alice (human) \"on it\"",
        "lingering, 5m left",
        "human hold, 2h 0m left",
        "stale: deps",
    ] {
        assert!(rows[2].contains(fact), "{fact}: {out}");
    }
}

#[test]
fn a_narrow_terminal_drops_columns_but_keeps_the_url_and_moves_their_facts_down() {
    let v = list(vec![shown(
        "rota-1a2b3c4d",
        "frontend",
        InstanceState::Ready,
        vec![holder("me", HolderKind::Agent, None, true)],
    )]);
    let wide = text(&v, false, 120);
    let url = wide
        .lines()
        .nth(1)
        .and_then(|r| r.split_whitespace().find(|w| w.starts_with("http")))
        .unwrap_or_default()
        .to_owned();
    assert!(!url.is_empty(), "{wide}");
    for columns in [34, 40, 50, 60] {
        let out = text(&v, false, columns);
        assert!(out.contains(&url), "{columns}: {out}");
        assert!(out.contains("frontend"), "{columns}: {out}");
        assert!(out.contains("you"), "{columns}: {out}");
        assert!(out.contains("/w/rota-1a2b3c4d"), "{columns}: {out}");
        assert!(out.contains("ready"), "{columns}: {out}");
        assert_fits(&out, columns);
    }
}

#[test]
fn every_row_fits_at_40_80_and_120() {
    let mut a = shown("rota-1a2b3c4d", "api", InstanceState::Crashed, Vec::new());
    a.lingering_left = Some(Duration::from_mins(59));
    let v = list(vec![
        a,
        shown(
            "rota-1a2b3c4d",
            "frontend",
            InstanceState::Ready,
            Vec::new(),
        ),
    ]);
    for columns in WIDTHS {
        assert_fits(&text(&v, false, columns), columns);
        assert_fits(&text(&v, true, columns), columns);
    }
}

#[test]
fn an_empty_list_is_friendly_and_says_what_to_try() {
    let out = text(&list(Vec::new()), false, 80);
    assert!(
        out.starts_with("  No shared services are running here yet."),
        "{out}"
    );
    assert!(out.ends_with("  try  timeshare up"), "{out}");
    let all = text(&list(Vec::new()), true, 80);
    assert!(all.contains("any project"), "{all}");
    assert!(!all.contains("try"), "{all}");
}

#[test]
fn all_projects_groups_under_a_project_heading() {
    let v = list(vec![
        shown("rota-1a2b3c4d", "api", InstanceState::Ready, Vec::new()),
        shown("blog-00000000", "web", InstanceState::Ready, Vec::new()),
        shown(
            "rota-1a2b3c4d",
            "frontend",
            InstanceState::Ready,
            Vec::new(),
        ),
    ]);
    let out = text(&v, true, 100);
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows[0], "  rota", "{out}");
    assert!(rows[1].starts_with("    SERVICE"), "{out}");
    assert!(rows[2].starts_with("    api"), "{out}");
    assert!(rows[3].starts_with("    frontend"), "{out}");
    let blog = rows.iter().position(|r| *r == "  blog").unwrap_or(0);
    assert!(blog > 3, "{out}");
    assert_eq!(rows[blog - 1], "", "{out}");
}

#[test]
fn projects_with_the_same_name_are_told_apart_by_their_id() {
    let v = list(vec![
        shown("rota-1a2b3c4d", "api", InstanceState::Ready, Vec::new()),
        shown("rota-99999999", "api", InstanceState::Ready, Vec::new()),
    ]);
    let out = text(&v, true, 100);
    assert!(out.contains("  rota-1a2b3c4d\n"), "{out}");
    assert!(out.contains("  rota-99999999\n"), "{out}");
}

#[test]
fn foreign_listeners_and_warnings_are_rows_with_a_mark() {
    let mut v = list(vec![shown(
        "rota-1a2b3c4d",
        "api",
        InstanceState::Ready,
        Vec::new(),
    )]);
    v.foreign.push(ForeignLine {
        port: 3000,
        pid: Some(4242),
        cmd: Some("node".into()),
    });
    v.warnings.push("could not read the config".into());
    let out = text(&v, false, 100);
    assert!(
        out.contains("  ! port 3000 is in use by node (pid 4242), not by timeshare"),
        "{out}"
    );
    assert!(out.contains("  ! could not read the config"), "{out}");
    let empty = {
        let mut e = list(Vec::new());
        e.foreign = std::mem::take(&mut v.foreign);
        text(&e, false, 100)
    };
    assert!(empty.contains("try  timeshare up"), "{empty}");
    assert!(empty.contains("! port 3000"), "{empty}");
}

#[test]
fn an_instance_of_a_worktree_shows_its_branch() {
    let mut a = shown("rota-1a2b3c4d", "api", InstanceState::Ready, Vec::new());
    a.instance.branch = Some("feat/x".into());
    a.instance.worktree = true;
    let out = text(&list(vec![a]), false, 100);
    assert!(out.contains("worktree feat/x"), "{out}");
    assert!(!out.contains("/w/rota"), "{out}");
}

#[test]
fn a_project_row_is_cleaned_of_control_characters() {
    let mut a = shown("rota-1a2b3c4d", "api", InstanceState::Ready, Vec::new());
    a.instance.branch = Some("x\x1b[31my".into());
    a.instance.worktree = true;
    let out = text(&list(vec![a]), false, 100);
    assert!(!out.contains('\x1b'), "{out:?}");
}

#[test]
fn when_the_holders_column_goes_their_notes_come_with_their_names_once() {
    let holders = vec![
        holder("me", HolderKind::Agent, None, true),
        holder("alice", HolderKind::Human, Some("on it"), false),
    ];
    let v = list(vec![shown(
        "rota-1a2b3c4d",
        "api",
        InstanceState::Ready,
        holders,
    )]);
    let out = text(&v, false, 40);
    let joined = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(joined.matches("alice").count(), 1, "{out}");
    assert!(
        joined.contains("held by you, alice (human) \"on it\""),
        "{out}"
    );
}
