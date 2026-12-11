use super::*;
use crate::commands::report::{
    agent_commands, approx, command_list, duration, guard_detail, megabytes, pairs, percent,
    sessions, variants, why_not_joined,
};
use crate::commands::rich::support::{WIDTHS, assert_fits, column_of, look};
use std::path::PathBuf;
use timeshare_domain::telemetry::Tally;

fn summary() -> Summary {
    Summary {
        resolutions: 120,
        repeat_ups: 4,
        joined: 73,
        share_rate: Some(0.61),
        cold: 24,
        cold_rate: Some(0.2),
        unresolved: 6,
        unresolved_rate: Some(0.05),
        forced_here: 3,
        forced_here_rate: Some(0.025),
        restarted_crashed: 1,
        refused_capacity: 2,
        up_by_agent: 100,
        up_by_human: 20,
        miss_groups: vec![("deps".into(), 3)],
        takes_granted: 2,
        takes_refused: 1,
        saved_cold_starts: 73,
        saved_wall_ms: 38 * 60_000,
        saved_cpu_ms: 130 * 60_000,
        saved_mem_gb_h: 1.25,
        cold_p50_ms: Some(12_000),
        cold_p90_ms: Some(40_000),
        uptime_p50_ms: Some(2 * 3_600_000),
        uptime_p90_ms: None,
        peak_process_rss_p50_mb: Some(300),
        peak_process_rss_p90_mb: Some(800),
        cpu_total_ms: Some(90_000),
        instances: 27,
        crashes: 1,
        readiness_failures: 2,
        restarts: 5,
        ports_reassigned: 1,
        reaped_dead: 2,
        reaped_orphans: 3,
        guard_denials: 9,
        sessions_agent: 40,
        sessions_human: 0,
        sessions_called_up: 14,
        subagent_ups: 9,
        variant_ups: 6,
        guard_denied_by_shape: vec![("direct".into(), 3), ("script".into(), 6)],
        guard_denied_subagent: 8,
        commands: vec![("up".into(), 120), ("ls".into(), 30), ("view".into(), 31)],
        commands_mcp: 100,
        commands_cli: 81,
        agent_commands: vec![("up".into(), 120), ("ls".into(), 30)],
        agent_mcp_share: 0.66,
        human_commands: vec![("view".into(), 31)],
        unclassified_commands: vec![("old".into(), 5)],
        mcp_share: Some(0.66),
        errors: vec![("mismatch".into(), 6)],
        raw: Tally::default(),
    }
}

fn report() -> Report {
    let project = |name: &str, id: &str| ProjectSummary {
        id: id.into(),
        name: name.into(),
        first_seen: Some(Timestamp(1_700_000_000_000)),
        last_seen: Some(Timestamp(1_800_000_000_000)),
        summary: summary(),
    };
    Report {
        from: Some(Day::of(Timestamp(1_700_000_000_000))),
        to: Day::of(Timestamp(1_800_000_000_000)),
        month_granular_before: None,
        data_dir: PathBuf::from("/var/state/timeshare/telemetry"),
        total: summary(),
        projects: vec![
            project("rota", "rota-1a2b3c4d"),
            project("blog", "blog-00000000"),
        ],
    }
}

fn request() -> ReportRequest {
    ReportRequest {
        since: Since::Lifetime,
        project: None,
    }
}

fn text(view: &ReportView, req: &ReportRequest, columns: usize) -> String {
    let look = look(columns);
    block(view, req, &look).render(&look)
}

#[test]
fn it_has_a_heading_the_sections_the_projects_and_a_footer() {
    let out = text(&ReportView::Report(report()), &request(), 100);
    let heads: Vec<&str> = out
        .lines()
        .filter(|r| r.starts_with("  ") && !r.starts_with("   ") && !r.contains("  Telemetry"))
        .collect();
    for head in [
        "Sharing",
        "Savings (estimated)",
        "Processes",
        "Agents",
        "You",
        "Before 0.1.3 (caller not recorded)",
        "Errors",
        "Housekeeping",
        "Projects",
    ] {
        assert!(
            heads.contains(&format!("  {head}").as_str()),
            "{head}: {out}"
        );
    }
    assert!(!out.contains("Agent behaviour"), "{out}");
    assert!(out.starts_with("  timeshare report  since "), "{out}");
    assert!(out.contains("2 projects"), "{out}");
    assert!(
        out.trim_end().ends_with("[telemetry] enabled = false"),
        "{out}"
    );
    assert!(
        out.contains("Telemetry stays on this machine; timeshare sends nothing off it."),
        "{out}"
    );
}

#[test]
fn every_fact_of_the_plain_text_is_there() {
    let s = summary();
    let out = text(&ReportView::Report(report()), &request(), 120);
    let facts = [
        s.resolutions.to_string(),
        percent(s.share_rate),
        percent(s.cold_rate),
        percent(s.unresolved_rate),
        percent(s.forced_here_rate),
        s.repeat_ups.to_string(),
        why_not_joined(&s),
        format!("{} granted, {} refused", s.takes_granted, s.takes_refused),
        s.saved_cold_starts.to_string(),
        duration(s.saved_wall_ms),
        duration(s.saved_cpu_ms),
        format!("{:.1} GB·h", s.saved_mem_gb_h),
        s.instances.to_string(),
        approx(s.cold_p50_ms),
        approx(s.cold_p90_ms),
        approx(s.uptime_p50_ms),
        approx(s.uptime_p90_ms),
        megabytes(s.peak_process_rss_p50_mb),
        megabytes(s.peak_process_rss_p90_mb),
        approx(s.cpu_total_ms),
        agent_commands(&s),
        command_list(&s.human_commands),
        command_list(&s.unclassified_commands),
        sessions(&s),
        s.guard_denials.to_string(),
        guard_detail(&s),
        variants(&s),
        pairs(&s.errors, "  ", usize::MAX),
        "/var/state/timeshare/telemetry".to_owned(),
    ];
    for fact in facts {
        assert!(out.contains(&fact), "{fact}: {out}");
    }
}

#[test]
fn the_projects_are_a_table_and_a_shared_name_shows_the_id() {
    let mut r = report();
    r.projects[1].name = "rota".into();
    let out = text(&ReportView::Report(r), &request(), 100);
    let rows: Vec<&str> = out.lines().skip_while(|r| *r != "  Projects").collect();
    assert!(rows[1].trim_start().starts_with("PROJECT"), "{out}");
    assert!(
        rows[2].contains("rota-1a2b3c4d") && rows[3].contains("blog-00000000"),
        "{out}"
    );
    let url = |row: &str| column_of(row, "2023-");
    assert_eq!(url(rows[2]), url(rows[3]), "{out}");
}

#[test]
fn one_project_says_the_agent_numbers_are_not_per_project() {
    let req = ReportRequest {
        since: Since::Lifetime,
        project: Some("rota".into()),
    };
    let out = text(&ReportView::Report(report()), &req, 100);
    assert!(out.contains(", project rota"), "{out}");
    // Agents: commands, sessions, guard denials, variants (per project); You: commands; Errors: errors.
    assert_eq!(out.matches("not tracked per project").count(), 5, "{out}");
    assert!(!out.contains("Before 0.1.3"), "{out}");
}

#[test]
fn the_errors_are_a_section_after_you_and_the_old_block_shows_only_when_there_is_one() {
    let out = text(&ReportView::Report(report()), &request(), 120);
    let at = |needle: &str| out.find(needle).unwrap_or(usize::MAX);
    let (agents, you, before, errors, housekeeping) = (
        at("  Agents\n"),
        at("  You\n"),
        at("  Before 0.1.3"),
        at("  Errors\n"),
        at("  Housekeeping\n"),
    );
    assert!(
        agents < you && you < before && before < errors && errors < housekeeping,
        "{out}"
    );
    assert!(out.find("mismatch 6").is_some_and(|i| i > errors), "{out}");
    assert!(
        out.contains("a start outside timeshare that the guard does not recognise is not counted"),
        "{out}"
    );
    let mut r = report();
    r.total.unclassified_commands.clear();
    r.total.agent_commands.clear();
    r.total.human_commands.clear();
    r.total.guard_denials = 0;
    r.total.guard_denied_by_shape.clear();
    let out = text(&ReportView::Report(r), &request(), 120);
    assert!(!out.contains("Before 0.1.3"), "{out}");
    assert_eq!(out.matches("commands").count(), 2, "{out}");
    assert!(!out.contains("(mcp"), "{out}");
}

#[test]
fn off_and_empty_are_friendly_and_keep_their_facts() {
    let off = ReportView::Off {
        config_path: PathBuf::from("/home/u/.config/timeshare/config.toml"),
    };
    let out = text(&off, &request(), 100);
    assert!(
        out.starts_with("  ! Telemetry is off, so there is no report."),
        "{out}"
    );
    assert!(
        out.contains("set [telemetry] enabled = true in /home/u/.config/timeshare/config.toml"),
        "{out}"
    );
    assert!(out.contains("TIMESHARE_TELEMETRY=1"), "{out}");
    let empty = ReportView::Empty {
        data_dir: PathBuf::from("/d"),
    };
    let ranged = ReportRequest {
        since: Since::Lifetime,
        project: Some("x".into()),
    };
    let out = text(&empty, &ranged, 100);
    assert!(out.starts_with("  No telemetry for project x."), "{out}");
    assert!(out.contains("Data: /d"), "{out}");
}

#[test]
fn every_row_fits_at_40_80_and_120() {
    for columns in WIDTHS {
        for view in [
            ReportView::Report(report()),
            ReportView::Off {
                config_path: PathBuf::from("/a/long/path/to/a/config/that/is/long.toml"),
            },
        ] {
            assert_fits(&text(&view, &request(), columns), columns);
        }
    }
}

#[test]
fn savings_are_green() {
    crossterm::style::Colored::set_ansi_color_disabled(false);
    let look = Look {
        color: true,
        ..look(100)
    };
    let out = block(&ReportView::Report(report()), &request(), &look).render(&look);
    let row = out
        .lines()
        .find(|r| r.contains("cold starts avoided"))
        .unwrap_or_default();
    assert!(row.contains("\x1b[38;5;2m73"), "{row:?}");
}

#[test]
fn a_narrow_terminal_keeps_the_facts_of_a_dropped_project_column_under_the_project() {
    let out = text(&ReportView::Report(report()), &request(), 40);
    let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for fact in ["120", "61%", "2023-11-14", "2027-01-15"] {
        assert!(flat.contains(fact), "{fact}: {out}");
    }
    assert_fits(&out, 40);
}

#[test]
fn the_process_memory_has_the_label_of_the_plain_text() {
    let out = text(&ReportView::Report(report()), &request(), 120);
    assert!(out.contains("peak process memory p50 / p90"), "{out}");
}

#[test]
fn a_narrow_terminal_keeps_a_label_with_its_value_and_wide_values_under_their_label() {
    let out = text(&ReportView::Report(report()), &request(), 40);
    let rows: Vec<&str> = out.lines().collect();
    assert!(rows.contains(&"    up resolutions  120"), "{out}");
    assert!(rows.contains(&"    joined  61%"), "{out}");
    let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("no instance 24 fingerprint differed 6 (deps 3) capacity 2"),
        "{out}"
    );
    // No value is cut into pieces of a few letters; `You` is a title.
    assert!(
        !rows.iter().any(|r| !r.trim().is_empty()
            && *r != "  You"
            && r.trim().len() < 4
            && r.trim().chars().all(char::is_alphabetic)),
        "{out}"
    );
    assert_fits(&out, 40);
}

#[test]
fn guard_detail_is_empty_without_shapes_and_subagent_denials() {
    let mut s = summary();
    s.guard_denied_by_shape.clear();
    s.guard_denied_subagent = 0;
    assert_eq!(guard_detail(&s), "");
}

#[test]
fn variants_count_is_one_phrase() {
    assert_eq!(variants(&summary()), "up with variant 6");
}

#[test]
fn variants_come_after_the_note_about_what_the_guard_does_not_see() {
    let out = text(&ReportView::Report(report()), &request(), 120);
    let at = |needle: &str| out.find(needle).unwrap_or(usize::MAX);
    let (denials, note, variants) = (
        at("guard denials"),
        at("a start outside timeshare that the guard does not recognise is not counted"),
        at("up with variant 6"),
    );
    assert!(denials < note && note < variants, "{out}");
}
