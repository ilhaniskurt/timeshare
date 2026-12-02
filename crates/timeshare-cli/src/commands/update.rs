//! `timeshare update`: replace the binary and the plugin from the install source.

use super::confirm::confirm;
use super::rich::update::Shown;
use super::{Ctx, id_strings, plural};
use crate::args::UpdateArgs;
use crate::compose::{EnvSnapshot, install_deps};
use crate::output::{Done, say};
use crate::term::live::wait;
use crate::term::look::Look;
use crate::term::steps::{Area, Steps};
use serde::Serialize;
use std::collections::BTreeMap;
use std::time::Instant;
use timeshare_app::deps::InstallDeps;
use timeshare_app::error::AppError;
use timeshare_app::ports::install::{InstallObserver, Unobserved};
use timeshare_app::usecases::setup::describe_source;
use timeshare_app::usecases::update::{
    UpdateCheck, UpdateReport, probe_schema, update_apply, update_check,
};
use timeshare_domain::install::{BinaryStep, HarnessStatus, PluginStep, SchemaCheck};

pub(super) const RERUN: &str = "timeshare update --plugin-only";
const FINISH: &str = "run timeshare setup cc to finish the plugin install";

/// What `update` found or did, as JSON.
#[derive(Serialize)]
pub(crate) struct UpdateView {
    result: UpdateResult,
    install: String,
    version: String,
    /// The version of the new binary, when the binary step ran.
    new_version: Option<String>,
    binary: String,
    plugin: String,
    state: String,
    /// Instances that were running before the update.
    running: Vec<String>,
    /// Instances that still run the old binary.
    still_running: Vec<String>,
    /// Instance files with another state schema: schema to number of files.
    other_schema_files: BTreeMap<String, usize>,
    /// Why the plugin step failed, after the binary step worked.
    plugin_error: Option<String>,
    /// Why the plugin step was skipped: the plugin state could not be read.
    plugin_skipped: Option<String>,
    /// True when the user has to restart the harness to load the change.
    restart: bool,
}

/// How an `update` ended. `Partial`: the binary changed and the plugin step failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum UpdateResult {
    Checked,
    NothingToDo,
    Declined,
    Cancelled,
    Updated,
    Partial,
}

/// What `update` prints: the view, its human text and the failure of a partial update.
struct Outcome {
    view: UpdateView,
    text: String,
    /// The same, for a terminal.
    rich: Shown,
    error: Option<AppError>,
}

impl Outcome {
    fn ended(mut view: UpdateView, result: UpdateResult, text: String, rich: Shown) -> Self {
        view.result = result;
        Self {
            view,
            text,
            rich,
            error: None,
        }
    }
}

pub(super) fn run(ctx: &Ctx, args: &UpdateArgs) -> Done {
    let install = install_deps(&EnvSnapshot::capture());
    match execute(ctx, &install, args) {
        Ok(Outcome {
            view,
            text,
            rich,
            error,
        }) => {
            let human = |_: &UpdateView| text.clone();
            let styled = |_: &UpdateView, look: &Look| rich.render(look);
            match error {
                None => ctx.emit_rich(&Ok(view), human, styled),
                Some(err) => ctx.emit_failed_report_rich(&view, &err, human, styled),
            }
        }
        Err(e) => ctx.emit_error(e),
    }
}

fn execute(ctx: &Ctx, install: &InstallDeps, args: &UpdateArgs) -> Result<Outcome, AppError> {
    let yes = args.yes;
    let check = wait(&ctx.screen.err, "Checking install", || {
        update_check(&ctx.deps, install, args.options())
    })?;
    let block = check_block(&check).join("\n");
    let mut view = view_of(&check);
    if args.check {
        let rich = Shown::Check(check);
        return Ok(Outcome::ended(view, UpdateResult::Checked, block, rich));
    }
    if let BinaryStep::Refuse(msg) = &check.plan.binary {
        return Err(AppError::UnknownInstall(msg.clone()));
    }
    let changes = changes(&check);
    if changes.is_empty() {
        let text = format!("{block}\nnothing to update");
        let rich = Shown::NothingToDo(check);
        return Ok(Outcome::ended(view, UpdateResult::NothingToDo, text, rich));
    }
    show_check(ctx, &check, &block);
    if !confirm(&changes, yes, &ctx.screen.err)? {
        let text = "nothing changed".to_owned();
        let rich = Shown::Declined;
        return Ok(Outcome::ended(view, UpdateResult::Declined, text, rich));
    }
    let (check, report) = match install_binary_and_plugin(ctx, install, &check, yes, &mut view)? {
        Installed::Done(done) => *done,
        Installed::Cancelled(message) => {
            let rich = Shown::Cancelled(message.clone());
            return Ok(Outcome::ended(view, UpdateResult::Cancelled, message, rich));
        }
    };
    let summary = summarize(&check, &report);
    let error = plugin_failure(&summary)?;
    let rich = Shown::Summary {
        check,
        report: report.clone(),
        summary: summary.clone(),
    };
    view.result = if summary.failed_after_binary {
        UpdateResult::Partial
    } else {
        UpdateResult::Updated
    };
    view.new_version = summary.new_version;
    view.still_running = id_strings(&report.still_running);
    view.restart = summary.restart;
    view.plugin_error = summary.plugin_error;
    Ok(Outcome {
        view,
        text: summary.lines.join("\n"),
        rich,
        error,
    })
}

/// How the install work of `update` ended.
enum Installed {
    Done(Box<(UpdateCheck, UpdateReport)>),
    /// The user would not stop the running instances; nothing changed.
    Cancelled(String),
}

/// The work after the confirmation: reads the schema of the new binary (which can build it),
/// asks about the running instances when the schema differs, then replaces the binary and
/// the plugin. On a rich stderr the steps are drawn while it runs. The area is gone before
/// a question and before this returns; a step that failed leaves the finished ones above
/// the error.
fn install_binary_and_plugin(
    ctx: &Ctx,
    install: &InstallDeps,
    check: &UpdateCheck,
    yes: bool,
    view: &mut UpdateView,
) -> Result<Installed, AppError> {
    let look = ctx.screen.err;
    let steps = look
        .rich
        .then(|| Steps::for_update(&check.plan.binary, &check.plan.plugin));
    let mut area = None;
    let probed = match &steps {
        Some(steps) if steps.begin_probe() => {
            area = Some(Area::start(look, steps));
            let probed = probe_schema(install, check, steps);
            steps.end_probe(Instant::now(), probed.is_ok());
            probed
        }
        Some(_) => wait(&look, "Checking the new version", || {
            probe_schema(install, check, &Unobserved)
        }),
        None => {
            say_what_runs(&check.plan.binary);
            probe_schema(install, check, &Unobserved)
        }
    };
    let check = probed.map_err(|e| after_failure(area.take(), steps.as_ref(), &look, e))?;
    view.state = schema_text(&check.schema);
    let decided = decide_stop_first(&check, |what| {
        if let Some(area) = area.take() {
            area.end();
        }
        confirm(what, yes, &look)
    });
    let stop_running = match decided {
        Ok(StopFirst::Stop) => true,
        Ok(StopFirst::NotNeeded) => false,
        Ok(StopFirst::Cancel(message)) => return Ok(Installed::Cancelled(message)),
        Err(e) => return Err(after_failure(area.take(), steps.as_ref(), &look, e)),
    };
    let observer: &dyn InstallObserver = steps.as_ref().map_or(&Unobserved, |s| s);
    if let Some(steps) = steps.as_ref() {
        if stop_running {
            steps.add_stop();
        }
        if area.is_none() {
            area = Some(Area::start(look, steps));
        }
    }
    let applied = update_apply(&ctx.deps, install, &check, stop_running, observer);
    if let Some(steps) = steps.as_ref().filter(|_| applied.is_ok()) {
        steps.finish(Instant::now());
    }
    match applied {
        Ok(report) => {
            if let Some(area) = area.take() {
                area.end();
            }
            Ok(Installed::Done(Box::new((check, report))))
        }
        Err(e) => Err(after_failure(area.take(), steps.as_ref(), &look, e)),
    }
}

/// The line of a plain stderr that says what takes a while.
fn say_what_runs(step: &BinaryStep) {
    match step {
        BinaryStep::CargoPath { .. } | BinaryStep::CargoGit { .. } | BinaryStep::CratesIo => {
            say("building timeshare with cargo; this can take a minute\n");
        }
        BinaryStep::Release => say("downloading the latest release\n"),
        BinaryStep::Current | BinaryStep::Skip | BinaryStep::Refuse(_) => {}
    }
}

/// Ends the area, shows the steps that finished as `✔` lines above the error that the caller
/// prints, and returns the error.
fn after_failure(area: Option<Area>, steps: Option<&Steps>, look: &Look, e: AppError) -> AppError {
    if let Some(area) = area {
        area.end();
    }
    for line in steps.map_or_default(Steps::done_lines) {
        say(&format!("{}\n", line.render(look)));
    }
    e
}

/// Shows what `update` found before it asks, on stderr and not for `--json`: the rich block
/// on a rich stderr, else the plain `block`.
fn show_check(ctx: &Ctx, check: &UpdateCheck, block: &str) {
    if ctx.json {
        return;
    }
    let err = &ctx.screen.err;
    if err.rich {
        say(&format!("{}\n\n", Shown::Check(check.clone()).render(err)));
    } else {
        say(&format!("{block}\n"));
    }
}

/// The failure that a partial update reports next to its view. A plugin step that
/// failed with no new binary is the error of the whole command.
fn plugin_failure(summary: &Summary) -> Result<Option<AppError>, AppError> {
    let tool = "timeshare".to_owned();
    match &summary.plugin_error {
        Some(e) if summary.failed_after_binary => Ok(Some(AppError::External {
            tool,
            message: format!(
                "the binary was updated, but the plugin update failed ({e}); \
                 rerun `{RERUN}`"
            ),
        })),
        Some(e) => Err(AppError::External {
            tool,
            message: e.clone(),
        }),
        None => Ok(None),
    }
}

/// The lines `update` prints after it ran, and what they rest on.
#[derive(Clone, Debug)]
pub(super) struct Summary {
    lines: Vec<String>,
    pub(super) restart: bool,
    /// The version of the new binary; `None` when the binary did not change.
    pub(super) new_version: Option<String>,
    pub(super) plugin_error: Option<String>,
    pub(super) failed_after_binary: bool,
}

pub(super) fn summarize(check: &UpdateCheck, report: &UpdateReport) -> Summary {
    let new_version = report
        .binary
        .as_ref()
        .filter(|b| b.changed)
        .map(|b| b.version.clone());
    let plugin_error = report.plugin.clone().err();
    let restart = new_version.is_some()
        || (plugin_error.is_none()
            && matches!(
                check.plan.plugin,
                PluginStep::Reinstall | PluginStep::Update { .. }
            ));
    let mut lines = Vec::new();
    match (&report.binary, &new_version) {
        (_, Some(new)) => lines.push(match rebuilt(check, new) {
            Rebuilt::Same(commit) => format!("binary: rebuilt, same commit ({commit})"),
            Rebuilt::FromTo(from, to) => format!("binary: {from} → {to}"),
        }),
        (Some(b), None) => lines.push(format!("binary: already up to date ({})", b.version)),
        (None, None) if check.plan.binary == BinaryStep::Current => {
            lines.push(format!("binary: already up to date ({})", check.version));
        }
        (None, None) => lines.push("binary: not changed".into()),
    }
    if !matches!(check.schema, SchemaCheck::Unknown) {
        lines.push(format!("state: {}", schema_text(&check.schema)));
    }
    match (&plugin_error, &check.plan.plugin) {
        (Some(e), _) => lines.push(format!("plugin: failed: {e}")),
        (None, PluginStep::Reinstall) => lines.push("plugin: reinstalled".into()),
        (None, PluginStep::Current) => lines.push("plugin: already up to date".into()),
        (None, PluginStep::Update { .. }) => lines.push("plugin: updated".into()),
        (None, PluginStep::NotSetUp) => {
            lines.push("plugin: not set up (run timeshare setup cc)".into());
        }
        (None, PluginStep::Unfinished) => {
            lines.push(format!("plugin: not installed ({FINISH})"));
        }
        (None, PluginStep::Skip) => {
            if let Some(why) = &check.harness_error {
                lines.push(format!("plugin: skipped ({why})"));
            }
        }
    }
    if restart {
        lines.push("restart Claude Code".into());
    }
    // Instances keep the old binary only when there is a new one.
    let still = report.still_running.len();
    if still > 0 && new_version.is_some() {
        lines.push(format!(
            "{still} running instance{} keep{} the old binary until restarted: \
             restart them with `timeshare restart <service>`",
            plural(still),
            if still == 1 { "s" } else { "" }
        ));
    }
    let failed_after_binary = new_version.is_some() && plugin_error.is_some();
    if failed_after_binary {
        lines.push(format!(
            "the binary is updated; rerun `{RERUN}` to retry the plugin"
        ));
    }
    Summary {
        lines,
        restart,
        new_version,
        plugin_error,
        failed_after_binary,
    }
}

/// What a new binary replaced.
pub(super) enum Rebuilt {
    /// The commit of both: only uncommitted changes can make a difference.
    Same(String),
    FromTo(String, String),
}

/// Names both binaries. The versions say nothing between two builds of a checkout, so its
/// builds are named by their commits too.
pub(super) fn rebuilt(check: &UpdateCheck, new: &str) -> Rebuilt {
    let head = check.checkout.as_ref().and_then(|c| c.head.as_ref());
    let Some(head) = head else {
        return Rebuilt::FromTo(check.version.clone(), new.to_owned());
    };
    let dirty = check.checkout.as_ref().is_some_and(|c| c.dirty);
    let mut to: String = head.chars().take(7).collect();
    let same = check.build.sha.as_ref() == Some(&to);
    if dirty {
        to.push_str(", dirty");
    }
    if same && check.version == new {
        return Rebuilt::Same(to);
    }
    let from = check.build.commit().map_or_else(
        || check.version.clone(),
        |commit| format!("{} ({commit})", check.version),
    );
    Rebuilt::FromTo(from, format!("{new} ({to})"))
}

/// What to do about the running instances before the binary changes.
#[derive(Debug, PartialEq, Eq)]
enum StopFirst {
    /// Nothing to ask: the state format is the same or unknown, or nothing runs.
    NotNeeded,
    Stop,
    /// The user declined: change nothing. The text says what to do.
    Cancel(String),
}

/// When the new binary has another state schema and instances run, asks (through `ask`)
/// whether to stop them first. A "no" cancels the update, because the new binary would
/// refuse to read the state of the instances that still run.
fn decide_stop_first(
    check: &UpdateCheck,
    ask: impl FnOnce(&[String]) -> Result<bool, AppError>,
) -> Result<StopFirst, AppError> {
    let SchemaCheck::Differs { ours, new } = check.schema else {
        return Ok(StopFirst::NotNeeded);
    };
    let n = check.running.len();
    if n == 0 {
        return Ok(StopFirst::NotNeeded);
    }
    let question = format!(
        "the new binary uses state schema {new}, this one uses {ours}; \
         stop {n} running instance{} first?",
        plural(n)
    );
    if ask(&[question])? {
        Ok(StopFirst::Stop)
    } else {
        Ok(StopFirst::Cancel(format!(
            "update cancelled: the new version uses state schema {new}, and {n} running \
             instances use schema {ours}; stop them first or rerun and answer yes"
        )))
    }
}

fn view_of(check: &UpdateCheck) -> UpdateView {
    UpdateView {
        result: UpdateResult::Checked,
        install: check.install_line.clone(),
        version: check.version.clone(),
        new_version: None,
        binary: binary_action(&check.plan.binary),
        plugin: plugin_action(&check.plan.plugin),
        state: schema_text(&check.schema),
        running: id_strings(&check.running),
        still_running: Vec::new(),
        other_schema_files: check
            .other_schema
            .iter()
            .map(|(schema, n)| (schema.to_string(), *n))
            .collect(),
        plugin_error: None,
        plugin_skipped: check.harness_error.clone(),
        restart: false,
    }
}

pub(super) fn binary_action(step: &BinaryStep) -> String {
    match step {
        BinaryStep::CargoPath { .. } => "cargo install from the working tree".into(),
        BinaryStep::CargoGit { url } => format!("cargo install from {url}"),
        BinaryStep::CratesIo => "cargo install the newest version from crates.io".into(),
        BinaryStep::Release => "download the latest release".into(),
        BinaryStep::Current => "up to date".into(),
        BinaryStep::Skip => "skipped".into(),
        BinaryStep::Refuse(msg) => format!("refused: {msg}"),
    }
}

pub(super) fn plugin_action(step: &PluginStep) -> String {
    match step {
        PluginStep::Reinstall => "marketplace update, then reinstall".into(),
        PluginStep::Update { .. } => "marketplace update, then plugin update".into(),
        PluginStep::NotSetUp => "nothing to update (run timeshare setup cc)".into(),
        PluginStep::Unfinished => format!("nothing to update ({FINISH})"),
        PluginStep::Current => "up to date".into(),
        PluginStep::Skip => "skipped".into(),
    }
}

pub(super) fn schema_text(schema: &SchemaCheck) -> String {
    match schema {
        SchemaCheck::Same(n) => format!("schema {n} → {n} (compatible)"),
        SchemaCheck::Differs { ours, new } => {
            format!("schema {ours} → {new} (differs: running instances must stop)")
        }
        SchemaCheck::Unknown => "checked during update".into(),
    }
}

/// The `--check` block: one row per part, with what `update` would do under it.
fn check_block(check: &UpdateCheck) -> Vec<String> {
    let mut lines = vec![
        format!("binary   {}   {}", check.install_line, check.version),
        format!("         update: {}", binary_action(&check.plan.binary)),
    ];
    let plugin_row = match &check.harness {
        Some((
            name,
            HarnessStatus::Installed {
                marketplace,
                plugin_version,
            },
        )) => format!(
            "plugin   {name}: {}   (marketplace: {})",
            plugin_version.as_deref().unwrap_or("unknown version"),
            describe_source(marketplace)
        ),
        Some((name, HarnessStatus::Partial { marketplace })) => format!(
            "plugin   {name}: not installed   (marketplace: {})",
            describe_source(marketplace)
        ),
        _ if check.harness_error.is_some() => format!(
            "plugin   skipped ({})",
            check.harness_error.as_deref().unwrap_or_default()
        ),
        _ if check.plan.plugin == PluginStep::Skip => "plugin   skipped".into(),
        _ => "plugin   not set up".into(),
    };
    lines.push(plugin_row);
    lines.push(format!(
        "         update: {}",
        plugin_action(&check.plan.plugin)
    ));
    if check.other_schema.is_empty() {
        lines.push(format!("state    {}", schema_text(&check.schema)));
    } else {
        let found: Vec<String> = check.other_schema.keys().map(u32::to_string).collect();
        lines.push(format!(
            "state    found schema {} files; this timeshare uses schema {}",
            found.join(", "),
            check.state_schema
        ));
        lines.push(format!("         update: {}", schema_text(&check.schema)));
    }
    let running = running_parts(check);
    lines.push(if running.is_empty() {
        "running  none".into()
    } else {
        format!("running  {}", running.join(", "))
    });
    lines
}

/// What runs now: the instances that keep the old binary, and the files of a schema above ours.
pub(super) fn running_parts(check: &UpdateCheck) -> Vec<String> {
    let n = check.running.len();
    let mut running = Vec::new();
    if n > 0 {
        running.push(format!(
            "{n} instance{} (they keep the old binary until restarted)",
            plural(n)
        ));
    }
    running.extend(
        check
            .other_schema
            .iter()
            .map(|(schema, k)| format!("{k} unreadable, schema {schema}")),
    );
    running
}

/// What the prompt lists: the parts that change.
fn changes(check: &UpdateCheck) -> Vec<String> {
    let mut lines = Vec::new();
    if !matches!(check.plan.binary, BinaryStep::Skip | BinaryStep::Current) {
        lines.push(format!("binary: {}", binary_action(&check.plan.binary)));
    }
    if !matches!(
        check.plan.plugin,
        PluginStep::Skip | PluginStep::Current | PluginStep::NotSetUp | PluginStep::Unfinished
    ) {
        lines.push(format!("plugin: {}", plugin_action(&check.plan.plugin)));
    }
    if !lines.is_empty() {
        lines.insert(0, "timeshare will update:".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use timeshare_app::ports::git::CheckoutInfo;
    use timeshare_app::ports::install::UpdatedBinary;
    use timeshare_domain::ids::InstanceId;
    use timeshare_domain::install::{InstallSource, UpdatePlan};

    fn check(schema: SchemaCheck, running: usize) -> UpdateCheck {
        UpdateCheck {
            plan: UpdatePlan {
                source: InstallSource::LocalPath {
                    checkout: "/src/ts".into(),
                },
                binary: BinaryStep::CargoPath {
                    checkout: "/src/ts".into(),
                },
                plugin: PluginStep::Skip,
            },
            install_line: "local checkout /src/ts".into(),
            checkout: None,
            build: crate::build_info(),
            version: "0.1.0".into(),
            harness: None,
            harness_error: None,
            schema,
            running: (0..running).map(|i| InstanceId(format!("i{i}"))).collect(),
            other_schema: BTreeMap::new(),
            state_schema: 1,
        }
    }

    const DIFFERS: SchemaCheck = SchemaCheck::Differs { ours: 1, new: 2 };

    fn report(version: &str, changed: bool) -> UpdateReport {
        UpdateReport {
            binary: Some(UpdatedBinary {
                version: version.into(),
                changed,
            }),
            plugin: Ok(()),
            still_running: vec![InstanceId("i0".into())],
        }
    }

    #[test]
    fn an_unchanged_binary_is_already_up_to_date() {
        let mut c = check(SchemaCheck::Unknown, 1);
        c.plan.binary = BinaryStep::Release;
        let s = summarize(&c, &report("0.1.0", false));
        assert_eq!(s.lines, ["binary: already up to date (0.1.0)"]);
        assert!(!s.restart);
        assert_eq!(s.new_version, None);
        assert!(!s.failed_after_binary);
    }

    fn at(c: &mut UpdateCheck, built: &str, head: &str, dirty: bool) {
        c.build.sha = Some(built.into());
        c.build.dirty = false;
        c.checkout = Some(CheckoutInfo {
            root: "/src/ts".into(),
            common_dir: None,
            is_primary: true,
            branch: Some("main".into()),
            head: Some(head.into()),
            dirty,
        });
    }

    #[test]
    fn a_rebuild_of_a_checkout_names_the_commits() {
        let line = |built, head, dirty| {
            let mut c = check(SchemaCheck::Unknown, 0);
            at(&mut c, built, head, dirty);
            summarize(&c, &report("0.1.0", true)).lines.remove(0)
        };
        assert_eq!(
            line("a1b2c3d", "9f02ab1cc", false),
            "binary: 0.1.0 (a1b2c3d) → 0.1.0 (9f02ab1)"
        );
        assert_eq!(
            line("a1b2c3d", "a1b2c3dff", true),
            "binary: rebuilt, same commit (a1b2c3d, dirty)"
        );
    }

    #[test]
    fn what_is_current_is_not_a_change() {
        let mut c = check(SchemaCheck::Same(1), 0);
        c.plan.binary = BinaryStep::Current;
        c.plan.plugin = PluginStep::Current;
        assert_eq!(changes(&c), Vec::<String>::new());
        let block = check_block(&c).join("\n");
        assert!(block.contains("update: up to date"), "{block}");
        c.plan.plugin = PluginStep::Reinstall;
        assert_eq!(
            changes(&c),
            [
                "timeshare will update:",
                "plugin: marketplace update, then reinstall"
            ]
        );
    }

    #[test]
    fn a_changed_binary_names_both_versions_and_asks_for_a_restart() {
        let s = summarize(&check(SchemaCheck::Unknown, 1), &report("0.2.0", true));
        assert_eq!(s.lines[0], "binary: 0.1.0 → 0.2.0");
        assert!(
            s.lines.contains(&"restart Claude Code".to_owned()),
            "{:?}",
            s.lines
        );
        assert!(s.restart);
        assert_eq!(s.new_version, Some("0.2.0".into()));
    }

    /// Runs the decision with an answer, and returns what it asked.
    fn decide(
        check: &UpdateCheck,
        answer: &Result<bool, AppError>,
    ) -> (Result<StopFirst, AppError>, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let result = decide_stop_first(check, |what| {
            asked.borrow_mut().extend(what.iter().cloned());
            answer.clone()
        });
        (result, asked.into_inner())
    }

    #[test]
    fn no_question_unless_the_schema_differs_and_instances_run() {
        for c in [
            check(SchemaCheck::Same(1), 2),
            check(SchemaCheck::Unknown, 2),
            check(DIFFERS, 0),
        ] {
            let (result, asked) = decide(&c, &Err(AppError::Internal("asked".into())));
            assert_eq!(result, Ok(StopFirst::NotNeeded));
            assert_eq!(asked, Vec::<String>::new());
        }
    }

    #[test]
    fn yes_stops_first() {
        let (result, asked) = decide(&check(DIFFERS, 2), &Ok(true));
        assert_eq!(result, Ok(StopFirst::Stop));
        assert_eq!(
            asked,
            ["the new binary uses state schema 2, this one uses 1; \
                 stop 2 running instances first?"]
        );
    }

    #[test]
    fn no_cancels_the_update_with_the_exact_message() {
        let (result, _) = decide(&check(DIFFERS, 3), &Ok(false));
        assert_eq!(
            result,
            Ok(StopFirst::Cancel(
                "update cancelled: the new version uses state schema 2, and 3 running \
                 instances use schema 1; stop them first or rerun and answer yes"
                    .into()
            ))
        );
    }

    #[test]
    fn a_failed_prompt_is_the_error() {
        let (result, _) = decide(&check(DIFFERS, 1), &Err(AppError::NeedsYes("rerun".into())));
        assert_eq!(result, Err(AppError::NeedsYes("rerun".into())));
    }
}
