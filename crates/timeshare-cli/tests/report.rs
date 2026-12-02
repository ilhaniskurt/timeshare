//! `timeshare report` and the telemetry lines of `doctor`, run as the real binary.

mod support;

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use timeshare_app::ports::telemetry::TelemetryStore;
use timeshare_app::testing::TestResult;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::telemetry::{Day, Tally};
use timeshare_domain::time::Timestamp;
use timeshare_infra::JsonTelemetryStore;

const FOOTER: &str = "Telemetry stays on this machine; timeshare sends nothing off it.";

struct World {
    state: TempDir,
    config: TempDir,
    cwd: TempDir,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        Ok(Self {
            state: TempDir::new()?,
            config: TempDir::new()?,
            cwd: TempDir::new()?,
        })
    }

    #[track_caller]
    fn run(&self, args: &[&str], telemetry: Option<&str>) -> TestResult<Output> {
        let cwd = self.cwd.path();
        let mut cmd = support::timeshare(cwd, self.state.path(), cwd, &support::host_path());
        cmd.env("XDG_CONFIG_HOME", self.config.path());
        if let Some(v) = telemetry {
            cmd.env("TIMESHARE_TELEMETRY", v);
        }
        Ok(cmd.args(args).output()?)
    }

    fn telemetry_dir(&self) -> PathBuf {
        self.state.path().join("telemetry")
    }

    /// Adds `tally` to today, globally and for `project`.
    #[track_caller]
    fn seed(&self, project: &str, tally: &Tally) -> TestResult {
        let now = now_ms()?;
        let mut tally = tally.clone();
        tally.seen(Timestamp(now));
        JsonTelemetryStore::new(self.telemetry_dir()).add(
            Day::of(Timestamp(now)),
            Some(&ProjectId(project.to_owned())),
            &tally,
        )?;
        Ok(())
    }
}

/// The wall clock in ms since the Unix epoch.
#[track_caller]
fn now_ms() -> TestResult<u64> {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH)?;
    Ok(u64::try_from(since_epoch.as_millis())?)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn sharing_tally() -> Tally {
    let mut t = Tally::default();
    t.add("up.joined", 6);
    t.add("up.started_cold", 3);
    t.add("up.unresolved", 1);
    t.add("up.already_holding", 2);
    t.add("up.refused_capacity.global", 1);
    t.add("miss.group.src", 1);
    t.add("saved.joins", 6);
    t.add("saved.wall_ms", 120_000);
    t.add("ready.count", 3);
    t.observe("ready.cold_ms", 12_000);
    t.add("cmd.agent.mcp.up", 8);
    t.add("cmd.agent.cli.ls", 2);
    t
}

/// Counters of agents, of a human, of old days, and the session and guard figures.
fn caller_tally() -> Tally {
    let mut t = Tally::default();
    t.add("cmd.agent.mcp.up", 10);
    t.add("cmd.agent.mcp.ls", 6);
    t.add("cmd.agent.cli.up", 2);
    t.add("cmd.agent.cli.leave", 2);
    t.add("cmd.human.cli.view", 31);
    t.add("cmd.human.cli.doctor", 21);
    t.add("cmd.human.cli.dev", 11);
    t.add("cmd.cli.ls", 58);
    t.add("cmd.cli.view", 31);
    t.add("sessions.agent", 44);
    t.add("sessions.agent.up", 14);
    t.add("up.calls.subagent", 9);
    t.add("up.variant", 6);
    t.add("guard.denied", 9);
    t.add("guard.denied.direct", 3);
    t.add("guard.denied.script", 4);
    t.add("guard.denied.wrapper", 1);
    t.add("guard.denied.dll", 1);
    t.add("guard.denied.subagent", 8);
    t.add("err.config_error", 7);
    t.add("err.internal", 1);
    t.add("up.joined", 1);
    t
}

/// The rows of one section of the plain text, up to the blank row.
#[track_caller]
fn section<'a>(text: &'a str, title: &str) -> TestResult<Vec<&'a str>> {
    let mut rows = text.lines().skip_while(|row| *row != title).peekable();
    rows.next().ok_or("no such section")?;
    Ok(rows.take_while(|row| !row.is_empty()).collect())
}

#[test]
fn report_off_prints_off_text_even_with_data() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &sharing_tally())?;
    let out = world.run(&["report"], Some("0"))?;
    assert_eq!(out.status.code(), Some(0));
    let config = world.config.path().join("timeshare/config.toml");
    let expected = format!(
        "Telemetry is off, so there is no report.\n\
         Turn it on: set [telemetry] enabled = true in {},\n\
         or set TIMESHARE_TELEMETRY=1.\n\
         {FOOTER}\n",
        config.display()
    );
    assert_eq!(stdout(&out), expected);
    Ok(())
}

#[test]
fn report_empty() -> TestResult {
    let world = World::new()?;
    let out = world.run(&["report"], None)?;
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.starts_with("No telemetry yet.\n"), "{text}");
    assert!(text.contains(FOOTER), "{text}");
    let dir = world.telemetry_dir().display().to_string();
    assert!(
        text.contains(&format!(
            "Data: {dir}   Turn off: [telemetry] enabled = false"
        )),
        "{text}"
    );
    Ok(())
}

#[test]
fn report_empty_for_a_project_filter_names_the_project() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &sharing_tally())?;
    let out = world.run(&["report", "--project", "other"], None)?;
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(
        text.starts_with("No telemetry for project other.\n"),
        "{text}"
    );
    assert!(text.contains(FOOTER), "{text}");
    Ok(())
}

#[test]
fn report_empty_for_a_since_window_names_the_range() -> TestResult {
    let world = World::new()?;
    let now = now_ms()?;
    let today = Day::of(Timestamp(now));
    let store = JsonTelemetryStore::with_today(world.telemetry_dir(), move || today);
    store.add(
        Day(today.0 - 40),
        Some(&ProjectId("shop-web-1234abcd".to_owned())),
        &sharing_tally(),
    )?;
    let out = world.run(&["report", "--since", "7d"], None)?;
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.starts_with("No telemetry in this range.\n"), "{text}");
    assert!(text.contains(FOOTER), "{text}");
    Ok(())
}

#[test]
fn report_tells_same_name_projects_apart() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &sharing_tally())?;
    world.seed("shop-web-5678ef00", &sharing_tally())?;
    let mut blog = Tally::default();
    blog.add("up.started_cold", 4);
    world.seed("blog-9999ffff", &blog)?;
    let text = stdout(&world.run(&["report"], None)?);
    let projects = text
        .split("\nProjects\n")
        .nth(1)
        .ok_or("no Projects section")?;
    assert!(projects.contains("  shop-web-1234abcd  "), "{text}");
    assert!(projects.contains("  shop-web-5678ef00  "), "{text}");
    assert!(projects.contains("  blog  "), "{text}");
    assert!(!projects.contains("blog-9999ffff"), "{text}");
    Ok(())
}

#[test]
fn report_shows_stop_usage() -> TestResult {
    let world = World::new()?;
    let mut t = sharing_tally();
    t.add("cpu.total_ms", 90_000);
    t.observe("stop.peak_rss_mb", 100);
    world.seed("shop-web-1234abcd", &t)?;
    let text = stdout(&world.run(&["report"], None)?);
    assert!(
        text.contains("  peak process memory p50 ~127 MB p90 ~127 MB   total CPU ~1m\n"),
        "{text}"
    );
    Ok(())
}

#[test]
fn report_lifetime_shows_sections_and_footer() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &sharing_tally())?;
    let out = world.run(&["report"], None)?;
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    for section in [
        "Sharing",
        "Savings (estimated)",
        "Processes",
        "Agents",
        "You",
        "Errors",
        "Housekeeping",
        "Projects",
    ] {
        assert!(
            text.contains(&format!("\n{section}\n")),
            "{section}: {text}"
        );
    }
    assert!(text.contains("joined 55%"), "{text}");
    assert!(text.contains("repeat ups 2"), "{text}");
    assert!(
        text.contains("no instance 3   fingerprint differed 1 (src 1)   capacity 1"),
        "{text}"
    );
    // A recorded histogram prints `~`; an empty one prints `-`.
    assert!(text.contains("cold start p50 ~"), "{text}");
    assert!(text.contains("uptime p50 - p90 -"), "{text}");
    assert!(text.contains("instances 3   cold start p50 ~"), "{text}");
    assert!(
        text.contains("  peak process memory p50 - p90 -   total CPU -\n"),
        "{text}"
    );
    assert!(!text.contains("Agent behaviour"), "{text}");
    assert!(
        text.contains(
            "  sessions   in timeshare projects 0   called up 0   up calls in subagents 0\n"
        ),
        "{text}"
    );
    assert!(!text.contains("month granularity"), "{text}");
    assert!(text.contains("cold starts avoided  6"), "{text}");
    assert!(text.contains("wall time ~2m"), "{text}");
    assert!(text.contains("shop-web"), "{text}");
    assert!(text.contains("(mcp 80%, cli 20%)"), "{text}");
    let last_two: Vec<&str> = text.lines().rev().take(2).collect();
    assert_eq!(last_two[1], FOOTER, "{text}");
    assert!(last_two[0].starts_with("Data: "), "{text}");
    Ok(())
}

#[test]
fn report_divides_the_commands_of_agents_a_human_and_old_days() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &caller_tally())?;
    let text = stdout(&world.run(&["report"], None)?);
    assert_eq!(
        section(&text, "Agents")?,
        [
            "  commands   up 12  ls 6  leave 2   (mcp 80%, cli 20%)",
            "  sessions   in timeshare projects 44   called up 14   up calls in subagents 9",
            "  guard denials  9  (direct 3  script 4  wrapper 1  dll 1; in subagents 8)",
            "  variants   up with variant 6",
            "  a start outside timeshare that the guard does not recognise is not counted",
        ]
    );
    assert_eq!(
        section(&text, "You")?,
        ["  commands   view 31  doctor 21  dev 11"]
    );
    assert_eq!(
        section(&text, "Before 0.1.3 (caller not recorded)")?,
        ["  commands   ls 58  view 31"]
    );
    assert_eq!(
        section(&text, "Errors")?,
        ["  errors     config_error 7  internal 1"]
    );
    let order: Vec<usize> = [
        "\nAgents\n",
        "\nYou\n",
        "\nBefore 0.1.3",
        "\nErrors\n",
        "\nHousekeeping\n",
    ]
    .iter()
    .map(|title| text.find(title).ok_or("section missing"))
    .collect::<Result<_, _>>()?;
    assert!(order.is_sorted(), "{text}");
    assert!(!text.contains("sessions   agent"), "{text}");
    assert!(!text.contains("agents tried to start"), "{text}");

    let v: Value = serde_json::from_slice(&world.run(&["report", "--json"], None)?.stdout)?;
    let total = &v["data"]["total"];
    assert_eq!(total["agent_commands"][0], serde_json::json!(["up", 12]));
    assert_eq!(total["agent_mcp_share"], 0.8);
    assert_eq!(total["mcp_share"], 0.8);
    assert_eq!(total["human_commands"][0], serde_json::json!(["view", 31]));
    assert_eq!(
        total["unclassified_commands"][0],
        serde_json::json!(["ls", 58])
    );
    assert_eq!(total["sessions_agent"], 44);
    assert_eq!(total["sessions_human"], 0);
    assert_eq!(total["sessions_called_up"], 14);
    assert_eq!(total["subagent_ups"], 9);
    assert_eq!(total["variant_ups"], 6);
    assert_eq!(total["guard_denied_subagent"], 8);
    assert_eq!(
        total["guard_denied_by_shape"][1],
        serde_json::json!(["script", 4])
    );
    Ok(())
}

#[test]
fn report_without_commands_says_none_and_leaves_out_the_old_block() -> TestResult {
    let world = World::new()?;
    let mut t = Tally::default();
    t.add("up.joined", 1);
    world.seed("shop-web-1234abcd", &t)?;
    let text = stdout(&world.run(&["report"], None)?);
    assert_eq!(
        section(&text, "Agents")?,
        [
            "  commands   none",
            "  sessions   in timeshare projects 0   called up 0   up calls in subagents 0",
            "  guard denials  0",
            "  variants   up with variant 0",
            "  a start outside timeshare that the guard does not recognise is not counted",
        ]
    );
    assert_eq!(section(&text, "You")?, ["  commands   none"]);
    assert_eq!(section(&text, "Errors")?, ["  errors     none"]);
    assert!(!text.contains("Before 0.1.3"), "{text}");
    Ok(())
}

#[test]
fn report_of_only_old_counters_keeps_the_old_mcp_share_in_json() -> TestResult {
    let world = World::new()?;
    let mut t = Tally::default();
    t.add("cmd.mcp.up", 3);
    t.add("cmd.cli.ls", 1);
    world.seed("shop-web-1234abcd", &t)?;
    let text = stdout(&world.run(&["report"], None)?);
    assert_eq!(section(&text, "Agents")?[0], "  commands   none");
    assert_eq!(
        section(&text, "Before 0.1.3 (caller not recorded)")?,
        ["  commands   up 3  ls 1"]
    );
    let v: Value = serde_json::from_slice(&world.run(&["report", "--json"], None)?.stdout)?;
    assert_eq!(v["data"]["total"]["mcp_share"], 0.75);
    assert_eq!(v["data"]["total"]["agent_mcp_share"], 0.0);
    Ok(())
}

#[test]
fn report_project_filter_keeps_only_that_project() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &sharing_tally())?;
    let mut blog = Tally::default();
    blog.add("up.started_cold", 4);
    blog.add("up.variant", 2);
    world.seed("blog-9999ffff", &blog)?;

    let out = world.run(&["report", "--project", "blog"], None)?;
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.contains(", 1 project, project blog\n"), "{text}");
    assert!(
        text.contains("up resolutions   4    joined 0%   cold 100%"),
        "{text}"
    );
    assert!(!text.contains("shop-web"), "{text}");
    // Commands, errors, sessions and guard denials are recorded without a project.
    assert_eq!(
        section(&text, "Agents")?,
        [
            "  commands   not tracked per project",
            "  sessions   not tracked per project",
            "  guard denials  not tracked per project",
            "  variants   up with variant 2",
        ]
    );
    assert_eq!(
        section(&text, "You")?,
        ["  commands   not tracked per project"]
    );
    assert_eq!(
        section(&text, "Errors")?,
        ["  errors     not tracked per project"]
    );
    assert!(!text.contains("Before 0.1.3"), "{text}");
    // No miss group in this project: no parenthesis after `fingerprint differed`.
    assert!(
        text.contains("no instance 4   fingerprint differed 0   capacity 0"),
        "{text}"
    );

    let out = world.run(&["report", "--json", "--project", "shop-web"], None)?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["data"]["status"], "report");
    assert_eq!(
        v["data"]["projects"]
            .as_array()
            .ok_or("projects is not an array")?
            .len(),
        1
    );
    assert_eq!(v["data"]["projects"][0]["name"], "shop-web");
    assert_eq!(v["data"]["total"]["resolutions"], 11);
    Ok(())
}

#[test]
fn report_marks_month_granularity_after_a_fold() -> TestResult {
    let world = World::new()?;
    let now = now_ms()?;
    let today = Day::of(Timestamp(now));
    // Adding a 200-day-old day folds it into a month file.
    let old = Day(today.0 - 200);
    let store = JsonTelemetryStore::with_today(world.telemetry_dir(), move || today);
    let mut t = Tally::default();
    t.add("up.joined", 2);
    store.add(old, Some(&ProjectId("shop-web-1234abcd".to_owned())), &t)?;
    assert!(world.telemetry_dir().join("months").is_dir());
    world.seed("shop-web-1234abcd", &sharing_tally())?;

    let out = world.run(&["report"], None)?;
    let text = stdout(&out);
    let line = format!("before {}: month granularity\n", Day(today.0 - 90));
    assert!(text.contains(&line), "{text}");
    assert!(text.contains("up resolutions   13"), "{text}");

    // A window that starts after the folded month has no coarse edge.
    let out = world.run(&["report", "--since", "30d"], None)?;
    let text = stdout(&out);
    assert!(!text.contains("month granularity"), "{text}");
    assert!(text.contains("up resolutions   11"), "{text}");
    Ok(())
}

#[test]
fn report_since_rejects_bad_value() -> TestResult {
    let world = World::new()?;
    let out = world.run(&["report", "--since", "5q"], None)?;
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("--since"), "{err}");
    Ok(())
}

#[test]
fn report_json_status() -> TestResult {
    let world = World::new()?;
    world.seed("shop-web-1234abcd", &sharing_tally())?;
    let out = world.run(&["report", "--json", "--since", "30d"], None)?;
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["status"], "report");
    assert_eq!(v["data"]["total"]["resolutions"], 11);
    Ok(())
}

#[test]
fn report_json_off_status() -> TestResult {
    let world = World::new()?;
    let out = world.run(&["report", "--json"], Some("off"))?;
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["data"]["status"], "off");
    Ok(())
}

#[test]
fn report_does_not_record_itself() -> TestResult {
    let world = World::new()?;
    world.run(&["report"], None)?;
    let out = world.run(&["report"], None)?;
    assert!(stdout(&out).starts_with("No telemetry yet."));
    Ok(())
}

#[test]
fn doctor_shows_telemetry_state() -> TestResult {
    let world = World::new()?;
    let on = stdout(&world.run(&["doctor"], None)?);
    let dir = world.telemetry_dir().display().to_string();
    assert!(on.contains(&format!("telemetry: on ({dir})")), "{on}");
    assert!(on.contains("max_instances: none"), "{on}");
    let off = stdout(&world.run(&["doctor"], Some("0"))?);
    assert!(off.contains("telemetry: off"), "{off}");
    let cfg = world.config.path().join("timeshare");
    fs::create_dir_all(&cfg)?;
    fs::write(cfg.join("config.toml"), "[limits]\nmax_instances = 4\n")?;
    let limited = stdout(&world.run(&["doctor"], None)?);
    assert!(limited.contains("max_instances: 4"), "{limited}");
    Ok(())
}

#[test]
fn report_of_old_guard_data_does_not_print_subagents_zero() -> TestResult {
    let world = World::new()?;
    let mut t = Tally::default();
    t.add("guard.denied", 3);
    world.seed("shop-web-1234abcd", &t)?;
    let text = stdout(&world.run(&["report"], None)?);
    let rows = section(&text, "Agents")?;
    assert!(rows.contains(&"  guard denials  3"), "{rows:?}");
    assert!(!text.contains("(in subagents 0)"), "{text}");
    Ok(())
}
