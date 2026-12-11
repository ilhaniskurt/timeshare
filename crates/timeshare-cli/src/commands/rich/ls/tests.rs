use super::*;
use crate::commands::rich::support::{WIDTHS, assert_fits, column_of, look};
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_app::testing::{TestResult, instance};
use timeshare_app::usecases::claims_view::HolderLine;
use timeshare_app::usecases::list::{InstanceView, ListReport};
use timeshare_domain::ids::{InstanceKey, ServiceName, VariantName};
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

fn scope(all_projects: bool) -> Scope {
    Scope {
        all_projects,
        mine: false,
        in_project: true,
    }
}

fn text(v: &ListView, all: bool, columns: usize) -> String {
    let look = look(columns);
    block(v, scope(all), &look).render(&look)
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
fn a_held_instance_says_what_it_waits_for_and_one_without_a_dependency_says_so() -> TestResult {
    use timeshare_domain::instance::{Blocker, Hold};
    let mut held = shown("rota-1a2b3c4d", "web", InstanceState::Starting, Vec::new());
    let blocker = |service: &str| Blocker {
        instance: timeshare_domain::ids::InstanceId(format!("{service}-1")),
        generation: held.instance.generation.clone(),
        service: ServiceName(service.into()),
    };
    held.instance.hold = Some(Hold {
        waits_for: vec![blocker("api"), blocker("db")],
        until: Timestamp(9),
    });
    let mut lonely = shown("rota-1a2b3c4d", "docs", InstanceState::Ready, Vec::new());
    lonely.instance.missing_deps = vec![ServiceName("api".into())];
    let v = list(vec![held, lonely]);

    let out = text(&v, false, 120);

    assert!(out.contains("● starting (waiting for api, db)"), "{out}");
    assert!(out.contains("docs (without api)"), "{out}");
    for columns in WIDTHS {
        assert_fits(&text(&v, false, columns), columns);
    }
    let narrow = text(&v, false, 40);
    assert!(
        narrow.contains("starting (waiting for api, db)"),
        "{narrow}"
    );
    let json = serde_json::to_value(&v)?;
    assert_eq!(json["instances"][0]["waiting_for"][1], "db");
    Ok(())
}

#[test]
fn a_stale_hold_of_an_instance_that_is_not_starting_shows_no_waiting_words() -> TestResult {
    use timeshare_domain::instance::{Blocker, Hold, StopReason};
    let stopping = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    let mut stale = shown("rota-1a2b3c4d", "web", stopping, Vec::new());
    stale.instance.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: timeshare_domain::ids::InstanceId("api-1".into()),
            generation: stale.instance.generation.clone(),
            service: ServiceName("api".into()),
        }],
        until: Timestamp(9),
    });
    let v = list(vec![stale]);

    let out = text(&v, false, 120);

    assert!(
        out.contains("stopping") && !out.contains("waiting"),
        "{out}"
    );
    let json = serde_json::to_value(&v)?;
    assert!(json["instances"][0].get("waiting_for").is_none(), "{json}");
    Ok(())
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
fn a_variant_instance_shows_its_variant_next_to_its_place_at_every_width() {
    let mut a = shown("rota-1a2b3c4d", "api", InstanceState::Ready, Vec::new());
    a.instance.key = a
        .instance
        .key
        .clone()
        .in_variant(Some(VariantName("testdb".into())));
    let plain = shown("rota-1a2b3c4d", "web", InstanceState::Ready, Vec::new());
    let v = list(vec![a, plain]);
    for width in WIDTHS {
        let out = text(&v, false, width);
        assert_eq!(out.matches("variant testdb").count(), 1, "{width}: {out}");
        assert_fits(&out, width);
    }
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

fn holder_with(label: &str, mismatch: Option<Vec<String>>) -> HolderLine {
    HolderLine {
        mismatch,
        ..holder(label, HolderKind::Agent, None, false)
    }
}

fn with_scope(v: &ListView, scope: Scope, columns: usize) -> String {
    let look = look(columns);
    block(v, scope, &look).render(&look)
}

#[test]
fn an_empty_list_says_why_by_what_was_asked_and_where() {
    let empty = list(Vec::new());
    let ask = |all_projects, mine, in_project| {
        let scope = Scope {
            all_projects,
            mine,
            in_project,
        };
        with_scope(&empty, scope, 100)
    };
    let mine = ask(false, true, true);
    assert!(
        mine.starts_with("  You hold no running services here."),
        "{mine}"
    );
    assert!(!mine.contains("timeshare up"), "{mine}");
    let outside = ask(false, false, false);
    assert!(outside.contains("no timeshare.toml"), "{outside}");
    assert!(!outside.contains("timeshare up"), "{outside}");
    assert!(
        outside.ends_with("try  timeshare ls --all-projects"),
        "{outside}"
    );
    assert!(ask(false, false, true).ends_with("try  timeshare up"));
}

#[test]
fn a_third_holder_and_one_with_a_mismatch_are_never_lost_in_a_wide_terminal() {
    let holders = vec![
        holder("me", HolderKind::Agent, None, true),
        holder("alice", HolderKind::Agent, None, false),
        holder("bob", HolderKind::Agent, None, false),
        holder_with("carol", Some(vec!["deps".into()])),
    ];
    let v = list(vec![shown(
        "rota-1a2b3c4d",
        "api",
        InstanceState::Ready,
        holders,
    )]);
    let out = text(&v, false, 160);
    let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("you, alice +2"), "{out}");
    assert!(
        flat.contains("also held by bob, carol (mismatch: deps)"),
        "{out}"
    );
}

#[test]
fn the_groups_of_a_mismatch_stay_when_the_holders_column_goes() {
    let holders = vec![holder_with("carol", Some(vec!["deps".into()]))];
    let v = list(vec![shown(
        "rota-1a2b3c4d",
        "api",
        InstanceState::Ready,
        holders,
    )]);
    let out = text(&v, false, 40);
    let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("held by carol (mismatch: deps)"), "{out}");
}

#[test]
fn a_url_that_does_not_fit_beside_a_long_name_moves_under_it_whole() {
    let v = list(vec![shown(
        "rota-1a2b3c4d",
        "a-service-with-a-very-long-name",
        InstanceState::Ready,
        Vec::new(),
    )]);
    let url = &v.instances[0].url.clone();
    for columns in [40, 50] {
        let out = text(&v, false, columns);
        assert!(out.contains(url.as_str()), "{columns}: {out}");
        assert!(!out.contains('…'), "{columns}: {out}");
        assert_fits(&out, columns);
    }
}

#[test]
fn the_columns_of_every_project_have_the_same_widths() {
    let v = list(vec![
        shown("rota-1a2b3c4d", "api", InstanceState::Ready, Vec::new()),
        shown(
            "blog-00000000",
            "a-longer-service",
            InstanceState::Starting,
            Vec::new(),
        ),
    ]);
    let out = text(&v, true, 120);
    let urls: Vec<Option<usize>> = out
        .lines()
        .filter(|r| r.contains("http://"))
        .map(|r| column_of(r, "http://"))
        .collect();
    assert_eq!(urls.len(), 2, "{out}");
    assert_eq!(urls[0], urls[1], "{out}");
}

#[test]
fn the_notes_never_start_or_end_with_a_separator_at_any_width() {
    let mut a = shown(
        "rota-1a2b3c4d",
        "api",
        InstanceState::Ready,
        vec![holder(
            "me",
            HolderKind::Agent,
            Some("a note about it"),
            true,
        )],
    );
    a.lingering_left = Some(Duration::from_mins(5));
    a.human_time_left = Some(Duration::from_hours(2));
    a.stale = Some(vec!["deps".into()]);
    let v = list(vec![a]);
    for columns in [34, 40, 50, 60, 80, 120] {
        let out = text(&v, false, columns);
        for row in out.lines() {
            assert!(
                !row.trim().starts_with('·') && !row.trim().ends_with('·'),
                "{columns}: {out}"
            );
        }
        assert_fits(&out, columns);
    }
}
