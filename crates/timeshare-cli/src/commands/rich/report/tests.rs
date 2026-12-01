use super::*;
use crate::commands::report::{
    approx, commands, duration, megabytes, pairs, percent, why_not_joined,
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
        sessions_human: 7,
        commands: vec![("up".into(), 120), ("ls".into(), 30)],
        commands_mcp: 100,
        commands_cli: 50,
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
fn it_has_a_heading_five_sections_the_projects_and_a_footer() {
    let out = text(&ReportView::Report(report()), &request(), 100);
    let heads: Vec<&str> = out
        .lines()
        .filter(|r| r.starts_with("  ") && !r.starts_with("   ") && !r.contains("  Telemetry"))
        .collect();
    for head in [
        "Sharing",
        "Savings (estimated)",
        "Processes",
        "Agent behaviour",
        "Housekeeping",
        "Projects",
    ] {
        assert!(
            heads.contains(&format!("  {head}").as_str()),
            "{head}: {out}"
        );
    }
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
        commands(&s),
        format!("agent {}  human {}", s.sessions_agent, s.sessions_human),
        s.guard_denials.to_string(),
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
    assert_eq!(out.matches("not tracked per project").count(), 4, "{out}");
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
