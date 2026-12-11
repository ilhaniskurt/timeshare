//! `timeshare report [--since S] [--project NAME]`.

use super::{Ctx, plural, rich};
use crate::output::Done;
use crate::term::live::wait;
use timeshare_app::usecases::report::{
    ProjectSummary, Report, ReportRequest, ReportView, Summary, report,
};
use timeshare_domain::telemetry::{Day, Since};
use timeshare_domain::time::Timestamp;

pub(super) const LOCAL_ONLY: &str =
    "Telemetry stays on this machine; timeshare sends nothing off it.";
/// Commands, errors, sessions and guard denials are recorded without a project.
pub(super) const NOT_PER_PROJECT: &str = "not tracked per project";
pub(super) const BEFORE_TITLE: &str = "Before 0.1.3 (caller not recorded)";
pub(super) const GUARD_BLIND_SPOT: &str =
    "a start outside timeshare that the guard does not recognise is not counted";

/// Exits 0 for every outcome of a successful read, also when telemetry is off or empty.
pub(crate) fn run(ctx: &Ctx, since: Option<Since>, project: Option<String>) -> Done {
    let req = ReportRequest {
        since: since.unwrap_or(Since::Lifetime),
        project,
    };
    let result = wait(&ctx.screen.err, "Reading", || report(&ctx.deps, &req));
    ctx.emit_rich(
        &result,
        |view| human(view, &req),
        |view, look| rich::report::block(view, &req, look).render(look),
    )
}

fn human(view: &ReportView, req: &ReportRequest) -> String {
    match view {
        ReportView::Off { config_path } => format!(
            "Telemetry is off, so there is no report.\n\
             Turn it on: set [telemetry] enabled = true in {},\n\
             or set TIMESHARE_TELEMETRY=1.\n\
             {LOCAL_ONLY}",
            config_path.display()
        ),
        ReportView::Empty { data_dir } => {
            let ranged = req.since != Since::Lifetime;
            let first = match (&req.project, ranged) {
                (Some(name), false) => format!("No telemetry for project {name}."),
                (Some(name), true) => format!("No telemetry for project {name} in this range."),
                (None, true) => "No telemetry in this range.".to_owned(),
                (None, false) => "No telemetry yet.".to_owned(),
            };
            format!("{first}\n{}", footer(&data_dir.display().to_string()))
        }
        ReportView::Report(r) => render(r, req),
    }
}

fn footer(data_dir: &str) -> String {
    format!("{LOCAL_ONLY}\nData: {data_dir}   Turn off: [telemetry] enabled = false")
}

fn render(r: &Report, req: &ReportRequest) -> String {
    let t = &r.total;
    let mut lines = head_lines(r, req);
    lines.extend(sharing_lines(t));
    lines.extend(savings_lines(t));
    lines.extend(process_lines(t));
    lines.extend(caller_lines(t, req.project.is_some()));
    lines.extend(housekeeping_lines(t));
    lines.extend(project_lines(r));
    lines.push(String::new());
    lines.push(footer(&r.data_dir.display().to_string()));
    lines.join("\n")
}

fn head_lines(r: &Report, req: &ReportRequest) -> Vec<String> {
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
    let mut lines = vec![format!(
        "timeshare report: {span}, {}{filter}",
        count(r.projects.len(), "project")
    )];
    if let Some(day) = r.month_granular_before {
        lines.push(format!("before {day}: month granularity"));
    }
    lines
}

fn sharing_lines(t: &Summary) -> Vec<String> {
    vec![
        String::new(),
        "Sharing".to_owned(),
        format!(
            "  up resolutions   {}    joined {}   cold {}   unresolved {}   forced here {}   repeat ups {}",
            t.resolutions,
            percent(t.share_rate),
            percent(t.cold_rate),
            percent(t.unresolved_rate),
            percent(t.forced_here_rate),
            t.repeat_ups,
        ),
        format!("  why not joined   {}", why_not_joined(t)),
        format!(
            "  overtakes        {} granted, {} refused",
            t.takes_granted, t.takes_refused
        ),
    ]
}

fn savings_lines(t: &Summary) -> Vec<String> {
    vec![
        String::new(),
        "Savings (estimated)".to_owned(),
        format!(
            "  cold starts avoided  {}    wall time ~{}    CPU ~{}    memory ~{:.1} GB·h",
            t.saved_cold_starts,
            duration(t.saved_wall_ms),
            duration(t.saved_cpu_ms),
            t.saved_mem_gb_h,
        ),
    ]
}

fn process_lines(t: &Summary) -> Vec<String> {
    vec![
        String::new(),
        "Processes".to_owned(),
        format!(
            "  instances {}   cold start p50 {} p90 {}   uptime p50 {} p90 {}",
            t.instances,
            approx(t.cold_p50_ms),
            approx(t.cold_p90_ms),
            approx(t.uptime_p50_ms),
            approx(t.uptime_p90_ms),
        ),
        format!(
            "  peak process memory p50 {} p90 {}   total CPU {}",
            megabytes(t.peak_process_rss_p50_mb),
            megabytes(t.peak_process_rss_p90_mb),
            approx(t.cpu_total_ms),
        ),
        format!(
            "  crashes {}   readiness failures {}   restarts {}",
            t.crashes, t.readiness_failures, t.restarts
        ),
    ]
}

/// The sections about who ran the commands: agents, a human, old days, and the errors.
fn caller_lines(t: &Summary, one_project: bool) -> Vec<String> {
    let mut lines = vec![String::new(), "Agents".to_owned()];
    if one_project {
        let none = NOT_PER_PROJECT;
        lines.extend([
            format!("  commands   {none}"),
            format!("  sessions   {none}"),
            format!("  guard denials  {none}"),
            format!("  variants   {}", variants(t)),
            String::new(),
            "You".to_owned(),
            format!("  commands   {none}"),
            String::new(),
            "Errors".to_owned(),
            format!("  errors     {none}"),
        ]);
        return lines;
    }
    lines.extend([
        format!("  commands   {}", agent_commands(t)),
        format!("  sessions   {}", sessions(t)),
        format!("  guard denials  {}{}", t.guard_denials, guard_detail(t)),
        format!("  {GUARD_BLIND_SPOT}"),
        format!("  variants   {}", variants(t)),
        String::new(),
        "You".to_owned(),
        format!("  commands   {}", command_list(&t.human_commands)),
    ]);
    if !t.unclassified_commands.is_empty() {
        lines.extend([
            String::new(),
            BEFORE_TITLE.to_owned(),
            format!("  commands   {}", command_list(&t.unclassified_commands)),
        ]);
    }
    lines.extend([
        String::new(),
        "Errors".to_owned(),
        format!("  errors     {}", pairs(&t.errors, "  ", usize::MAX)),
    ]);
    lines
}

fn housekeeping_lines(t: &Summary) -> Vec<String> {
    vec![
        String::new(),
        "Housekeeping".to_owned(),
        format!(
            "  ports reassigned {}   dead reaped {}   orphans reaped {}",
            t.ports_reassigned, t.reaped_dead, t.reaped_orphans
        ),
    ]
}

fn project_lines(r: &Report) -> Vec<String> {
    // Projects that share a name are told apart by their full id.
    let label = |p: &ProjectSummary| {
        let shared = r.projects.iter().filter(|o| o.name == p.name).count() > 1;
        if shared { p.id.clone() } else { p.name.clone() }
    };
    let width = r.projects.iter().map(|p| label(p).len()).max().unwrap_or(0);
    let mut lines = vec![String::new(), "Projects".to_owned()];
    lines.extend(
        r.projects
            .iter()
            .map(|p| format!("  {}", project_line(p, &label(p), width))),
    );
    lines
}

pub(super) fn why_not_joined(t: &Summary) -> String {
    let groups = if t.miss_groups.is_empty() {
        String::new()
    } else {
        format!(" ({})", pairs(&t.miss_groups, ", ", 3))
    };
    format!(
        "no instance {}   fingerprint differed {}{groups}   capacity {}",
        t.cold, t.unresolved, t.refused_capacity
    )
}

/// The first 8 commands as `name n`; `none` when empty.
pub(super) fn command_list(list: &[(String, u64)]) -> String {
    let more = if list.len() > 8 { "  ..." } else { "" };
    if list.is_empty() {
        return "none".to_owned();
    }
    format!("{}{more}", pairs(list, "  ", 8))
}

/// The commands of agents, with the share of MCP and cli; no share without commands.
pub(super) fn agent_commands(t: &Summary) -> String {
    if t.agent_commands.is_empty() {
        return "none".to_owned();
    }
    let share = t.agent_mcp_share;
    format!(
        "{}   (mcp {}, cli {})",
        command_list(&t.agent_commands),
        percent(Some(share)),
        percent(Some(1.0 - share))
    )
}

pub(super) fn sessions(t: &Summary) -> String {
    format!(
        "in timeshare projects {}   called up {}   up calls in subagents {}",
        t.sessions_agent, t.sessions_called_up, t.subagent_ups
    )
}

/// The `up` calls that named a variant.
pub(super) fn variants(t: &Summary) -> String {
    format!("up with variant {}", t.variant_ups)
}

/// What follows the number of guard denials: the shapes and the denials in subagents. Data
/// from before the shapes were counted has neither, and then nothing follows.
pub(super) fn guard_detail(t: &Summary) -> String {
    if t.guard_denials == 0 || (t.guard_denied_by_shape.is_empty() && t.guard_denied_subagent == 0)
    {
        return String::new();
    }
    let shapes = pairs(&t.guard_denied_by_shape, "  ", usize::MAX);
    let in_subagents = format!("in subagents {}", t.guard_denied_subagent);
    if t.guard_denied_by_shape.is_empty() {
        format!("  ({in_subagents})")
    } else {
        format!("  ({shapes}; {in_subagents})")
    }
}

fn project_line(p: &ProjectSummary, label: &str, width: usize) -> String {
    let day = |t: Option<Timestamp>| or_dash(t.map(|t| Day::of(t).to_string()));
    format!(
        "{label:width$}  {} .. {}   up {}   joined {}",
        day(p.first_seen),
        day(p.last_seen),
        p.summary.resolutions,
        percent(p.summary.share_rate),
    )
}

/// The first `max` items as `name n`, joined by `sep`; `none` when empty.
pub(super) fn pairs(items: &[(String, u64)], sep: &str, max: usize) -> String {
    if items.is_empty() {
        return "none".to_owned();
    }
    items
        .iter()
        .take(max)
        .map(|(name, n)| format!("{name} {n}"))
        .collect::<Vec<_>>()
        .join(sep)
}

pub(super) fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", plural(n))
}

/// `value`, or a dash for a value that is not known.
pub(super) fn or_dash(value: Option<String>) -> String {
    value.unwrap_or_else(|| "-".to_owned())
}

pub(super) fn percent(rate: Option<f64>) -> String {
    or_dash(rate.map(|r| format!("{:.0}%", r * 100.0)))
}

pub(super) fn megabytes(mb: Option<u64>) -> String {
    or_dash(mb.map(|mb| format!("~{mb} MB")))
}

pub(super) fn approx(ms: Option<u64>) -> String {
    or_dash(ms.map(|ms| format!("~{}", duration(ms))))
}

/// `850ms`, `12s`, `38m`, `2h 10m`, `3d 4h`.
pub(super) fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    let (mins, hours, days) = (secs / 60, secs / 3600, secs / 86_400);
    if ms < 1000 {
        format!("{ms}ms")
    } else if secs < 60 {
        format!("{secs}s")
    } else if mins < 60 {
        format!("{mins}m")
    } else if hours < 24 {
        match mins % 60 {
            0 => format!("{hours}h"),
            m => format!("{hours}h {m}m"),
        }
    } else {
        match hours % 24 {
            0 => format!("{days}d"),
            h => format!("{days}d {h}h"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{approx, duration, percent};

    #[test]
    fn missing_values_print_a_dash_and_present_ones_a_tilde() {
        assert_eq!(approx(None), "-");
        assert_eq!(approx(Some(12_000)), "~12s");
        assert_eq!(percent(None), "-");
        assert_eq!(percent(Some(0.0)), "0%");
        assert_eq!(percent(Some(0.606)), "61%");
        assert_eq!(percent(Some(1.0)), "100%");
    }

    #[test]
    fn durations_read_short() {
        assert_eq!(duration(850), "850ms");
        assert_eq!(duration(12_000), "12s");
        assert_eq!(duration(38 * 60_000), "38m");
        assert_eq!(duration(130 * 60_000), "2h 10m");
        assert_eq!(duration(3 * 3_600_000), "3h");
        assert_eq!(duration(100 * 3_600_000), "4d 4h");
    }
}
