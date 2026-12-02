#![cfg(feature = "testing")]
//! The report use case over seeded telemetry tallies.

use std::path::PathBuf;
use std::sync::Arc;
use timeshare_app::deps::Deps;
use timeshare_app::ports::store::StoreError;
use timeshare_app::ports::telemetry::{Period, PeriodKey, TelemetryStore};
use timeshare_app::telemetry::Telemetry;
use timeshare_app::testing::{FakeResourceProbe, TestResult, World};
use timeshare_app::usecases::report::{Report, ReportRequest, ReportView, report};
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Month, Since, Tallies, Tally};
use timeshare_domain::time::Timestamp;

const NOW: Timestamp = Timestamp(1_764_028_800_000);

fn today() -> Day {
    Day::of(NOW)
}

fn web(hex: &str) -> ProjectId {
    ProjectId(format!("web-{hex}"))
}

fn tally(counters: &[(&str, u64)]) -> Tally {
    let mut t = Tally::default();
    for (name, n) in counters {
        t.add(name, *n);
    }
    t
}

fn setup() -> (World, Deps) {
    let world = World::default().with_telemetry();
    world.clock().set(NOW);
    let deps = world.deps();
    (world, deps)
}

#[track_caller]
fn seed(deps: &Deps, day: Day, project: &ProjectId, t: &Tally) -> TestResult {
    deps.telemetry
        .as_ref()
        .ok_or("no telemetry")?
        .store
        .add(day, Some(project), t)?;
    Ok(())
}

fn req(since: Since, project: Option<&str>) -> ReportRequest {
    ReportRequest {
        since,
        project: project.map(str::to_owned),
    }
}

#[track_caller]
fn full(view: ReportView) -> TestResult<Report> {
    let ReportView::Report(report) = view else {
        return Err(format!("expected a report, got {view:?}").into());
    };
    Ok(report)
}

#[test]
fn off_never_touches_store() -> TestResult {
    let mut world = World::default();
    world.settings_mut().user_config_path = PathBuf::from("/home/u/.config/timeshare/config.toml");
    let deps = world.deps();
    assert!(deps.telemetry.is_none());
    let view = report(&deps, &req(Since::Lifetime, None))?;
    assert_eq!(
        view,
        ReportView::Off {
            config_path: PathBuf::from("/home/u/.config/timeshare/config.toml")
        }
    );
    Ok(())
}

#[test]
fn empty_when_no_data() -> TestResult {
    let (_w, deps) = setup();
    let view = report(&deps, &req(Since::Lifetime, None))?;
    assert_eq!(
        view,
        ReportView::Empty {
            data_dir: PathBuf::from("/telemetry")
        }
    );
    Ok(())
}

#[test]
fn empty_when_tallies_hold_nothing() -> TestResult {
    let (_w, deps) = setup();
    seed(&deps, today(), &web("aaaa1111"), &Tally::default())?;
    assert!(matches!(
        report(&deps, &req(Since::Lifetime, None))?,
        ReportView::Empty { .. }
    ));
    Ok(())
}

/// Counters and histograms of a busy day, for every figure of the summary.
fn busy_tally() -> Tally {
    let mut t = tally(&[
        ("up.joined", 5),
        ("up.joined_despite", 1),
        ("up.joined_lingering", 2),
        ("up.started_cold", 4),
        ("up.unresolved", 2),
        ("up.forced_here", 1),
        ("up.refused_capacity.global", 1),
        ("up.already_holding", 7),
        ("up.by.agent", 12),
        ("up.by.human", 4),
        ("miss.group.src", 3),
        ("miss.group.deps", 5),
        ("miss.group.env", 3),
        ("saved.joins", 8),
        ("saved.wall_ms", 120_000),
        ("saved.cpu_ms", 60_000),
        ("saved.mem_mb_s", 1024 * 3600 * 2),
        ("ready.count", 4),
        ("ready.fail.timed_out", 1),
        ("ready.fail.exited", 1),
        ("cmd.cli.up", 3),
        ("cmd.mcp.up", 9),
        ("cmd.mcp.ls", 10),
        ("err.busy", 1),
        ("err.unresolved", 4),
        ("take.granted", 3),
        ("take.refused", 1),
        ("crash", 2),
        ("restart", 1),
        ("port.reassigned", 6),
        ("reap.dead", 2),
        ("reap.orphan", 1),
        ("guard.denied", 14),
        ("sessions.agent", 5),
        ("sessions.human", 2),
    ]);
    t.observe("ready.cold_ms", 1000);
    t.observe("stop.uptime_ms", 60_000);
    t
}

#[test]
fn rates_and_savings() -> TestResult {
    let (_w, deps) = setup();
    let p = web("aaaa1111");
    let t = busy_tally();
    seed(&deps, today(), &p, &t)?;

    let r = full(report(&deps, &req(Since::Lifetime, None))?)?;
    assert_eq!(r.from, None);
    assert_eq!(r.to, today());
    assert_eq!(r.month_granular_before, None);
    assert_eq!(r.data_dir, PathBuf::from("/telemetry"));
    let s = &r.total;
    assert_eq!(s.resolutions, 16);
    assert_eq!(s.repeat_ups, 7);
    assert_eq!(s.joined, 8);
    assert_eq!(s.share_rate, Some(0.5));
    assert_eq!(s.cold, 4);
    assert_eq!(s.cold_rate, Some(0.25));
    assert_eq!(s.unresolved, 2);
    assert_eq!(s.unresolved_rate, Some(0.125));
    assert_eq!(s.forced_here, 1);
    assert_eq!(s.forced_here_rate, Some(1.0 / 16.0));
    assert_eq!(s.refused_capacity, 1);
    assert_eq!(s.up_by_agent, 12);
    assert_eq!(s.up_by_human, 4);
    assert_eq!(
        s.miss_groups,
        vec![
            ("deps".to_owned(), 5),
            ("env".to_owned(), 3),
            ("src".to_owned(), 3)
        ]
    );
    assert_eq!(s.saved_cold_starts, 8);
    assert_eq!(s.saved_wall_ms, 120_000);
    assert_eq!(s.saved_cpu_ms, 60_000);
    assert_eq!(s.saved_mem_gb_h, 2.0);
    assert_eq!(s.cold_p50_ms, Some(1023));
    assert_eq!(s.cold_p90_ms, Some(1023));
    assert_eq!(s.uptime_p50_ms, Some(65_535));
    // Started: 4 cold, 1 forced here. Readiness failures are not more instances.
    assert_eq!(s.instances, 5);
    assert_eq!(s.peak_process_rss_p50_mb, None);
    assert_eq!(s.cpu_total_ms, None);
    assert_eq!(s.readiness_failures, 2);
    assert_eq!(s.crashes, 2);
    assert_eq!(s.restarts, 1);
    assert_eq!(s.takes_granted, 3);
    assert_eq!(s.takes_refused, 1);
    assert_eq!(s.ports_reassigned, 6);
    assert_eq!(s.reaped_dead, 2);
    assert_eq!(s.reaped_orphans, 1);
    assert_eq!(s.guard_denials, 14);
    assert_eq!(s.sessions_agent, 5);
    assert_eq!(s.sessions_human, 0);
    assert_eq!(
        s.commands,
        vec![("up".to_owned(), 12), ("ls".to_owned(), 10)]
    );
    assert_eq!(s.mcp_share, Some(19.0 / 22.0));
    assert_eq!(
        s.errors,
        vec![("unresolved".to_owned(), 4), ("busy".to_owned(), 1)]
    );
    assert_eq!(s.raw.get("up.joined"), 5);
    assert_eq!(r.projects.len(), 1);
    assert_eq!(r.projects[0].summary.resolutions, 16);
    Ok(())
}

#[test]
fn commands_count_the_counters_with_and_without_a_caller_kind() -> TestResult {
    let (_w, deps) = setup();
    let t = tally(&[
        ("cmd.cli.ls", 1),
        ("cmd.agent.cli.ls", 2),
        ("cmd.human.cli.ls", 4),
        ("cmd.human.cli.view", 32),
        ("cmd.mcp.ls", 8),
        ("cmd.agent.mcp.ls", 16),
    ]);
    seed(&deps, today(), &web("aaaa1111"), &t)?;

    let r = full(report(&deps, &req(Since::Lifetime, None))?)?;
    assert_eq!(r.total.commands_cli, 1 + 2 + 4 + 32);
    assert_eq!(r.total.commands_mcp, 8 + 16);
    assert_eq!(
        r.total.commands,
        [
            ("view".to_owned(), 32),
            ("ls".to_owned(), 1 + 2 + 4 + 8 + 16)
        ]
    );
    Ok(())
}

#[test]
fn summary_divides_commands_by_caller() -> TestResult {
    let (_w, deps) = setup();
    let t = tally(&[
        ("cmd.agent.mcp.up", 8),
        ("cmd.agent.cli.up", 2),
        ("cmd.human.cli.view", 5),
        ("cmd.cli.ls", 7),
    ]);
    seed(&deps, today(), &web("aaaa1111"), &t)?;

    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    assert_eq!(s.agent_commands, [("up".to_owned(), 10)]);
    assert_eq!(s.agent_mcp_share, 0.8);
    assert_eq!(s.human_commands, [("view".to_owned(), 5)]);
    assert_eq!(s.unclassified_commands, [("ls".to_owned(), 7)]);
    Ok(())
}

#[test]
fn no_command_is_in_two_sections() -> TestResult {
    let (_w, deps) = setup();
    let t = tally(&[
        ("cmd.agent.mcp.up", 8),
        ("cmd.agent.cli.up", 2),
        ("cmd.agent.cli.ls", 3),
        ("cmd.human.cli.view", 5),
        ("cmd.human.cli.up", 11),
        ("cmd.cli.ls", 7),
        ("cmd.mcp.up", 13),
    ]);
    seed(&deps, today(), &web("aaaa1111"), &t)?;

    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    let total = |list: &[(String, u64)]| list.iter().map(|(_, n)| n).sum::<u64>();
    let all: u64 = t
        .counters
        .iter()
        .filter(|(name, _)| name.starts_with("cmd."))
        .map(|(_, n)| n)
        .sum();
    assert_eq!(all, 49);
    assert_eq!(
        total(&s.agent_commands) + total(&s.human_commands) + total(&s.unclassified_commands),
        all
    );
    assert_eq!(total(&s.commands), all);
    Ok(())
}

#[test]
fn the_mcp_share_is_the_agent_share_when_a_counter_has_a_caller_kind() -> TestResult {
    let (_w, deps) = setup();
    let t = tally(&[
        ("cmd.agent.mcp.up", 1),
        ("cmd.agent.cli.up", 3),
        ("cmd.human.cli.view", 40),
        ("cmd.mcp.up", 100),
    ]);
    seed(&deps, today(), &web("aaaa1111"), &t)?;
    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    assert_eq!(s.agent_mcp_share, 0.25);
    assert_eq!(s.mcp_share, Some(0.25));
    Ok(())
}

#[test]
fn the_agent_mcp_share_is_zero_without_agent_commands() -> TestResult {
    let (_w, deps) = setup();
    seed(
        &deps,
        today(),
        &web("aaaa1111"),
        &tally(&[("cmd.human.cli.view", 4)]),
    )?;
    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    assert_eq!(s.agent_commands, Vec::<(String, u64)>::new());
    assert_eq!(s.agent_mcp_share, 0.0);
    assert_eq!(s.mcp_share, Some(0.0));
    Ok(())
}

#[test]
fn sessions_and_guard_denials_are_split_for_the_report() -> TestResult {
    let (_w, deps) = setup();
    let t = tally(&[
        ("sessions.agent", 44),
        ("sessions.agent.up", 14),
        ("up.calls.subagent", 9),
        ("guard.denied", 9),
        ("guard.denied.direct", 3),
        ("guard.denied.script", 4),
        ("guard.denied.wrapper", 1),
        ("guard.denied.dll", 1),
        ("guard.denied.subagent", 8),
    ]);
    seed(&deps, today(), &web("aaaa1111"), &t)?;
    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    assert_eq!(s.sessions_agent, 44);
    assert_eq!(s.sessions_human, 0);
    assert_eq!(s.sessions_called_up, 14);
    assert_eq!(s.subagent_ups, 9);
    assert_eq!(s.guard_denials, 9);
    assert_eq!(s.guard_denied_subagent, 8);
    // The counter `guard.denied.subagent` is not a shape; shapes at 0 are left out.
    assert_eq!(
        s.guard_denied_by_shape,
        [
            ("direct".to_owned(), 3),
            ("script".to_owned(), 4),
            ("wrapper".to_owned(), 1),
            ("dll".to_owned(), 1),
        ]
    );
    Ok(())
}

#[test]
fn variant_ups_are_counted_for_the_report() -> TestResult {
    let (_w, deps) = setup();
    seed(
        &deps,
        today(),
        &web("aaaa1111"),
        &tally(&[("up.variant", 6)]),
    )?;
    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    assert_eq!(s.variant_ups, 6);
    Ok(())
}

#[test]
fn stop_usage_and_started_instances() -> TestResult {
    let (_w, deps) = setup();
    let mut t = tally(&[
        ("up.started_cold", 2),
        ("up.forced_here", 1),
        ("up.restarted_crashed", 1),
        ("up.joined", 3),
        ("ready.count", 6),
        ("ready.fail.exited", 2),
        ("cpu.total_ms", 90_000),
    ]);
    for mb in [100, 100, 100, 2000] {
        t.observe("stop.peak_rss_mb", mb);
    }
    seed(&deps, today(), &web("aaaa1111"), &t)?;

    let s = full(report(&deps, &req(Since::Lifetime, None))?)?.total;
    assert_eq!(s.instances, 4);
    assert_eq!(s.peak_process_rss_p50_mb, Some(127));
    assert_eq!(s.peak_process_rss_p90_mb, Some(2047));
    assert_eq!(s.cpu_total_ms, Some(90_000));
    Ok(())
}

#[test]
fn rates_are_none_without_resolutions() -> TestResult {
    let (_w, deps) = setup();
    seed(
        &deps,
        today(),
        &web("aaaa1111"),
        &tally(&[("up.already_holding", 2)]),
    )?;
    let r = full(report(&deps, &req(Since::Lifetime, None))?)?;
    assert_eq!(r.total.resolutions, 0);
    assert_eq!(r.total.repeat_ups, 2);
    assert_eq!(r.total.share_rate, None);
    assert_eq!(r.total.mcp_share, None);
    assert_eq!(r.total.cold_p50_ms, None);
    Ok(())
}

#[test]
fn since_filters_days() -> TestResult {
    let (_w, deps) = setup();
    let p = web("aaaa1111");
    seed(
        &deps,
        today().minus_days(40),
        &p,
        &tally(&[("up.joined", 10)]),
    )?;
    seed(
        &deps,
        today().minus_days(5),
        &p,
        &tally(&[("up.joined", 3)]),
    )?;
    let r = full(report(&deps, &req(Since::Days(30), None))?)?;
    assert_eq!(r.from, Some(today().minus_days(30)));
    assert_eq!(r.total.joined, 3);
    let all = full(report(&deps, &req(Since::Lifetime, None))?)?;
    assert_eq!(all.total.joined, 13);
    Ok(())
}

#[test]
fn project_filter_by_name() -> TestResult {
    let (_w, deps) = setup();
    seed(
        &deps,
        today(),
        &web("aaaa1111"),
        &tally(&[("up.joined", 3)]),
    )?;
    seed(
        &deps,
        today(),
        &ProjectId("api-cccc3333".into()),
        &tally(&[("up.joined", 4)]),
    )?;
    let all = full(report(&deps, &req(Since::Lifetime, None))?)?;
    assert_eq!(all.total.joined, 7);
    assert_eq!(all.projects.len(), 2);
    let r = full(report(&deps, &req(Since::Lifetime, Some("api")))?)?;
    assert_eq!(r.total.joined, 4);
    assert_eq!(r.projects.len(), 1);
    assert_eq!(r.projects[0].name, "api");
    assert_eq!(r.projects[0].id, "api-cccc3333");
    assert!(matches!(
        report(&deps, &req(Since::Lifetime, Some("nope")))?,
        ReportView::Empty { .. }
    ));
    Ok(())
}

#[test]
fn two_projects_same_name_kept_apart() -> TestResult {
    let (_w, deps) = setup();
    seed(
        &deps,
        today(),
        &web("aaaa1111"),
        &tally(&[("up.joined", 3)]),
    )?;
    seed(
        &deps,
        today(),
        &web("bbbb2222"),
        &tally(&[("up.joined", 5)]),
    )?;
    let r = full(report(&deps, &req(Since::Lifetime, Some("web")))?)?;
    assert_eq!(r.projects.len(), 2);
    assert_eq!(r.total.joined, 8);
    assert_eq!(r.projects[0].id, "web-bbbb2222");
    assert_eq!(r.projects[0].summary.joined, 5);
    assert_eq!(r.projects[1].id, "web-aaaa1111");
    assert!(r.projects.iter().all(|p| p.name == "web"));
    Ok(())
}

#[test]
fn project_seen_span_and_multi_day_merge() -> TestResult {
    let (_w, deps) = setup();
    let p = web("aaaa1111");
    let mut a = tally(&[("up.joined", 1)]);
    a.seen(Timestamp(1_000));
    let mut b = tally(&[("up.joined", 1)]);
    b.seen(Timestamp(9_000));
    seed(&deps, today().minus_days(2), &p, &a)?;
    seed(&deps, today(), &p, &b)?;
    let r = full(report(&deps, &req(Since::Lifetime, None))?)?;
    assert_eq!(r.projects[0].first_seen, Some(Timestamp(1_000)));
    assert_eq!(r.projects[0].last_seen, Some(Timestamp(9_000)));
    assert_eq!(r.total.joined, 2);
    Ok(())
}

/// A store that returns fixed periods, ignoring `from`.
struct Fixed(Vec<Period>);

impl TelemetryStore for Fixed {
    fn add(&self, _: Day, _: Option<&ProjectId>, _: &Tally) -> Result<(), StoreError> {
        Ok(())
    }
    fn load(&self, _: Option<Day>) -> Result<Vec<Period>, StoreError> {
        Ok(self.0.clone())
    }
    fn root(&self) -> PathBuf {
        PathBuf::from("/fixed")
    }
}

fn deps_with(periods: Vec<Period>) -> Deps {
    let world = World::default();
    world.clock().set(NOW);
    let mut deps = world.deps();
    deps.telemetry = Some(Telemetry {
        store: Arc::new(Fixed(periods)),
        probe: Arc::new(FakeResourceProbe::default()),
    });
    deps
}

fn period(key: PeriodKey, joined: u64) -> Period {
    let t = tally(&[("up.joined", joined)]);
    let mut tallies = Tallies::default();
    tallies.add(Some(&web("aaaa1111")), &t);
    Period { key, tallies }
}

#[test]
fn month_granular_flag_only_when_months_cut() -> TestResult {
    let old = Month::parse("2026-06").ok_or("not a month")?;
    let recent = today().month();
    let months = vec![
        period(PeriodKey::Month(old), 4),
        period(PeriodKey::Day(today()), 1),
    ];
    let cutoff = Some(today().minus_days(90));

    // Lifetime with a month present.
    let r = full(report(&deps_with(months), &req(Since::Lifetime, None))?)?;
    assert_eq!(r.month_granular_before, cutoff);
    assert_eq!(r.total.joined, 5);

    // A window that starts mid-month: the month began before `from`.
    let r = full(report(
        &deps_with(vec![period(PeriodKey::Month(recent), 2)]),
        &req(Since::Days(3), None),
    )?)?;
    assert_eq!(r.month_granular_before, cutoff);

    // A window that starts before the month: no cut.
    let r = full(report(
        &deps_with(vec![period(PeriodKey::Month(old), 2)]),
        &req(Since::Days(300), None),
    )?)?;
    assert_eq!(r.month_granular_before, None);

    // Days only.
    let r = full(report(
        &deps_with(vec![period(PeriodKey::Day(today()), 1)]),
        &req(Since::Lifetime, None),
    )?)?;
    assert_eq!(r.month_granular_before, None);
    Ok(())
}
