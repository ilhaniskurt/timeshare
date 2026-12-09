//! The text of `dev up` and `dev down`.

use super::{HolderView, holders_text, warning_lines};
use crate::term::up_live::{QUICK_MS, waiting_text};
use serde::Serialize;
use timeshare_app::usecases::dev::DownReport;
use timeshare_app::usecases::up_observer::LISTENING_WARNING;
use timeshare_domain::dev_run::{DevRunLine, DevRunRecord, DevRunStep, DevRunVerb};
use timeshare_domain::instance::ReadinessOutcome;

const VERB: usize = 9;

/// `web: waiting for api, db`: a committed instance that is held for the builds of other
/// services. `web: waiting` when no name is known.
pub(crate) fn waiting_line(service: &str, waits_for: &[String]) -> String {
    format!("{service}: {}", waiting_text(waits_for))
}

/// The line of `line` in a table whose first column is `names` wide, or nothing. A
/// `Ready` line can have a second line, the warning of the outcome.
pub(crate) fn up_line(line: &DevRunLine, names: usize) -> Option<String> {
    line_in(line, names, 0)
}

fn line_in(line: &DevRunLine, names: usize, urls: usize) -> Option<String> {
    let service = &line.service.0;
    let (text, warning) = match &line.step {
        DevRunStep::Planned { waits_for } if waits_for.is_empty() => return None,
        DevRunStep::Planned { waits_for } => {
            let each: Vec<&str> = waits_for.iter().map(|s| s.0.as_str()).collect();
            (format!("waits for {}", each.join(", ")), None)
        }
        DevRunStep::Waiting { waits_for } => {
            let each: Vec<String> = waits_for.iter().map(|s| s.0.clone()).collect();
            return Some(waiting_line(service, &each));
        }
        DevRunStep::Committed {
            url,
            branch,
            verb,
            started_by,
            ..
        } => {
            let started = started_by.as_ref().map(|by| format!("started by {by}"));
            let note = match verb {
                DevRunVerb::Joined => started.or_else(|| branch.clone()),
                DevRunVerb::Started | DevRunVerb::Restarted => branch.clone(),
            };
            let verb = verb.as_str();
            let text = format!("{verb:<VERB$}  {url:<urls$}  {}", note.unwrap_or_default());
            (text, None)
        }
        DevRunStep::Ready {
            outcome, after_ms, ..
        } => {
            let listening = *outcome == ReadinessOutcome::Listening;
            if *after_ms <= QUICK_MS && !listening {
                return None;
            }
            let tenths = (after_ms + 50) / 100;
            let text = format!("{:<VERB$}  after {}.{}s", "ready", tenths / 10, tenths % 10);
            (
                text,
                listening.then(|| format!("\n  warning: {LISTENING_WARNING}")),
            )
        }
    };
    let row = format!("{service:<names$}  {text}");
    Some(format!("{}{}", row.trim_end(), warning.unwrap_or_default()))
}

/// The lines of a run as they arrive. The width of the names is that of all planned
/// services, so a wait line is held until the first step that is not a plan. The width of
/// the URLs is that of the longest one seen so far.
#[derive(Default)]
pub(crate) struct UpLines {
    names: usize,
    urls: usize,
    held: Vec<DevRunLine>,
}

impl UpLines {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The lines to print now for `line`.
    pub(crate) fn push(&mut self, line: &DevRunLine) -> Vec<String> {
        if let DevRunStep::Planned { waits_for } = &line.step {
            self.names = self.names.max(line.service.0.chars().count());
            if !waits_for.is_empty() {
                self.held.push(line.clone());
            }
            return Vec::new();
        }
        if let DevRunStep::Committed { url, .. } = &line.step {
            self.urls = self.urls.max(url.chars().count());
        }
        let mut out = self.finish();
        out.extend(line_in(line, self.names, self.urls));
        out
    }

    /// The lines that wait for a later one: call it when the run ends.
    pub(crate) fn finish(&mut self) -> Vec<String> {
        let held = std::mem::take(&mut self.held);
        held.iter()
            .filter_map(|line| up_line(line, self.names))
            .collect()
    }
}

/// `dev up` as JSON.
#[derive(Serialize)]
pub(crate) struct RunView {
    profile: String,
    /// In the order the run committed them.
    services: Vec<RunServiceView>,
}

#[derive(Serialize)]
struct RunServiceView {
    service: String,
    instance: String,
    url: String,
    action: &'static str,
    started_by: Option<String>,
}

/// The view of a dev run: the services it has committed so far.
pub(crate) fn run_view(record: &DevRunRecord) -> RunView {
    let services = record
        .history
        .iter()
        .filter_map(|line| match &line.step {
            DevRunStep::Committed {
                instance,
                url,
                verb,
                started_by,
                ..
            } => Some(RunServiceView {
                service: line.service.0.clone(),
                instance: instance.0.clone(),
                url: url.clone(),
                action: verb.as_str(),
                started_by: started_by.clone(),
            }),
            DevRunStep::Planned { .. } | DevRunStep::Waiting { .. } | DevRunStep::Ready { .. } => {
                None
            }
        })
        .collect();
    RunView {
        profile: record.profile.clone(),
        services,
    }
}

/// `dev down` as JSON.
#[derive(Serialize)]
pub(crate) struct DownView {
    pub(super) cancelled: Vec<String>,
    pub(super) stopped: Vec<StoppedView>,
    pub(super) kept: Vec<KeptView>,
    pub(super) still_held: Vec<String>,
    pub(super) warnings: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct StoppedView {
    pub(super) service: String,
    instance: String,
}

#[derive(Serialize)]
pub(super) struct KeptView {
    pub(super) service: String,
    instance: String,
    pub(super) holders: Vec<HolderView>,
}

/// The view of a `dev down` report.
pub(crate) fn down_view(r: &DownReport) -> DownView {
    DownView {
        cancelled: r.cancelled.iter().map(|id| id.0.clone()).collect(),
        stopped: r
            .stopped
            .iter()
            .map(|t| StoppedView {
                service: t.service.0.clone(),
                instance: t.instance.0.clone(),
            })
            .collect(),
        kept: r
            .kept
            .iter()
            .map(|(t, holders)| KeptView {
                service: t.service.0.clone(),
                instance: t.instance.0.clone(),
                holders: holders.iter().map(HolderView::from).collect(),
            })
            .collect(),
        still_held: r.still_held.iter().map(|s| s.0.clone()).collect(),
        warnings: r.warnings.clone(),
    }
}

/// `cancelled 1 launch` when dev runs were cancelled; then one line for each service:
/// `api  stopped`, or `web  kept       for s-ab12 "note"`; then `api is still held by you; …`
/// for each dependency left up; then one `  warning: …` line for each warning.
pub(crate) fn down_text(v: &DownView) -> String {
    let names = v
        .stopped
        .iter()
        .map(|s| &s.service)
        .chain(v.kept.iter().map(|k| &k.service))
        .map(|service| service.chars().count())
        .max()
        .unwrap_or(0);
    let mut out: Vec<String> = Vec::new();
    match v.cancelled.len() {
        0 => {}
        1 => out.push("cancelled 1 launch".into()),
        n => out.push(format!("cancelled {n} launches")),
    }
    let cancelled = !out.is_empty();
    out.extend(
        v.stopped
            .iter()
            .map(|s| format!("{:<names$}  stopped", s.service)),
    );
    out.extend(v.kept.iter().map(|k| {
        let holders = holders_text(&k.holders);
        format!("{:<names$}  {:<VERB$}  for {holders}", k.service, "kept")
    }));
    if !cancelled && v.stopped.is_empty() && v.kept.is_empty() {
        out.push("nothing to stop".into());
    }
    out.extend(
        v.still_held
            .iter()
            .map(|s| format!("{s} is still held by you; timeshare dev down --all")),
    );
    let mut warnings = Vec::new();
    warning_lines(&mut warnings, &v.warnings);
    out.extend(warnings.into_iter().map(|w| format!("  {w}")));
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::{TestResult, dev_run};
    use timeshare_app::usecases::claims_view::HolderLine;
    use timeshare_app::usecases::dev::DownTarget;
    use timeshare_app::usecases::up_observer::LISTENING_WARNING;
    use timeshare_domain::dev_run::{DevRunId, DevRunStep, DevRunVerb};
    use timeshare_domain::ids::{InstanceId, ServiceName};
    use timeshare_domain::instance::ReadinessOutcome;
    use timeshare_domain::session::{HolderKind, Liveness};
    use timeshare_domain::time::Timestamp;

    fn name(s: &str) -> ServiceName {
        ServiceName(s.into())
    }

    fn planned(service: &str, waits_for: &[&str]) -> DevRunLine {
        DevRunLine {
            service: name(service),
            step: DevRunStep::Planned {
                waits_for: waits_for.iter().map(|s| name(s)).collect(),
            },
        }
    }

    fn committed(
        service: &str,
        verb: DevRunVerb,
        url: &str,
        branch: Option<&str>,
        started_by: Option<&str>,
    ) -> DevRunLine {
        DevRunLine {
            service: name(service),
            step: DevRunStep::Committed {
                instance: InstanceId(format!("demo.{service}.1.0")),
                url: url.into(),
                branch: branch.map(str::to_owned),
                verb,
                started_by: started_by.map(str::to_owned),
            },
        }
    }

    fn ready(service: &str, outcome: ReadinessOutcome, after_ms: u64) -> DevRunLine {
        DevRunLine {
            service: name(service),
            step: DevRunStep::Ready {
                instance: InstanceId(format!("demo.{service}.1.0")),
                outcome,
                after_ms,
            },
        }
    }

    fn started_api() -> DevRunLine {
        committed(
            "api",
            DevRunVerb::Started,
            "https://localhost:7078",
            Some("main"),
            None,
        )
    }

    #[test]
    fn started_shows_the_branch() {
        assert_eq!(
            up_line(&started_api(), 3).as_deref(),
            Some("api  started    https://localhost:7078  main")
        );
    }

    #[test]
    fn planned_with_waits_says_what_it_waits_for() {
        assert_eq!(
            up_line(&planned("web", &["api"]), 3).as_deref(),
            Some("web  waits for api")
        );
        assert_eq!(
            up_line(&planned("web", &["api", "db"]), 3).as_deref(),
            Some("web  waits for api, db")
        );
    }

    #[test]
    fn a_held_instance_says_what_it_waits_for() {
        let waiting = |names: &[&str]| DevRunLine {
            service: name("web"),
            step: DevRunStep::Waiting {
                waits_for: names.iter().map(|s| name(s)).collect(),
            },
        };
        assert_eq!(
            up_line(&waiting(&["api", "db"]), 3).as_deref(),
            Some("web: waiting for api, db")
        );
        assert_eq!(up_line(&waiting(&[]), 3).as_deref(), Some("web: waiting"));
        let mut lines = UpLines::new();
        assert_eq!(lines.push(&planned("web", &["api"])), Vec::<String>::new());
        assert_eq!(
            lines.push(&waiting(&["api"])),
            [
                "web  waits for api".to_owned(),
                "web: waiting for api".to_owned()
            ]
        );
    }

    #[test]
    fn planned_without_waits_prints_nothing() {
        assert_eq!(up_line(&planned("api", &[]), 3), None);
    }

    #[test]
    fn joined_shows_who_started_it_else_the_branch() {
        let line = |branch, by| {
            committed(
                "web",
                DevRunVerb::Joined,
                "http://localhost:5173",
                branch,
                by,
            )
        };
        assert_eq!(
            up_line(&line(Some("main"), Some("s-cb87")), 3).as_deref(),
            Some("web  joined     http://localhost:5173  started by s-cb87")
        );
        assert_eq!(
            up_line(&line(Some("main"), None), 3).as_deref(),
            Some("web  joined     http://localhost:5173  main")
        );
        assert_eq!(
            up_line(&line(None, None), 3).as_deref(),
            Some("web  joined     http://localhost:5173")
        );
    }

    #[test]
    fn restarted_shows_the_branch() {
        let line = committed(
            "api",
            DevRunVerb::Restarted,
            "https://localhost:7078",
            Some("main"),
            None,
        );
        assert_eq!(
            up_line(&line, 3).as_deref(),
            Some("api  restarted  https://localhost:7078  main")
        );
    }

    #[test]
    fn ready_shows_the_wait() {
        assert_eq!(
            up_line(&ready("api", ReadinessOutcome::Answered, 4300), 3).as_deref(),
            Some("api  ready      after 4.3s")
        );
        assert_eq!(
            up_line(&ready("api", ReadinessOutcome::Answered, 12_340), 3).as_deref(),
            Some("api  ready      after 12.3s")
        );
    }

    #[test]
    fn ready_within_half_a_second_prints_nothing() {
        assert_eq!(
            up_line(&ready("api", ReadinessOutcome::Answered, 500), 3),
            None
        );
        assert_eq!(
            up_line(&ready("api", ReadinessOutcome::Answered, 501), 3).as_deref(),
            Some("api  ready      after 0.5s")
        );
    }

    #[test]
    fn a_listening_outcome_adds_the_warning_even_when_quick() {
        let expected = format!("api  ready      after 4.3s\n  warning: {LISTENING_WARNING}");
        assert_eq!(
            up_line(&ready("api", ReadinessOutcome::Listening, 4300), 3).as_deref(),
            Some(expected.as_str())
        );
        let quick = format!("api  ready      after 0.1s\n  warning: {LISTENING_WARNING}");
        assert_eq!(
            up_line(&ready("api", ReadinessOutcome::Listening, 100), 3).as_deref(),
            Some(quick.as_str())
        );
    }

    #[test]
    fn names_are_padded_to_the_longest() {
        assert_eq!(
            up_line(&started_api(), 8).as_deref(),
            Some("api       started    https://localhost:7078  main")
        );
    }

    #[test]
    fn the_run_prints_the_example_of_the_design() {
        let history = [
            planned("api", &[]),
            planned("web", &["api"]),
            started_api(),
            committed(
                "web",
                DevRunVerb::Joined,
                "http://localhost:5173",
                Some("main"),
                Some("s-cb87"),
            ),
            ready("api", ReadinessOutcome::Answered, 4300),
        ];
        let mut lines = UpLines::new();
        let mut printed = Vec::new();
        for line in &history {
            printed.extend(lines.push(line));
        }
        printed.extend(lines.finish());
        assert_eq!(
            printed,
            [
                "web  waits for api",
                "api  started    https://localhost:7078  main",
                "web  joined     http://localhost:5173   started by s-cb87",
                "api  ready      after 4.3s",
            ]
        );
    }

    #[test]
    fn a_wait_line_has_the_width_of_every_planned_name() {
        let mut lines = UpLines::new();
        let mut printed = lines.push(&planned("web", &["database"]));
        printed.extend(lines.push(&planned("database", &[])));
        assert_eq!(printed, Vec::<String>::new());
        printed.extend(lines.push(&started_api()));
        assert_eq!(
            printed,
            [
                "web       waits for database",
                "api       started    https://localhost:7078  main",
            ]
        );
    }

    #[test]
    fn a_wait_line_is_not_lost_when_the_run_ends_first() {
        let mut lines = UpLines::new();
        assert_eq!(lines.push(&planned("web", &["api"])), Vec::<String>::new());
        assert_eq!(lines.finish(), ["web  waits for api"]);
        assert_eq!(lines.finish(), Vec::<String>::new());
    }

    #[test]
    fn the_url_column_grows_with_the_longest_url() {
        let mut lines = UpLines::new();
        lines.push(&planned("api", &[]));
        let short = lines.push(&committed(
            "api",
            DevRunVerb::Started,
            "http://a:1",
            Some("main"),
            None,
        ));
        let long = lines.push(&committed(
            "api",
            DevRunVerb::Joined,
            "http://localhost:5173",
            Some("main"),
            None,
        ));
        let after = lines.push(&committed(
            "api",
            DevRunVerb::Joined,
            "http://a:1",
            Some("main"),
            None,
        ));
        assert_eq!(short, ["api  started    http://a:1  main"]);
        assert_eq!(long, ["api  joined     http://localhost:5173  main"]);
        assert_eq!(after, ["api  joined     http://a:1             main"]);
    }

    fn holder(label: &str, note: Option<&str>) -> HolderLine {
        HolderLine {
            label: label.into(),
            session_id: label.into(),
            kind: HolderKind::Agent,
            liveness: Liveness::Live,
            note: note.map(str::to_owned),
            mismatch: None,
            is_caller: false,
        }
    }

    fn target(service: &str) -> DownTarget {
        DownTarget {
            service: name(service),
            instance: InstanceId(format!("demo.{service}.1.0")),
        }
    }

    #[test]
    fn the_json_of_a_run_lists_its_services_in_start_order() -> TestResult {
        let record = DevRunRecord {
            profile: "front".into(),
            history: vec![
                planned("api", &[]),
                planned("web", &["api"]),
                started_api(),
                ready("api", ReadinessOutcome::Answered, 4300),
                committed(
                    "web",
                    DevRunVerb::Joined,
                    "http://localhost:5173",
                    Some("main"),
                    Some("s-cb87"),
                ),
            ],
            ..dev_run("run-1", "demo-0123abcd", Timestamp(1))
        };

        let json = serde_json::to_value(run_view(&record))?;

        assert_eq!(json["profile"], "front");
        let services = json["services"].as_array().ok_or("no services")?;
        assert_eq!(services.len(), 2);
        assert_eq!(services[0]["service"], "api");
        assert_eq!(services[0]["instance"], "demo.api.1.0");
        assert_eq!(services[0]["url"], "https://localhost:7078");
        assert_eq!(services[0]["action"], "started");
        assert!(services[0]["started_by"].is_null());
        assert_eq!(services[1]["service"], "web");
        assert_eq!(services[1]["action"], "joined");
        assert_eq!(services[1]["started_by"], "s-cb87");
        Ok(())
    }

    #[test]
    fn down_prints_a_line_for_each_service() {
        let report = DownReport {
            stopped: vec![target("api")],
            kept: vec![(target("web"), vec![holder("s-cb87", None)])],
            ..DownReport::default()
        };
        assert_eq!(
            down_text(&down_view(&report)),
            "api  stopped\nweb  kept       for s-cb87"
        );
    }

    #[test]
    fn down_names_every_holder_that_keeps_a_service() {
        let report = DownReport {
            stopped: Vec::new(),
            kept: vec![(
                target("web"),
                vec![
                    holder("s-ab12", Some("editing map SSE")),
                    holder("s-cb87", None),
                ],
            )],
            ..DownReport::default()
        };
        assert_eq!(
            down_text(&down_view(&report)),
            "web  kept       for s-ab12 \"editing map SSE\", s-cb87"
        );
    }

    #[test]
    fn down_pads_the_names_and_ends_with_the_warnings() {
        let report = DownReport {
            stopped: vec![target("database")],
            kept: vec![(target("web"), vec![holder("s-cb87", None)])],
            warnings: vec!["demo.web.1.0: boom".into()],
            ..DownReport::default()
        };
        assert_eq!(
            down_text(&down_view(&report)),
            "database  stopped\n\
             web       kept       for s-cb87\n\
             \x20 warning: demo.web.1.0: boom"
        );
    }

    #[test]
    fn down_with_nothing_to_stop_says_so() {
        assert_eq!(
            down_text(&down_view(&DownReport::default())),
            "nothing to stop"
        );
    }

    #[test]
    fn down_says_how_many_launches_it_cancelled() {
        let one = DownReport {
            cancelled: vec![DevRunId("a".into())],
            stopped: vec![target("api")],
            ..DownReport::default()
        };
        assert_eq!(
            down_text(&down_view(&one)),
            "cancelled 1 launch\napi  stopped"
        );
        let two = DownReport {
            cancelled: vec![DevRunId("a".into()), DevRunId("b".into())],
            ..DownReport::default()
        };
        assert_eq!(down_text(&down_view(&two)), "cancelled 2 launches");
    }

    #[test]
    fn down_names_a_dependency_that_stays_up() {
        let report = DownReport {
            stopped: vec![target("web")],
            still_held: vec![name("api")],
            ..DownReport::default()
        };
        assert_eq!(
            down_text(&down_view(&report)),
            "web  stopped\napi is still held by you; timeshare dev down --all"
        );
    }

    #[test]
    fn down_json_keeps_its_shape() -> TestResult {
        let report = DownReport {
            stopped: vec![target("api")],
            kept: vec![(target("web"), vec![holder("s-cb87", None)])],
            warnings: vec!["w".into()],
            cancelled: vec![DevRunId("run-1".into())],
            still_held: vec![name("db")],
        };
        let json = serde_json::to_value(down_view(&report))?;
        assert_eq!(json["stopped"][0]["service"], "api");
        assert_eq!(json["stopped"][0]["instance"], "demo.api.1.0");
        assert_eq!(json["kept"][0]["service"], "web");
        assert_eq!(json["kept"][0]["holders"][0]["label"], "s-cb87");
        assert_eq!(json["warnings"][0], "w");
        assert_eq!(json["cancelled"][0], "run-1");
        assert_eq!(json["still_held"][0], "db");
        assert_eq!(json.as_object().map(serde_json::Map::len), Some(5));
        Ok(())
    }
}
