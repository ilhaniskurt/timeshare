//! `timeshare setup <harness>`: connect timeshare to a harness, show its state or undo it.

use super::confirm::confirm;
use super::{Ctx, rich};
use crate::args::{SetupArgs, SetupMode};
use crate::compose::{EnvSnapshot, install_deps};
use crate::output::Done;
use crate::term::live::wait;
use crate::term::look::Look;
use crate::term::steps::{Area, Steps};
use serde::Serialize;
use std::time::Instant;
use timeshare_app::deps::InstallDeps;
use timeshare_app::error::AppError;
use timeshare_app::ports::install::{InstallObserver, Unobserved};
use timeshare_app::usecases::setup::{
    SetupAction, describe_source, setup_apply, setup_plan, setup_remove, setup_status,
};
use timeshare_domain::install::HarnessStatus;

pub(super) const RESTART: &str = "restart Claude Code to load the plugin";

/// What `setup` did, as JSON.
#[derive(Serialize)]
pub(crate) struct SetupView {
    pub(super) harness: &'static str,
    pub(super) result: SetupResult,
    pub(super) marketplace: Option<String>,
    pub(super) plugin_version: Option<String>,
    /// True when the user has to restart the harness to load the change.
    pub(super) restart: bool,
}

/// How a `setup` ended. `SetUp` and `Partial` come only from `--status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SetupResult {
    SetUp,
    Partial,
    Installed,
    Replaced,
    AlreadySetUp,
    Removed,
    NotSetUp,
    Declined,
}

pub(super) fn run(ctx: &Ctx, args: &SetupArgs) -> Done {
    let install = install_deps(&EnvSnapshot::capture());
    let harness = args.harness.name();
    let result = match args.mode() {
        SetupMode::Status => wait(&ctx.screen.err, "Checking", || status(&install, harness)),
        SetupMode::Remove => remove(&install, harness, args.yes, &ctx.screen.err),
        SetupMode::Install { force } => {
            install_plugin(&install, harness, (args.yes, force), &ctx.screen.err)
        }
    };
    ctx.emit_rich(&result, human, |v, look| rich::setup::block(v).render(look))
}

fn view(harness: &'static str, result: SetupResult, restart: bool) -> SetupView {
    SetupView {
        harness,
        result,
        marketplace: None,
        plugin_version: None,
        restart,
    }
}

fn status(install: &InstallDeps, harness: &'static str) -> Result<SetupView, AppError> {
    Ok(match setup_status(install, harness)? {
        HarnessStatus::NotInstalled => view(harness, SetupResult::NotSetUp, false),
        HarnessStatus::Installed {
            marketplace,
            plugin_version,
        } => SetupView {
            marketplace: Some(describe_source(&marketplace)),
            plugin_version,
            ..view(harness, SetupResult::SetUp, false)
        },
        HarnessStatus::Partial { marketplace } => SetupView {
            marketplace: Some(describe_source(&marketplace)),
            ..view(harness, SetupResult::Partial, false)
        },
    })
}

fn install_plugin(
    install: &InstallDeps,
    harness: &'static str,
    (yes, force): (bool, bool),
    look: &Look,
) -> Result<SetupView, AppError> {
    let plan = wait(look, "Checking", || setup_plan(install, harness))?;
    let marketplace = Some(describe_source(&plan.marketplace));
    let (result, restart) = match plan.action(force)? {
        SetupAction::AlreadySetUp => (SetupResult::AlreadySetUp, false),
        action @ (SetupAction::Install | SetupAction::Finish | SetupAction::Replace) => {
            let mut what = Vec::new();
            if action == SetupAction::Replace {
                what.push(format!(
                    "{harness}: the installed plugin and its marketplace are removed first"
                ));
            }
            what.push(format!("{harness}: timeshare will run:"));
            what.extend(
                plan.commands
                    .iter()
                    .map(|argv| format!("  {}", argv.join(" "))),
            );
            if !confirm(&what, yes, look)? {
                return Ok(view(harness, SetupResult::Declined, false));
            }
            let doing = match action {
                SetupAction::Replace => "Replacing plugin",
                SetupAction::Finish => "Finishing plugin setup",
                SetupAction::Install | SetupAction::AlreadySetUp => "Setting up plugin",
            };
            watched(look, doing, |observer| {
                setup_apply(install, &plan, force, observer)
            })?;
            if action == SetupAction::Replace {
                (SetupResult::Replaced, true)
            } else {
                (SetupResult::Installed, true)
            }
        }
    };
    Ok(SetupView {
        marketplace,
        ..view(harness, result, restart)
    })
}

fn remove(
    install: &InstallDeps,
    harness: &'static str,
    yes: bool,
    look: &Look,
) -> Result<SetupView, AppError> {
    let status = wait(look, "Checking", || setup_status(install, harness))?;
    let what = match status {
        HarnessStatus::NotInstalled => return Ok(view(harness, SetupResult::NotSetUp, false)),
        HarnessStatus::Partial { .. } => [format!(
            "{harness}: timeshare will remove the plugin marketplace (the plugin is not installed)"
        )],
        HarnessStatus::Installed { .. } => [format!(
            "{harness}: timeshare will uninstall the plugin and remove its marketplace"
        )],
    };
    if !confirm(&what, yes, look)? {
        return Ok(view(harness, SetupResult::Declined, false));
    }
    watched(look, "Removing plugin", |observer| {
        setup_remove(install, harness, observer)
    })?;
    Ok(view(harness, SetupResult::Removed, true))
}

/// Runs `work`, and on a rich stderr draws its one step called `name` while it runs. The
/// step is gone when this returns.
fn watched<T>(
    look: &Look,
    name: &str,
    work: impl FnOnce(&dyn InstallObserver) -> Result<T, AppError>,
) -> Result<T, AppError> {
    if !look.rich {
        return work(&Unobserved);
    }
    let steps = Steps::for_plugin(name);
    let area = Area::start(*look, &steps);
    let result = work(&steps);
    if result.is_ok() {
        steps.finish(Instant::now());
    }
    area.end();
    result
}

fn human(v: &SetupView) -> String {
    let h = v.harness;
    let m = v.marketplace.as_deref().unwrap_or("an unknown source");
    let mut lines = vec![match v.result {
        SetupResult::Installed => format!("{h}: set up from {m}"),
        SetupResult::Replaced => format!("{h}: replaced with {m}"),
        SetupResult::AlreadySetUp => format!("{h}: already set up from {m}"),
        SetupResult::Removed => format!("{h}: removed"),
        SetupResult::Declined => format!("{h}: nothing changed"),
        SetupResult::NotSetUp => format!("{h}: not set up"),
        SetupResult::Partial => format!(
            "{h}: marketplace added from {m}, but the plugin is not installed; \
             run timeshare setup {h} to finish"
        ),
        SetupResult::SetUp => {
            let version = v.plugin_version.as_deref().unwrap_or("unknown version");
            format!("{h}: set up, plugin {version} (marketplace: {m})")
        }
    }];
    if v.restart {
        lines.push(RESTART.to_owned());
    }
    lines.join("\n")
}
