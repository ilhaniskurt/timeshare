//! `report`: a heading with the span, sections of labelled values, the projects as a table and a
//! dim footer. The savings are green: they are what the tool is for. Every fact of the plain
//! text is here.

use super::{bold, dim, indented, plain, tone, warn_rows};
use crate::commands::report::{
    BEFORE_TITLE, GUARD_BLIND_SPOT, LOCAL_ONLY, NOT_PER_PROJECT, agent_commands, approx,
    command_list, count, duration, guard_detail, megabytes, or_dash, pairs, percent, sessions,
    variants, why_not_joined,
};
use crate::term::block::{Block, INDENT};
use crate::term::look::Look;
use crate::term::table::{ALWAYS, Column, fit, home_path, section};
use crate::term::{Line, Tone};
use std::path::Path;
use timeshare_app::usecases::report::{ProjectSummary, Report, ReportRequest, ReportView, Summary};
use timeshare_domain::telemetry::{Day, Since};
use timeshare_domain::time::Timestamp;

/// A value needs this many columns beside the labels, or the report uses the narrow layout.
const NARROW_VALUE: usize = 24;

/// A value in a section: its label and the line that shows it.
type Fact = (&'static str, Line);

/// A section: its title, its values, a dim note under them and the values that follow the note.
type Section = (&'static str, Vec<Fact>, Option<&'static str>, Vec<Fact>);

fn value(text: impl Into<String>) -> Line {
    tone(Tone::Bold, text)
}

/// The text of `report`.
pub(crate) fn block(view: &ReportView, req: &ReportRequest, look: &Look) -> Block {
    let mut block = Block::new();
    match view {
        ReportView::Off { config_path } => {
            warn_rows(
                &mut block,
                &["Telemetry is off, so there is no report.".to_owned()],
            );
            block.wrapped_in(
                2,
                dim(format!(
                    "Turn it on: set [telemetry] enabled = true in {}, or set TIMESHARE_TELEMETRY=1.",
                    home_path(config_path)
                )),
                0,
            );
            block.gap();
            block.wrapped(dim(LOCAL_ONLY), 0);
        }
        ReportView::Empty { data_dir } => {
            let ranged = req.since != Since::Lifetime;
            let first = match (&req.project, ranged) {
                (Some(name), false) => format!("No telemetry for project {name}."),
                (Some(name), true) => format!("No telemetry for project {name} in this range."),
                (None, true) => "No telemetry in this range.".to_owned(),
                (None, false) => "No telemetry yet.".to_owned(),
            };
            block.wrapped(plain(first), 0);
            block.gap();
            footer(&mut block, data_dir);
        }
        ReportView::Report(r) => report(&mut block, r, req, look.width.saturating_sub(INDENT)),
    }
    block
}

fn footer(block: &mut Block, data_dir: &Path) {
    block.wrapped(dim(LOCAL_ONLY), 0);
    // The path is not cut: a person copies it.
    block.long(0, dim(format!("Data: {}", home_path(data_dir))));
    block.wrapped(dim("Turn off: [telemetry] enabled = false"), 10);
}

fn fact_rows(block: &mut Block, facts: Vec<Fact>, keys: usize, narrow: bool, room: usize) {
    for (label, line) in facts {
        if !narrow {
            let row = Line::new()
                .text(Tone::Dim, format!("{label:<keys$}"))
                .text(Tone::Plain, "  ")
                .append(line);
            block.wrapped_in(2, row, keys + 2);
            continue;
        }
        let own = label.chars().count() + 2 + line.width();
        if own + 2 <= room {
            let row = dim(label).text(Tone::Plain, "  ").append(line);
            block.wrapped_in(2, row, 0);
        } else {
            block.line(indented(2, dim(label)));
            block.wrapped_in(4, line, 0);
        }
    }
}

fn report(block: &mut Block, r: &Report, req: &ReportRequest, room: usize) {
    head(block, r, req);
    let one_project = req.project.is_some();
    let mut sections: Vec<Section> = vec![
        ("Sharing", sharing(&r.total), None, Vec::new()),
        ("Savings (estimated)", savings(&r.total), None, Vec::new()),
        ("Processes", processes(&r.total), None, Vec::new()),
        (
            "Agents",
            agents(&r.total, one_project),
            (!one_project).then_some(GUARD_BLIND_SPOT),
            after_the_note(&r.total),
        ),
        ("You", you(&r.total, one_project), None, Vec::new()),
    ];
    if !one_project && !r.total.unclassified_commands.is_empty() {
        sections.push((
            BEFORE_TITLE,
            vec![(
                "commands",
                plain(command_list(&r.total.unclassified_commands)),
            )],
            None,
            Vec::new(),
        ));
    }
    sections.push(("Errors", errors(&r.total, one_project), None, Vec::new()));
    sections.push(("Housekeeping", housekeeping(&r.total), None, Vec::new()));
    for (title, facts, note, after) in sections {
        block.gap();
        block.line(section(title));
        let keys = facts
            .iter()
            .chain(&after)
            .map(|(label, _)| label.chars().count())
            .max()
            .unwrap_or(0);
        // In a narrow terminal the labels would leave no room for a value: a row that fits
        // stays on one line with its own label, and one that does not puts the value under.
        let narrow = room.saturating_sub(2 + keys + 2) < NARROW_VALUE;
        fact_rows(block, facts, keys, narrow, room);
        if let Some(note) = note {
            block.wrapped_in(2, dim(note), 0);
        }
        fact_rows(block, after, keys, narrow, room);
    }
    block.gap();
    block.line(section("Projects"));
    projects(block, r, room);
    block.gap();
    footer(block, &r.data_dir);
}

fn head(block: &mut Block, r: &Report, req: &ReportRequest) {
    let span = if let Some(from) = r.from {
        format!("since {from} ({from} .. {})", r.to)
    } else {
        let first = r.total.raw.first_seen.map_or(r.to, Day::of);
        format!("lifetime ({first} .. {})", r.to)
    };
    let filter = req
        .project
        .as_ref()
        .map_or(String::new(), |p| format!(", project {p}"));
    block.wrapped(
        bold("timeshare report").append(dim(format!(
            "  {span}, {}{filter}",
            count(r.projects.len(), "project")
        ))),
        2,
    );
    if let Some(day) = r.month_granular_before {
        block.line(dim(format!("before {day}: month granularity")));
    }
}

fn sharing(t: &Summary) -> Vec<Fact> {
    vec![
        ("up resolutions", value(t.resolutions.to_string())),
        ("joined", value(percent(t.share_rate))),
        ("cold", value(percent(t.cold_rate))),
        ("unresolved", value(percent(t.unresolved_rate))),
        ("forced here", value(percent(t.forced_here_rate))),
        ("repeat ups", value(t.repeat_ups.to_string())),
        ("why not joined", plain(why_not_joined(t))),
        (
            "overtakes",
            plain(format!(
                "{} granted, {} refused",
                t.takes_granted, t.takes_refused
            )),
        ),
    ]
}

fn savings(t: &Summary) -> Vec<Fact> {
    let good = |text: String| tone(Tone::Good, text);
    vec![
        ("cold starts avoided", good(t.saved_cold_starts.to_string())),
        ("wall time", good(format!("~{}", duration(t.saved_wall_ms)))),
        ("CPU", good(format!("~{}", duration(t.saved_cpu_ms)))),
        ("memory", good(format!("~{:.1} GB·h", t.saved_mem_gb_h))),
    ]
}

fn processes(t: &Summary) -> Vec<Fact> {
    let pair = |p50: String, p90: String| value(format!("{p50}  /  {p90}"));
    vec![
        ("instances", value(t.instances.to_string())),
        (
            "cold start p50 / p90",
            pair(approx(t.cold_p50_ms), approx(t.cold_p90_ms)),
        ),
        (
            "uptime p50 / p90",
            pair(approx(t.uptime_p50_ms), approx(t.uptime_p90_ms)),
        ),
        (
            "peak process memory p50 / p90",
            pair(
                megabytes(t.peak_process_rss_p50_mb),
                megabytes(t.peak_process_rss_p90_mb),
            ),
        ),
        ("total CPU", value(approx(t.cpu_total_ms))),
        ("crashes", value(t.crashes.to_string())),
        (
            "readiness failures",
            value(t.readiness_failures.to_string()),
        ),
        ("restarts", value(t.restarts.to_string())),
    ]
}

fn agents(t: &Summary, one_project: bool) -> Vec<Fact> {
    if one_project {
        let none = || dim(NOT_PER_PROJECT);
        return vec![
            ("commands", none()),
            ("sessions", none()),
            ("guard denials", none()),
        ];
    }
    vec![
        ("commands", plain(agent_commands(t))),
        ("sessions", plain(sessions(t))),
        (
            "guard denials",
            value(t.guard_denials.to_string()).text(Tone::Dim, guard_detail(t)),
        ),
    ]
}

/// The `variants` row sits under the note about what the guard does not see.
fn after_the_note(t: &Summary) -> Vec<Fact> {
    vec![("variants", plain(variants(t)))]
}

fn you(t: &Summary, one_project: bool) -> Vec<Fact> {
    let commands = if one_project {
        dim(NOT_PER_PROJECT)
    } else {
        plain(command_list(&t.human_commands))
    };
    vec![("commands", commands)]
}

/// Errors have no caller kind, so they are not part of `Agents` or `You`.
fn errors(t: &Summary, one_project: bool) -> Vec<Fact> {
    let errors = if one_project {
        dim(NOT_PER_PROJECT)
    } else {
        plain(pairs(&t.errors, "  ", usize::MAX))
    };
    vec![("errors", errors)]
}

fn housekeeping(t: &Summary) -> Vec<Fact> {
    vec![
        ("ports reassigned", value(t.ports_reassigned.to_string())),
        ("dead reaped", value(t.reaped_dead.to_string())),
        ("orphans reaped", value(t.reaped_orphans.to_string())),
    ]
}

/// The projects as a table. Projects that share a name are told apart by their full id.
fn projects(block: &mut Block, r: &Report, room: usize) {
    let label = |p: &ProjectSummary| {
        let shared = r.projects.iter().filter(|o| o.name == p.name).count() > 1;
        if shared { p.id.clone() } else { p.name.clone() }
    };
    let day = |t: Option<Timestamp>| or_dash(t.map(|t| Day::of(t).to_string()));
    let each = |cell: &dyn Fn(&ProjectSummary) -> Line| -> Vec<Line> {
        r.projects.iter().map(cell).collect()
    };
    let columns = vec![
        Column::new("PROJECT", ALWAYS, each(&|p| bold(label(p)))),
        Column::new("UP", 3, each(&|p| plain(p.summary.resolutions.to_string()))),
        Column::new("JOINED", 4, each(&|p| plain(percent(p.summary.share_rate)))),
        Column::new("FIRST SEEN", 2, each(&|p| dim(day(p.first_seen)))),
        Column::new("LAST SEEN", 1, each(&|p| dim(day(p.last_seen)))),
    ];
    let fitted = fit(columns, true, room.saturating_sub(2));
    let mut lines = fitted.lines.into_iter();
    if let Some(header) = lines.next() {
        block.line(indented(2, header));
    }
    for (project, row) in r.projects.iter().zip(lines) {
        block.line(indented(2, row));
        let left_out = |header: &str| !fitted.kept.contains(&header);
        let mut facts = Vec::new();
        if left_out("UP") {
            facts.push(format!("up {}", project.summary.resolutions));
        }
        if left_out("JOINED") {
            facts.push(format!("joined {}", percent(project.summary.share_rate)));
        }
        if left_out("FIRST SEEN") {
            facts.push(format!("first seen {}", day(project.first_seen)));
        }
        if left_out("LAST SEEN") {
            facts.push(format!("last seen {}", day(project.last_seen)));
        }
        block.facts(4, facts.into_iter().map(dim).collect());
    }
}

#[cfg(test)]
mod tests;
