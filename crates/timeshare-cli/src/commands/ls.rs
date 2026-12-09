//! `timeshare ls`.

use super::rich;
use super::{Call, ContextView, Ctx, HolderView, holders_text, millis, warning_lines};
use crate::output::Done;
use crate::term::live::wait;
use serde::Serialize;
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::usecases::list::{
    InstanceView, ListReport, ListRequest, context_block, foreign_listener_text, list,
};
use timeshare_domain::instance::Hold;
use timeshare_domain::start_order::{name_without, waiting_word};
use timeshare_domain::time::duration_text;

/// `ls` as JSON.
#[derive(Serialize)]
pub(crate) struct ListView {
    pub(super) instances: Vec<InstanceLine>,
    pub(super) foreign: Vec<ForeignLine>,
    pub(super) warnings: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct InstanceLine {
    id: String,
    pub(super) project: String,
    pub(super) service: String,
    pub(super) checkout: String,
    ordinal: u16,
    pub(super) state: &'static str,
    pub(super) url: String,
    port: u16,
    pub(super) branch: Option<String>,
    pub(super) worktree: bool,
    is_primary: bool,
    /// The variant the instance runs in; `null` for a default instance.
    pub(super) variant: Option<String>,
    pub(super) holders: Vec<HolderView>,
    pub(super) stale: Option<Vec<String>>,
    /// The services a held instance waits for before it launches.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) waiting_for: Vec<String>,
    /// The dependencies the instance runs without.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) without: Vec<String>,
    pub(super) lingering_left_ms: Option<u64>,
    pub(super) human_time_left_ms: Option<u64>,
    free_slots: BTreeMap<String, u32>,
    uptime_ms: u64,
}

#[derive(Serialize)]
pub(super) struct ForeignLine {
    pub(super) port: u16,
    pub(super) pid: Option<u32>,
    pub(super) cmd: Option<String>,
}

impl From<&InstanceView> for InstanceLine {
    fn from(v: &InstanceView) -> Self {
        let i = &v.instance;
        Self {
            id: i.id.0.clone(),
            project: i.key.project.0.clone(),
            service: i.key.service.0.clone(),
            checkout: i.key.checkout.display().to_string(),
            ordinal: i.key.ordinal,
            state: i.state.as_str(),
            url: i.url.clone(),
            port: i.port,
            branch: i.branch.clone(),
            worktree: i.worktree,
            is_primary: i.is_primary,
            variant: i.key.variant.as_ref().map(|v| v.0.clone()),
            holders: v.holders.iter().map(HolderView::from).collect(),
            stale: v.stale.clone(),
            waiting_for: i
                .hold
                .as_ref()
                .map_or_default(Hold::services)
                .into_iter()
                .map(|s| s.0)
                .collect(),
            without: i.missing_deps.iter().map(|s| s.0.clone()).collect(),
            lingering_left_ms: v.lingering_left.map(millis),
            human_time_left_ms: v.human_time_left.map(millis),
            free_slots: v
                .free_slots
                .iter()
                .map(|(cap, n)| (cap.0.clone(), *n))
                .collect(),
            uptime_ms: millis(v.uptime),
        }
    }
}

impl From<ListReport> for ListView {
    fn from(r: ListReport) -> Self {
        Self {
            instances: r.instances.iter().map(InstanceLine::from).collect(),
            foreign: r
                .foreign
                .into_iter()
                .map(|(port, info)| ForeignLine {
                    port,
                    pid: info.pid,
                    cmd: info.cmd,
                })
                .collect(),
            warnings: r.warnings,
        }
    }
}

pub(crate) fn run(ctx: &Ctx, mine: bool, all_projects: bool, context: bool) -> Done {
    let req = request(&ctx.call(), mine, all_projects, context);
    if context {
        let view = list(&ctx.deps, &req).map(|r| ContextView {
            context: context_block(&r),
        });
        return ctx.emit(&view, |v| v.context.clone().unwrap_or_default());
    }
    let report = wait(&ctx.screen.err, "Listing", || list(&ctx.deps, &req));
    let scope = rich::ls::Scope {
        all_projects,
        mine,
        in_project: crate::project_dir::has_config(&ctx.cwd),
    };
    ctx.emit_rich(&report.map(ListView::from), human, |v, look| {
        rich::ls::block(v, scope, look).render(look)
    })
}

/// The `ls` request of `call`.
pub(crate) fn request(
    call: &Call<'_>,
    mine: bool,
    all_projects: bool,
    context: bool,
) -> ListRequest {
    ListRequest {
        cwd: call.cwd.to_path_buf(),
        mine,
        all_projects,
        context,
        hint: call.hint.clone(),
    }
}

/// Runs `ls` without `--context` and returns its JSON view.
pub(crate) fn view(deps: &Deps, req: &ListRequest) -> Result<ListView, AppError> {
    list(deps, req).map(ListView::from)
}

fn human(v: &ListView) -> String {
    let mut out: Vec<String> = v.instances.iter().map(instance_text).collect();
    if out.is_empty() {
        out.push("no instances".into());
    }
    out.extend(v.foreign.iter().map(|f| {
        let info = ListenerInfo {
            pid: f.pid,
            cmd: f.cmd.clone(),
        };
        foreign_listener_text(f.port, &info)
    }));
    warning_lines(&mut out, &v.warnings);
    out.join("\n")
}

fn instance_text(i: &InstanceLine) -> String {
    let mut parts = vec![format!(
        "{}  {}  {}",
        name_without(&i.service, &i.without),
        waiting_word(i.state, &i.waiting_for),
        i.url
    )];
    if i.holders.is_empty() {
        parts.push("no holders".into());
    } else {
        parts.push(format!("held by {}", holders_text(&i.holders)));
    }
    if let Some(left) = i.lingering_left_ms {
        parts.push(format!("lingering, {} left", time_left(left)));
    }
    if let Some(left) = i.human_time_left_ms {
        parts.push(format!("human hold, {} left", time_left(left)));
    }
    if let Some(groups) = &i.stale {
        parts.push(format!("stale: {}", groups.join(", ")));
    }
    let place = match (&i.branch, i.worktree) {
        (Some(branch), true) => format!("worktree {branch}"),
        _ => i.checkout.clone(),
    };
    parts.push(place);
    if let Some(variant) = &i.variant {
        parts.push(format!("variant {variant}"));
    }
    parts.join("  ")
}

pub(super) fn time_left(ms: u64) -> String {
    duration_text(Duration::from_millis(ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    fn line(lingering_left_ms: Option<u64>, human_time_left_ms: Option<u64>) -> InstanceLine {
        InstanceLine {
            id: "p-1.web.0f0f0f0f.0".into(),
            project: "p-1".into(),
            service: "web".into(),
            checkout: "/w/p".into(),
            ordinal: 0,
            state: "ready",
            url: "http://localhost:3000".into(),
            port: 3000,
            branch: None,
            worktree: false,
            is_primary: true,
            variant: None,
            holders: Vec::new(),
            stale: None,
            waiting_for: Vec::new(),
            without: Vec::new(),
            lingering_left_ms,
            human_time_left_ms,
            free_slots: BTreeMap::new(),
            uptime_ms: 0,
        }
    }

    #[test]
    fn time_left_shows_hours_from_60_minutes() {
        assert_eq!(
            instance_text(&line(Some(59 * 60_000), Some(680 * 60_000))),
            "web  ready  http://localhost:3000  no holders  lingering, 59m left  \
             human hold, 11h 20m left  /w/p"
        );
        assert_eq!(
            instance_text(&line(Some(20_000), None)),
            "web  ready  http://localhost:3000  no holders  lingering, <1m left  /w/p"
        );
    }

    #[test]
    fn a_variant_comes_after_the_place_of_a_row() -> TestResult {
        let mut variant = line(None, None);
        variant.variant = Some("testdb".into());
        assert_eq!(
            instance_text(&variant),
            "web  ready  http://localhost:3000  no holders  /w/p  variant testdb"
        );
        variant.worktree = true;
        variant.branch = Some("feat".into());
        assert_eq!(
            instance_text(&variant),
            "web  ready  http://localhost:3000  no holders  worktree feat  variant testdb"
        );
        assert_eq!(serde_json::to_value(&variant)?["variant"], "testdb");
        assert!(serde_json::to_value(line(None, None))?["variant"].is_null());
        Ok(())
    }

    #[test]
    fn a_held_instance_and_one_without_a_dependency_say_so() -> TestResult {
        let mut held = line(None, None);
        held.state = "starting";
        held.waiting_for = vec!["api".into(), "db".into()];
        assert_eq!(
            instance_text(&held),
            "web  starting (waiting for api, db)  http://localhost:3000  no holders  /w/p"
        );
        held.state = "restarting";
        held.waiting_for = vec!["api".into()];
        held.without = vec!["db".into()];
        assert_eq!(
            instance_text(&held),
            "web (without db)  restarting (waiting for api)  http://localhost:3000  no holders  /w/p"
        );
        let json = serde_json::to_value(&held)?;
        assert_eq!(json["state"], "restarting");
        assert_eq!(json["waiting_for"], serde_json::json!(["api"]));
        assert_eq!(json["without"], serde_json::json!(["db"]));
        let plain = serde_json::to_value(line(None, None))?;
        assert!(plain.get("waiting_for").is_none() && plain.get("without").is_none());
        Ok(())
    }

    #[test]
    fn foreign_listener_line_has_no_prefix() {
        let view = ListView {
            instances: Vec::new(),
            foreign: vec![ForeignLine {
                port: 3000,
                pid: Some(4242),
                cmd: Some("node".into()),
            }],
            warnings: Vec::new(),
        };
        assert_eq!(
            human(&view),
            "no instances\nport 3000 is in use by node (pid 4242), not by timeshare"
        );
    }
}
