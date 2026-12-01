//! `setup`: connect timeshare to an agent harness.

use crate::deps::InstallDeps;
use crate::error::AppError;
use crate::ports::harness::Harness;
use crate::ports::install::InstallObserver;
use crate::usecases::install::detect_install;
use std::sync::Arc;
use timeshare_domain::install::{HarnessStatus, InstallSource, MarketplaceSource, marketplace_for};

/// What `setup` would do for one harness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupPlan {
    pub harness: &'static str,
    /// The marketplace that matches how this binary was installed.
    pub marketplace: MarketplaceSource,
    pub current: HarnessStatus,
    /// The install commands, one argv each, to show before they run.
    pub commands: Vec<Vec<String>>,
}

/// What applying a plan does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupAction {
    /// The plugin is already installed from this source.
    AlreadySetUp,
    Install,
    /// The marketplace is already added from this source: install only the plugin.
    Finish,
    /// Remove the install from the other source, then install.
    Replace,
}

impl SetupPlan {
    /// What to do, or why not: another source without `force` is a conflict.
    pub fn action(&self, force: bool) -> Result<SetupAction, AppError> {
        let (marketplace, finished) = match &self.current {
            HarnessStatus::NotInstalled => return Ok(SetupAction::Install),
            HarnessStatus::Partial { marketplace } => (marketplace, false),
            HarnessStatus::Installed { marketplace, .. } => (marketplace, true),
        };
        if *marketplace == self.marketplace {
            Ok(if finished {
                SetupAction::AlreadySetUp
            } else {
                SetupAction::Finish
            })
        } else if force {
            Ok(SetupAction::Replace)
        } else {
            Err(AppError::SourceConflict(format!(
                "the plugin is installed from {} but this binary matches {}; \
                 rerun with --force to replace it",
                describe_source(marketplace),
                describe_source(&self.marketplace)
            )))
        }
    }
}

/// `directory /path`, `github owner/repo` or `github owner/repo#ref`.
pub fn describe_source(m: &MarketplaceSource) -> String {
    match m {
        MarketplaceSource::Directory(dir) => format!("directory {}", dir.display()),
        MarketplaceSource::GitHub {
            repo,
            git_ref: Some(r),
        } => format!("github {repo}#{r}"),
        MarketplaceSource::GitHub {
            repo,
            git_ref: None,
        } => format!("github {repo}"),
    }
}

fn harness_of(install: &InstallDeps, name: &str) -> Result<Arc<dyn Harness>, AppError> {
    install.harnesses.get(name).ok_or_else(|| {
        AppError::Usage(format!(
            "unknown harness {name}; known: {}",
            install.harnesses.names().join(", ")
        ))
    })
}

/// Reads the install source and the harness state, and lists the commands to run.
pub fn setup_plan(install: &InstallDeps, harness: &str) -> Result<SetupPlan, AppError> {
    let h = harness_of(install, harness)?;
    let detected = detect_install(install)?;
    let marketplace = match (&detected.source, &detected.main_checkout) {
        // A worktree install reads the plugin from the main checkout.
        (InstallSource::LocalPath { .. }, Some(main)) => MarketplaceSource::Directory(main.clone()),
        (source, _) => marketplace_for(source, &install.github_repo),
    };
    if matches!(&marketplace, MarketplaceSource::GitHub { repo, .. } if repo.is_empty()) {
        return Err(AppError::UnknownInstall(
            "this build has no GitHub repository configured; install from a checkout \
             with cargo install --path and run timeshare setup cc"
                .into(),
        ));
    }
    let current = h.status()?;
    let commands = match &current {
        HarnessStatus::Partial { marketplace: m } if *m == marketplace => h.finish_commands(),
        HarnessStatus::NotInstalled
        | HarnessStatus::Installed { .. }
        | HarnessStatus::Partial { .. } => h.install_commands(&marketplace),
    };
    Ok(SetupPlan {
        harness: h.name(),
        marketplace,
        current,
        commands,
    })
}

/// Installs the plugin. The same source is a no-op, or only the plugin install when the
/// marketplace is there without it; another source needs `force`, which removes it first.
pub fn setup_apply(
    install: &InstallDeps,
    plan: &SetupPlan,
    force: bool,
    observer: &dyn InstallObserver,
) -> Result<(), AppError> {
    let action = plan.action(force)?;
    let h = harness_of(install, plan.harness)?;
    match action {
        SetupAction::AlreadySetUp => Ok(()),
        SetupAction::Install => Ok(h.install(&plan.marketplace, observer)?),
        SetupAction::Finish => Ok(h.finish(observer)?),
        SetupAction::Replace => {
            h.remove(observer)?;
            Ok(h.install(&plan.marketplace, observer)?)
        }
    }
}

/// Removes the plugin and its marketplace. Nothing installed is a no-op.
pub fn setup_remove(
    install: &InstallDeps,
    harness: &str,
    observer: &dyn InstallObserver,
) -> Result<(), AppError> {
    let h = harness_of(install, harness)?;
    match h.status()? {
        HarnessStatus::NotInstalled => Ok(()),
        HarnessStatus::Installed { .. } | HarnessStatus::Partial { .. } => Ok(h.remove(observer)?),
    }
}

/// The plugin state in one harness.
pub fn setup_status(install: &InstallDeps, harness: &str) -> Result<HarnessStatus, AppError> {
    Ok(harness_of(install, harness)?.status()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::git::CheckoutInfo;
    use crate::ports::install::{InstallError, InstallPhase, Unobserved};
    use crate::testing::{
        HarnessCall, InstallWorld, RecordingObserver, TestResult, expect_err, install_world,
    };
    use timeshare_domain::install::InstallSource;

    fn dir(p: &str) -> MarketplaceSource {
        MarketplaceSource::Directory(p.into())
    }

    fn installed(m: MarketplaceSource) -> HarnessStatus {
        HarnessStatus::Installed {
            marketplace: m,
            plugin_version: Some("0.1.0".into()),
        }
    }

    fn local_world() -> InstallWorld {
        let world = install_world();
        world.add_probe(
            "cargo",
            Ok(Some(InstallSource::LocalPath {
                checkout: "/src/ts".into(),
            })),
        );
        world.git().set(
            "/src/ts",
            CheckoutInfo {
                root: "/src/ts".into(),
                common_dir: Some("/src/ts/.git".into()),
                is_primary: true,
                branch: Some("main".into()),
                head: None,
                dirty: false,
            },
        );
        world
    }

    #[test]
    fn setup_plan_local_uses_directory() -> TestResult {
        let world = local_world();
        let plan = setup_plan(&world.deps(), "claude")?;
        assert_eq!(plan.harness, "claude");
        assert_eq!(plan.marketplace, dir("/src/ts"));
        assert_eq!(plan.current, HarnessStatus::NotInstalled);
        assert_eq!(plan.commands, vec![vec!["claude", "install", "/src/ts"]]);
        Ok(())
    }

    #[test]
    fn setup_plan_worktree_uses_main_checkout() -> TestResult {
        let world = install_world();
        let wt = "/src/ts/.claude/worktrees/w";
        world.add_probe(
            "cargo",
            Ok(Some(InstallSource::LocalPath {
                checkout: wt.into(),
            })),
        );
        world.git().set(
            wt,
            CheckoutInfo {
                root: wt.into(),
                common_dir: Some("/src/ts/.git".into()),
                is_primary: false,
                branch: Some("w".into()),
                head: None,
                dirty: false,
            },
        );
        // The plugin is installed from the main checkout: the same source, so no change.
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        assert_eq!(plan.marketplace, dir("/src/ts"));
        assert_eq!(plan.commands, vec![vec!["claude", "install", "/src/ts"]]);
        setup_apply(&deps, &plan, false, &Unobserved)?;
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn setup_without_github_repo_refuses_for_non_local() -> TestResult {
        let mut world = install_world();
        world.github_repo = String::new();
        let deps = world.deps();
        let Err(AppError::UnknownInstall(msg)) = setup_plan(&deps, "claude") else {
            return Err("expected UnknownInstall".into());
        };
        assert_eq!(
            msg,
            "this build has no GitHub repository configured; install from a checkout \
             with cargo install --path and run timeshare setup cc"
        );
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn setup_plan_without_probe_uses_github() -> TestResult {
        let world = install_world();
        let plan = setup_plan(&world.deps(), "claude")?;
        assert_eq!(
            plan.marketplace,
            MarketplaceSource::GitHub {
                repo: "owner/timeshare".into(),
                git_ref: None
            }
        );
        Ok(())
    }

    #[test]
    fn setup_apply_installs_when_not_installed() -> TestResult {
        let world = local_world();
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        setup_apply(&deps, &plan, false, &Unobserved)?;
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Install(dir("/src/ts"))]
        );
        Ok(())
    }

    #[test]
    fn setup_apply_and_remove_tell_a_watcher_each_plugin_command() -> TestResult {
        let world = local_world();
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        let seen = RecordingObserver::new();
        setup_apply(&deps, &plan, false, &seen)?;
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        setup_remove(&deps, "claude", &seen)?;
        let all = seen.seen();
        let details: Vec<Option<&str>> = all.iter().map(|p| p.detail.as_deref()).collect();
        assert_eq!(
            details,
            [Some("claude install /src/ts"), Some("claude remove")]
        );
        assert!(seen.phases().iter().all(|p| *p == InstallPhase::Plugin));
        Ok(())
    }

    #[test]
    fn setup_apply_same_source_is_noop() -> TestResult {
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        assert_eq!(plan.action(false)?, SetupAction::AlreadySetUp);
        setup_apply(&deps, &plan, false, &Unobserved)?;
        setup_apply(&deps, &plan, true, &Unobserved)?;
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn setup_apply_other_source_conflicts() -> TestResult {
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/other"))));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        let Err(AppError::SourceConflict(msg)) = setup_apply(&deps, &plan, false, &Unobserved)
        else {
            return Err("expected SourceConflict".into());
        };
        assert!(msg.contains("directory /other"), "{msg}");
        assert!(msg.contains("directory /src/ts"), "{msg}");
        assert!(msg.contains("--force"), "{msg}");
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn setup_apply_force_replaces() -> TestResult {
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/other"))));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        assert_eq!(plan.action(true)?, SetupAction::Replace);
        setup_apply(&deps, &plan, true, &Unobserved)?;
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Remove, HarnessCall::Install(dir("/src/ts"))]
        );
        Ok(())
    }

    #[test]
    fn unknown_harness_is_usage_error() -> TestResult {
        let world = install_world();
        let deps = world.deps();
        let expected = AppError::Usage("unknown harness zed; known: claude".into());
        assert_eq!(expect_err(setup_plan(&deps, "zed"))?, expected);
        assert_eq!(
            expect_err(setup_remove(&deps, "zed", &Unobserved))?,
            expected
        );
        assert_eq!(expect_err(setup_status(&deps, "zed"))?, expected);
        Ok(())
    }

    #[test]
    fn remove_calls_harness_only_when_installed() -> TestResult {
        let world = install_world();
        let deps = world.deps();
        setup_remove(&deps, "claude", &Unobserved)?;
        assert_eq!(world.harness().calls(), vec![]);
        world.harness().set_status(Ok(installed(dir("/x"))));
        setup_remove(&deps, "claude", &Unobserved)?;
        assert_eq!(world.harness().calls(), vec![HarnessCall::Remove]);
        Ok(())
    }

    fn partial(m: MarketplaceSource) -> HarnessStatus {
        HarnessStatus::Partial { marketplace: m }
    }

    #[test]
    fn setup_partial_same_source_only_installs_the_plugin() -> TestResult {
        let world = local_world();
        world.harness().set_status(Ok(partial(dir("/src/ts"))));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        assert_eq!(plan.action(false)?, SetupAction::Finish);
        assert_eq!(plan.commands, vec![vec!["claude", "finish"]]);
        setup_apply(&deps, &plan, false, &Unobserved)?;
        assert_eq!(world.harness().calls(), vec![HarnessCall::Finish]);
        Ok(())
    }

    #[test]
    fn setup_partial_other_source_conflicts_and_force_replaces() -> TestResult {
        let world = local_world();
        world.harness().set_status(Ok(partial(dir("/other"))));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        assert_eq!(plan.commands, vec![vec!["claude", "install", "/src/ts"]]);
        let Err(AppError::SourceConflict(msg)) = setup_apply(&deps, &plan, false, &Unobserved)
        else {
            return Err("expected SourceConflict".into());
        };
        assert!(msg.contains("directory /other"), "{msg}");
        setup_apply(&deps, &plan, true, &Unobserved)?;
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Remove, HarnessCall::Install(dir("/src/ts"))]
        );
        Ok(())
    }

    #[test]
    fn remove_partial_removes_the_marketplace() -> TestResult {
        let world = install_world();
        world.harness().set_status(Ok(partial(dir("/x"))));
        setup_remove(&world.deps(), "claude", &Unobserved)?;
        assert_eq!(world.harness().calls(), vec![HarnessCall::Remove]);
        Ok(())
    }

    #[test]
    fn harness_failure_is_external() -> TestResult {
        let world = local_world();
        world.harness().set_failure(Some(InstallError::Tool {
            tool: "claude".into(),
            message: "boom".into(),
        }));
        let deps = world.deps();
        let plan = setup_plan(&deps, "claude")?;
        let Err(AppError::External { tool, message }) =
            setup_apply(&deps, &plan, false, &Unobserved)
        else {
            return Err("expected External".into());
        };
        assert_eq!((tool.as_str(), message.as_str()), ("claude", "boom"));
        Ok(())
    }

    #[test]
    fn describe_source_forms() {
        assert_eq!(describe_source(&dir("/a")), "directory /a");
        let gh = |r: Option<&str>| MarketplaceSource::GitHub {
            repo: "o/r".into(),
            git_ref: r.map(str::to_owned),
        };
        assert_eq!(describe_source(&gh(None)), "github o/r");
        assert_eq!(describe_source(&gh(Some("v1"))), "github o/r#v1");
    }
}
