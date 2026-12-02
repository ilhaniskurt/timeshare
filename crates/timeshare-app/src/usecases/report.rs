//! `report`: what the telemetry tallies say about sharing, savings and agent behaviour.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::telemetry::PeriodKey;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use timeshare_domain::guard::GuardShape;
use timeshare_domain::telemetry::{DAY_FILE_DAYS, Day, Since, Tallies, Tally, metric};
use timeshare_domain::time::Timestamp;

/// What the caller asks `report` for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportRequest {
    pub since: Since,
    /// Only projects with this name.
    pub project: Option<String>,
}

/// What `report` found.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
#[expect(
    clippy::large_enum_variant,
    reason = "one value for each command; a Box adds nothing"
)]
pub enum ReportView {
    /// Telemetry is off; the data on disk was not read.
    Off {
        config_path: PathBuf,
    },
    /// Telemetry is on and holds nothing for the request.
    Empty {
        data_dir: PathBuf,
    },
    Report(Report),
}

/// A report over a span of days.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    /// First day included; `None` for the whole history.
    pub from: Option<Day>,
    /// The day the report was made.
    pub to: Day,
    /// Set when part of the span is only known per month, so the window edge is coarse.
    pub month_granular_before: Option<Day>,
    pub data_dir: PathBuf,
    pub total: Summary,
    /// One entry per project id, busiest first.
    pub projects: Vec<ProjectSummary>,
}

/// One project's share of a report.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub first_seen: Option<Timestamp>,
    pub last_seen: Option<Timestamp>,
    pub summary: Summary,
}

/// Numbers derived from one tally. Rates are fractions of `resolutions`, `None` when that is 0.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    /// `up` calls that ended in an outcome. Repeat ups are not counted.
    pub resolutions: u64,
    /// `up` calls by a session that already held the instance.
    pub repeat_ups: u64,
    pub joined: u64,
    pub share_rate: Option<f64>,
    pub cold: u64,
    pub cold_rate: Option<f64>,
    pub unresolved: u64,
    pub unresolved_rate: Option<f64>,
    pub forced_here: u64,
    pub forced_here_rate: Option<f64>,
    pub restarted_crashed: u64,
    pub refused_capacity: u64,
    pub up_by_agent: u64,
    pub up_by_human: u64,
    /// Why joins missed, by fingerprint group, most first.
    pub miss_groups: Vec<(String, u64)>,
    pub takes_granted: u64,
    pub takes_refused: u64,
    pub saved_cold_starts: u64,
    pub saved_wall_ms: u64,
    pub saved_cpu_ms: u64,
    pub saved_mem_gb_h: f64,
    pub cold_p50_ms: Option<u64>,
    pub cold_p90_ms: Option<u64>,
    pub uptime_p50_ms: Option<u64>,
    pub uptime_p90_ms: Option<u64>,
    /// Peak resident memory of a stopped instance's processes.
    pub peak_process_rss_p50_mb: Option<u64>,
    pub peak_process_rss_p90_mb: Option<u64>,
    /// CPU time of stopped instances; `None` when none was measured.
    pub cpu_total_ms: Option<u64>,
    /// Instances started: cold starts, forced starts here and relaunches of crashed ones.
    pub instances: u64,
    pub crashes: u64,
    pub readiness_failures: u64,
    pub restarts: u64,
    pub ports_reassigned: u64,
    pub reaped_dead: u64,
    pub reaped_orphans: u64,
    pub guard_denials: u64,
    /// Session starts in a timeshare project.
    pub sessions_agent: u64,
    /// Kept for the JSON contract; always 0.
    pub sessions_human: u64,
    /// Agent sessions that called `up`.
    pub sessions_called_up: u64,
    /// `up` calls made inside subagents.
    pub subagent_ups: u64,
    /// `up` calls that named a variant.
    pub variant_ups: u64,
    /// Guard denials by shape, in the order of `GuardShape`; shapes with no denial are left out.
    pub guard_denied_by_shape: Vec<(String, u64)>,
    pub guard_denied_subagent: u64,
    /// Commands of all channels and callers, old counters included, most first.
    pub commands: Vec<(String, u64)>,
    pub commands_mcp: u64,
    pub commands_cli: u64,
    /// Commands of agents, cli and mcp summed by name, most first.
    pub agent_commands: Vec<(String, u64)>,
    /// MCP commands over all commands of agents; 0 when agents ran none.
    pub agent_mcp_share: f64,
    /// Commands of a human in a terminal, most first.
    pub human_commands: Vec<(String, u64)>,
    /// Commands of days before the caller was recorded, most first.
    pub unclassified_commands: Vec<(String, u64)>,
    /// The agent share when a counter has a caller kind; else MCP commands over all commands.
    pub mcp_share: Option<f64>,
    /// Errors by code, most first.
    pub errors: Vec<(String, u64)>,
    pub raw: Tally,
}

/// Outcome counters that resolve an `up`. `up.already_holding` and `up.by.*` are not among them.
const RESOLUTIONS: [&str; 9] = [
    metric::UP_JOINED,
    metric::UP_JOINED_DESPITE,
    metric::UP_JOINED_LINGERING,
    metric::UP_STARTED_COLD,
    metric::UP_RESTARTED_CRASHED,
    metric::UP_UNRESOLVED,
    metric::UP_FORCED_HERE,
    metric::UP_REFUSED_CAPACITY_SERVICE,
    metric::UP_REFUSED_CAPACITY_GLOBAL,
];

const JOINS: [&str; 3] = [
    metric::UP_JOINED,
    metric::UP_JOINED_DESPITE,
    metric::UP_JOINED_LINGERING,
];
const CAPACITY_REFUSALS: [&str; 2] = [
    metric::UP_REFUSED_CAPACITY_SERVICE,
    metric::UP_REFUSED_CAPACITY_GLOBAL,
];
/// Counters of an instance that started: cold starts, forced starts here and relaunches.
const STARTS: [&str; 3] = [
    metric::UP_STARTED_COLD,
    metric::UP_FORCED_HERE,
    metric::UP_RESTARTED_CRASHED,
];

#[expect(
    clippy::cast_precision_loss,
    reason = "a display ratio of two event counters, which stay far below 2^52"
)]
fn rate(n: u64, of: u64) -> Option<f64> {
    (of > 0).then(|| n as f64 / of as f64)
}

fn sum(t: &Tally, names: &[&str]) -> u64 {
    names.iter().map(|n| t.get(n)).sum()
}

fn with_prefix(t: &Tally, prefix: &str) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = t
        .counters
        .iter()
        .filter_map(|(k, n)| k.strip_prefix(prefix).map(|rest| (rest.to_owned(), *n)))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

fn quantile(t: &Tally, name: &str, q: f64) -> Option<u64> {
    t.histograms.get(name).and_then(|h| h.quantile(q))
}

fn prefix_total(t: &Tally, prefix: &str) -> u64 {
    with_prefix(t, prefix).iter().map(|(_, n)| n).sum()
}

/// The prefixes of the MCP command counters: the old one and the one with the caller kind.
const MCP_PREFIXES: [&str; 2] = [metric::CMD_MCP_PREFIX, metric::CMD_AGENT_MCP_PREFIX];
/// The prefixes of the cli command counters: the old one and the two with the caller kind.
const CLI_PREFIXES: [&str; 3] = [
    metric::CMD_CLI_PREFIX,
    metric::CMD_AGENT_CLI_PREFIX,
    metric::CMD_HUMAN_CLI_PREFIX,
];
const AGENT_PREFIXES: [&str; 2] = [metric::CMD_AGENT_MCP_PREFIX, metric::CMD_AGENT_CLI_PREFIX];
const HUMAN_PREFIXES: [&str; 1] = [metric::CMD_HUMAN_CLI_PREFIX];
/// Counters of days before the caller was recorded.
const UNCLASSIFIED_PREFIXES: [&str; 2] = [metric::CMD_MCP_PREFIX, metric::CMD_CLI_PREFIX];

/// The commands under `prefixes`, summed by name, most first.
fn commands_by_name(t: &Tally, prefixes: &[&str]) -> Vec<(String, u64)> {
    let mut commands: BTreeMap<String, u64> = BTreeMap::new();
    for (name, n) in prefixes.iter().flat_map(|prefix| with_prefix(t, prefix)) {
        *commands.entry(name).or_default() += n;
    }
    let mut commands: Vec<(String, u64)> = commands.into_iter().collect();
    commands.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    commands
}

/// Denials by shape, in the order of the enum. `guard.denied.subagent` is not a shape.
fn guard_denied_by_shape(t: &Tally) -> Vec<(String, u64)> {
    GuardShape::ALL
        .into_iter()
        .map(|shape| {
            let name = shape.name();
            (
                name.to_owned(),
                t.get(&format!("{}{name}", metric::GUARD_DENIED_SHAPE_PREFIX)),
            )
        })
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// The command counters of a tally, divided by caller.
struct Commands {
    all: Vec<(String, u64)>,
    mcp: u64,
    cli: u64,
    agent: Vec<(String, u64)>,
    agent_mcp_share: f64,
    human: Vec<(String, u64)>,
    unclassified: Vec<(String, u64)>,
    mcp_share: Option<f64>,
}

impl Commands {
    fn of(t: &Tally) -> Self {
        let total =
            |prefixes: &[&str]| -> u64 { prefixes.iter().map(|p| prefix_total(t, p)).sum() };
        let (mcp, cli) = (total(&MCP_PREFIXES), total(&CLI_PREFIXES));
        let agent_mcp_share = rate(
            prefix_total(t, metric::CMD_AGENT_MCP_PREFIX),
            total(&AGENT_PREFIXES),
        )
        .unwrap_or(0.0);
        let has_caller_kind = AGENT_PREFIXES
            .iter()
            .chain(&HUMAN_PREFIXES)
            .any(|p| !with_prefix(t, p).is_empty());
        Self {
            all: commands_by_name(t, &[&MCP_PREFIXES[..], &CLI_PREFIXES[..]].concat()),
            mcp,
            cli,
            agent: commands_by_name(t, &AGENT_PREFIXES),
            agent_mcp_share,
            human: commands_by_name(t, &HUMAN_PREFIXES),
            unclassified: commands_by_name(t, &UNCLASSIFIED_PREFIXES),
            mcp_share: if has_caller_kind {
                Some(agent_mcp_share)
            } else {
                rate(mcp, mcp + cli)
            },
        }
    }
}

fn summarize(t: &Tally) -> Summary {
    let resolutions = sum(t, &RESOLUTIONS);
    let joined = sum(t, &JOINS);
    let cold = t.get(metric::UP_STARTED_COLD);
    let unresolved = t.get(metric::UP_UNRESOLVED);
    let forced_here = t.get(metric::UP_FORCED_HERE);
    let readiness_failures: u64 = prefix_total(t, metric::READY_FAIL_PREFIX);

    let c = Commands::of(t);

    Summary {
        resolutions,
        repeat_ups: t.get(metric::UP_ALREADY_HOLDING),
        joined,
        share_rate: rate(joined, resolutions),
        cold,
        cold_rate: rate(cold, resolutions),
        unresolved,
        unresolved_rate: rate(unresolved, resolutions),
        forced_here,
        forced_here_rate: rate(forced_here, resolutions),
        restarted_crashed: t.get(metric::UP_RESTARTED_CRASHED),
        refused_capacity: sum(t, &CAPACITY_REFUSALS),
        up_by_agent: t.get(metric::UP_BY_AGENT),
        up_by_human: t.get(metric::UP_BY_HUMAN),
        miss_groups: with_prefix(t, metric::MISS_GROUP_PREFIX),
        takes_granted: t.get(metric::TAKE_GRANTED),
        takes_refused: t.get(metric::TAKE_REFUSED),
        saved_cold_starts: t.get(metric::SAVED_JOINS),
        saved_wall_ms: t.get(metric::SAVED_WALL_MS),
        saved_cpu_ms: t.get(metric::SAVED_CPU_MS),
        #[expect(
            clippy::cast_precision_loss,
            reason = "a display value; MB-seconds reach 2^52 only after millions of years of use"
        )]
        saved_mem_gb_h: t.get(metric::SAVED_MEM_MB_S) as f64 / 1024.0 / 3600.0,
        cold_p50_ms: quantile(t, metric::READY_COLD_MS, 0.5),
        cold_p90_ms: quantile(t, metric::READY_COLD_MS, 0.9),
        uptime_p50_ms: quantile(t, metric::STOP_UPTIME_MS, 0.5),
        uptime_p90_ms: quantile(t, metric::STOP_UPTIME_MS, 0.9),
        peak_process_rss_p50_mb: quantile(t, metric::STOP_PEAK_RSS_MB, 0.5),
        peak_process_rss_p90_mb: quantile(t, metric::STOP_PEAK_RSS_MB, 0.9),
        cpu_total_ms: t.counters.get(metric::CPU_TOTAL_MS).copied(),
        instances: sum(t, &STARTS),
        crashes: t.get(metric::CRASH),
        readiness_failures,
        restarts: t.get(metric::RESTART),
        ports_reassigned: t.get(metric::PORT_REASSIGNED),
        reaped_dead: t.get(metric::REAP_DEAD),
        reaped_orphans: t.get(metric::REAP_ORPHAN),
        guard_denials: t.get(metric::GUARD_DENIED),
        sessions_agent: t.get(metric::SESSIONS_AGENT),
        sessions_human: 0,
        sessions_called_up: t.get(metric::SESSIONS_AGENT_UP),
        subagent_ups: t.get(metric::UP_CALLS_SUBAGENT),
        variant_ups: t.get(metric::UP_VARIANT),
        guard_denied_by_shape: guard_denied_by_shape(t),
        guard_denied_subagent: t.get(metric::GUARD_DENIED_SUBAGENT),
        commands: c.all,
        commands_mcp: c.mcp,
        commands_cli: c.cli,
        agent_commands: c.agent,
        agent_mcp_share: c.agent_mcp_share,
        human_commands: c.human,
        unclassified_commands: c.unclassified,
        mcp_share: c.mcp_share,
        errors: with_prefix(t, metric::ERR_PREFIX),
        raw: t.clone(),
    }
}

fn is_blank(t: &Tally) -> bool {
    t.counters.is_empty() && t.histograms.is_empty()
}

/// Reads the tallies from `req.since` to today and summarizes them.
///
/// With telemetry off nothing is read.
pub fn report(deps: &Deps, req: &ReportRequest) -> Result<ReportView, AppError> {
    let Some(telemetry) = &deps.telemetry else {
        return Ok(ReportView::Off {
            config_path: deps.settings.user_config_path.clone(),
        });
    };
    let to = Day::of(deps.clock.now());
    let from = req.since.start(to);
    let periods = telemetry.store.load(from)?;

    let month_cut = periods.iter().any(|p| match p.key {
        PeriodKey::Month(m) => from.is_none_or(|f| m.first_day() < f),
        PeriodKey::Day(_) => false,
    });
    let month_granular_before = month_cut.then(|| to.minus_days(DAY_FILE_DAYS));

    let mut all = Tallies::default();
    for p in &periods {
        all.merge(&p.tallies);
    }

    let mut projects: Vec<_> = all
        .projects
        .iter()
        .filter(|(id, t)| {
            !is_blank(t) && req.project.as_deref().is_none_or(|name| id.name() == name)
        })
        .map(|(id, t)| ProjectSummary {
            id: id.0.clone(),
            name: id.name().to_owned(),
            first_seen: t.first_seen,
            last_seen: t.last_seen,
            summary: summarize(t),
        })
        .collect();
    projects.sort_by(|a, b| {
        b.summary
            .resolutions
            .cmp(&a.summary.resolutions)
            .then_with(|| a.id.cmp(&b.id))
    });

    // `global` already holds every fact; only a project filter needs a rebuilt total.
    let total = if req.project.is_some() {
        let mut t = Tally::default();
        for p in &projects {
            t.merge(&p.summary.raw);
        }
        t
    } else {
        all.global
    };
    if is_blank(&total) {
        return Ok(ReportView::Empty {
            data_dir: telemetry.store.root(),
        });
    }

    Ok(ReportView::Report(Report {
        from,
        to,
        month_granular_before,
        data_dir: telemetry.store.root(),
        total: summarize(&total),
        projects,
    }))
}
