//! `update`: replace the binary and the plugin from the install source.

use crate::deps::{Deps, InstallDeps};
use crate::error::AppError;
use crate::ports::git::CheckoutInfo;
use crate::ports::install::{
    Amount, InstallError, InstallObserver, InstallPhase, InstallProgress, UpdatedBinary,
};
use crate::usecases::install::{detect_install, install_line};
use crate::usecases::stop::request_stop;
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_domain::ids::InstanceId;
use timeshare_domain::install::{
    BinaryStep, BuildInfo, HarnessStatus, InstallSource, MarketplaceSource, PluginStep,
    SchemaCheck, UpdatePlan, UpdateScope, plan_update,
};
use timeshare_domain::instance::StopReason;

/// How often `stop_all` looks at the store.
const POLL: Duration = Duration::from_millis(200);
/// Time on top of the stop grace that a supervisor gets to finish a stop.
const STOP_SLACK: Duration = Duration::from_secs(5);

/// What an `update` is asked to do. An [`UpdateScope`] alone does not force.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateOptions {
    pub scope: UpdateScope,
    /// Install again what is there already.
    pub force: bool,
}

impl From<UpdateScope> for UpdateOptions {
    fn from(scope: UpdateScope) -> Self {
        Self {
            scope,
            force: false,
        }
    }
}

/// What `update` would do, and what it would affect. Nothing has changed yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCheck {
    pub plan: UpdatePlan,
    pub install_line: String,
    /// The local checkout as it is now, for a local-path install.
    pub checkout: Option<CheckoutInfo>,
    /// How the running binary was built.
    pub build: BuildInfo,
    /// The version of the running binary.
    pub version: String,
    /// The first harness that has the plugin or its marketplace, with its state.
    pub harness: Option<(&'static str, HarnessStatus)>,
    /// Why the plugin state could not be read. The plugin step is `Skip` then.
    pub harness_error: Option<String>,
    pub schema: SchemaCheck,
    /// Instances that are not stopped, in all projects.
    pub running: Vec<InstanceId>,
    /// Instance files with another state schema: schema to number of files. They count as
    /// running, because this binary cannot tell.
    pub other_schema: BTreeMap<u32, usize>,
    /// The state schema this binary uses.
    pub state_schema: u32,
}

/// What `update` changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateReport {
    /// `None` when the binary step was skipped.
    pub binary: Option<UpdatedBinary>,
    /// The plugin step failed after the binary step succeeded: the text says why.
    pub plugin: Result<(), String>,
    /// Instances that still run the old binary.
    pub still_running: Vec<InstanceId>,
}

/// Reads the install source, the plugin state and the running instances. Changes nothing
/// and builds nothing: `schema` is `Unknown` until [`probe_schema`] runs, unless the
/// binary stays. A local-path install leaves out a step that would install again what is
/// there, unless `options` forces it.
pub fn update_check(
    deps: &Deps,
    install: &InstallDeps,
    options: impl Into<UpdateOptions>,
) -> Result<UpdateCheck, AppError> {
    let UpdateOptions { scope, force } = options.into();
    let detected = detect_install(install)?;
    // `--binary-only` never reads the plugin state: `claude` need not work for it.
    let (harness, harness_error) = if scope == UpdateScope::BinaryOnly {
        (None, None)
    } else {
        match installed_harness(install) {
            Ok(found) => (found, None),
            // The plugin is all there is to do: say why it cannot be done.
            Err(e) if scope == UpdateScope::PluginOnly => return Err(e.into()),
            // The binary step does not need the harness: skip the plugin and say why.
            Err(e) => (None, Some(e.to_string())),
        }
    };
    let status = harness
        .as_ref()
        .map_or(HarnessStatus::NotInstalled, |(_, s)| s.clone());
    let mut plan = plan_update(&detected.source, &status, scope);
    if harness_error.is_some() {
        plan.plugin = PluginStep::Skip;
    }
    // Only a local-path install has a checkout, so no other install compares anything.
    if detected.checkout.is_some() && !force {
        let plugin_current =
            plan.plugin == PluginStep::Reinstall && plugin_is_current(install, harness.as_ref());
        plan.leave_out(detected.is_current(), plugin_current);
    }
    let schema = if plan.binary == BinaryStep::Current {
        SchemaCheck::Same(install.state_schema)
    } else {
        SchemaCheck::Unknown
    };
    let running = deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| !i.state.is_stopped())
        .map(|i| i.id)
        .collect();
    let mut other_schema = BTreeMap::new();
    for (_, schema) in deps.store.other_schema_instances()? {
        *other_schema.entry(schema).or_insert(0) += 1;
    }
    Ok(UpdateCheck {
        install_line: install_line(&detected),
        checkout: detected.checkout,
        build: install.build.clone(),
        version: install.build.version.clone(),
        plan,
        harness,
        harness_error,
        schema,
        running,
        other_schema,
        state_schema: install.state_schema,
    })
}

fn plugin_is_current(
    install: &InstallDeps,
    harness: Option<&(&'static str, HarnessStatus)>,
) -> bool {
    let Some((name, HarnessStatus::Installed { marketplace, .. })) = harness else {
        return false;
    };
    install
        .harnesses
        .get(name)
        .is_some_and(|h| h.is_current(marketplace))
}

fn installed_harness(
    install: &InstallDeps,
) -> Result<Option<(&'static str, HarnessStatus)>, InstallError> {
    for h in install.harnesses.iter() {
        let status = h.status()?;
        if matches!(
            status,
            HarnessStatus::Installed { .. } | HarnessStatus::Partial { .. }
        ) {
            return Ok(Some((h.name(), status)));
        }
    }
    Ok(None)
}

/// Reads the state schema of the binary the plan would install. This can build the new
/// binary, so a real `update` calls it after the user confirmed, and `--check` never does.
/// Returns `check` with `schema` set.
pub fn probe_schema(
    install: &InstallDeps,
    check: &UpdateCheck,
    observer: &dyn InstallObserver,
) -> Result<UpdateCheck, AppError> {
    let step = &check.plan.binary;
    if *step == BinaryStep::Current {
        return Ok(check.clone());
    }
    let schema = match install.updaters.iter().find(|u| u.handles(step)) {
        None => SchemaCheck::Unknown,
        Some(updater) => match updater.new_state_schema(step, observer)? {
            Some(new) if new == install.state_schema => SchemaCheck::Same(new),
            Some(new) => SchemaCheck::Differs {
                ours: install.state_schema,
                new,
            },
            None => SchemaCheck::Unknown,
        },
    };
    Ok(UpdateCheck {
        schema,
        ..check.clone()
    })
}

/// Asks the supervisor of each of `ids` to stop, then waits up to `wait` for them to end.
/// Returns the ids that are still live. Reports `Stopping` with the count of ended instances.
pub(crate) fn stop_all(
    deps: &Deps,
    ids: &[InstanceId],
    wait: Duration,
    observer: &dyn InstallObserver,
) -> Result<Vec<InstanceId>, AppError> {
    for id in ids {
        let Some(found) = deps.store.instance(id)? else {
            continue;
        };
        let _lock = deps.lock.project(&found.key.project)?;
        // Read again under the lock: the supervisor may have moved the instance on.
        let Some(mut inst) = deps.store.instance(id)? else {
            continue;
        };
        if inst.state.is_leaving() {
            continue;
        }
        // A supervisor that missed the notify still shows as live in the wait loop
        // below, so the warnings add nothing here.
        request_stop(deps, &mut inst, StopReason::Requested)?;
    }
    let mut waited = Duration::ZERO;
    let mut reported = None;
    loop {
        let live = live_of(deps, ids)?;
        let ended = ids.len().saturating_sub(live.len());
        if !ids.is_empty() && reported != Some(ended) {
            reported = Some(ended);
            observer.progress(
                InstallProgress::new(InstallPhase::Stopping)
                    .amount(Amount::items(count(ended), count(ids.len()))),
            );
        }
        if live.is_empty() || waited >= wait {
            return Ok(live);
        }
        deps.clock.sleep(POLL);
        waited += POLL;
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The ids in `ids` that are in the store and not stopped.
fn live_of(deps: &Deps, ids: &[InstanceId]) -> Result<Vec<InstanceId>, AppError> {
    Ok(deps
        .store
        .instances()?
        .into_iter()
        .filter(|i| ids.contains(&i.id) && !i.state.is_stopped())
        .map(|i| i.id)
        .collect())
}

/// Runs the binary step, then the plugin step. With `stop_running`, stops the running
/// instances first.
///
/// A failed binary step is an error and the plugin is not touched. A failed plugin step
/// after a binary step that worked is a report with `plugin: Err(..)`.
pub fn update_apply(
    deps: &Deps,
    install: &InstallDeps,
    check: &UpdateCheck,
    stop_running: bool,
    observer: &dyn InstallObserver,
) -> Result<UpdateReport, AppError> {
    if let BinaryStep::Refuse(msg) = &check.plan.binary {
        return Err(AppError::UnknownInstall(msg.clone()));
    }
    // Fail before anything changes when the plugin step has no harness to run in.
    let plugin_target = plugin_target(check)?;
    let still_running = if stop_running {
        let wait = deps.settings.stop_grace + STOP_SLACK;
        stop_all(deps, &check.running, wait, observer)?
    } else {
        check.running.clone()
    };
    let binary = match &check.plan.binary {
        BinaryStep::Skip | BinaryStep::Current => None,
        step @ (BinaryStep::CargoPath { .. }
        | BinaryStep::CargoGit { .. }
        | BinaryStep::CratesIo
        | BinaryStep::Release
        | BinaryStep::Refuse(_)) => {
            let updater = install
                .updaters
                .iter()
                .find(|u| u.handles(step))
                .ok_or_else(|| AppError::Internal(format!("no updater handles {step:?}")))?;
            Some(updater.update(step, observer)?)
        }
    };
    let plugin = update_plugin(install, check, plugin_target, binary.as_ref(), observer);
    Ok(UpdateReport {
        binary,
        plugin,
        still_running,
    })
}

/// The harness and its marketplace that the plugin step runs in. `None` when the step
/// changes nothing. A step that changes something without a harness is a bug in the check.
fn plugin_target(
    check: &UpdateCheck,
) -> Result<Option<(&'static str, &MarketplaceSource)>, AppError> {
    if matches!(
        check.plan.plugin,
        PluginStep::NotSetUp | PluginStep::Unfinished | PluginStep::Skip | PluginStep::Current
    ) {
        return Ok(None);
    }
    match &check.harness {
        Some((name, HarnessStatus::Installed { marketplace, .. })) => Ok(Some((name, marketplace))),
        _ => Err(AppError::Internal(format!(
            "the plugin step {:?} has no installed harness to run in",
            check.plan.plugin
        ))),
    }
}

fn update_plugin(
    install: &InstallDeps,
    check: &UpdateCheck,
    target: Option<(&'static str, &MarketplaceSource)>,
    binary: Option<&UpdatedBinary>,
    observer: &dyn InstallObserver,
) -> Result<(), String> {
    let Some((name, marketplace)) = target else {
        return Ok(());
    };
    let step = match (&check.plan.plugin, &check.plan.source, binary) {
        // A release or crates.io install pins the marketplace to the tag of the version it
        // just installed, or, without a binary step, to the version it found installed.
        (
            PluginStep::Update { git_ref: None },
            InstallSource::Release { version, .. } | InstallSource::CratesIo { version },
            b,
        ) => PluginStep::Update {
            git_ref: Some(format!("v{}", b.map_or(version, |b| &b.version))),
        },
        (step, _, _) => step.clone(),
    };
    let harness = install
        .harnesses
        .get(name)
        .ok_or_else(|| format!("unknown harness {name}"))?;
    harness
        .update(marketplace, &step, observer)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::git::{GitError, GitInfo};
    use crate::ports::install::{Amount, InstallError, InstallPhase, InstallProgress, Unobserved};
    use crate::ports::store::StateStore;
    use crate::testing::{
        CallbackLog, FAKE_BOOT, HarnessCall, InstallWorld, RecordingObserver, TestResult, World,
        expect_err, install_world,
    };
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use timeshare_domain::ids::{InstanceKey, ProjectId, ServiceName};
    use timeshare_domain::install::{BuildKind, MarketplaceSource};
    use timeshare_domain::instance::{Instance, InstanceState};
    use timeshare_domain::process::ProcessIdentity;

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

    fn cargo_path() -> BinaryStep {
        BinaryStep::CargoPath {
            checkout: "/src/ts".into(),
        }
    }

    #[track_caller]
    fn running(world: &World, service: &str, state: InstanceState) -> TestResult<Instance> {
        let now = world.deps().clock.now();
        let supervisor = ProcessIdentity {
            pid: 100,
            start_ticks: 1,
            boot_id: FAKE_BOOT.into(),
        };
        world.processes().add_live(supervisor.clone());
        let key = InstanceKey::new(
            ProjectId::derive("demo", Path::new("/w/main/.git")),
            ServiceName(service.into()),
            "/w/main".into(),
            0,
        );
        let inst = Instance {
            state,
            last_ready_at: Some(now),
            supervisor: Some(supervisor),
            ..crate::testing::instance(key, now)
        };
        world.store().put_instance(&inst)?;
        Ok(inst)
    }

    /// A local world whose checkout is at `a1b2c3d…`, with a binary of that commit and a
    /// plugin that is current.
    fn current_world() -> InstallWorld {
        let mut world = local_world();
        world.build.sha = Some("a1b2c3d".into());
        at_head(&world, false);
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        world.harness().set_current(true);
        world
    }

    fn at_head(world: &InstallWorld, dirty: bool) {
        world.git().set(
            "/src/ts",
            CheckoutInfo {
                root: "/src/ts".into(),
                common_dir: Some("/src/ts/.git".into()),
                is_primary: true,
                branch: Some("main".into()),
                head: Some("a1b2c3d4e5".into()),
                dirty,
            },
        );
    }

    #[test]
    fn a_current_local_install_has_nothing_to_do() -> TestResult {
        let core = World::new();
        let world = current_world();
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::All)?;
        assert_eq!(check.plan.binary, BinaryStep::Current);
        assert_eq!(check.plan.plugin, PluginStep::Current);
        assert_eq!(check.schema, SchemaCheck::Same(1));
        assert_eq!(check.install_line, "local checkout /src/ts (main a1b2c3d)");
        // Neither step runs, even when a caller goes on.
        let check = probe_schema(&world.deps(), &check, &Unobserved)?;
        let report = update_apply(&core.deps(), &world.deps(), &check, false, &Unobserved)?;
        assert_eq!(report.binary, None);
        assert_eq!(world.updater().schema_calls(), vec![]);
        assert_eq!(world.updater().steps(), vec![]);
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn changes_in_the_checkout_rebuild_the_binary_and_keep_the_plugin() -> TestResult {
        let core = World::new();
        let world = current_world();
        at_head(&world, true);
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::All)?;
        assert_eq!(check.plan.binary, cargo_path());
        assert_eq!(check.plan.plugin, PluginStep::Current);
        assert_eq!(
            check.install_line,
            "local checkout /src/ts (main a1b2c3d, dirty; installed a1b2c3d)"
        );
        Ok(())
    }

    #[test]
    fn another_plugin_is_reinstalled_and_the_binary_stays() -> TestResult {
        let core = World::new();
        let world = current_world();
        world.harness().set_current(false);
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::All)?;
        assert_eq!(check.plan.binary, BinaryStep::Current);
        assert_eq!(check.plan.plugin, PluginStep::Reinstall);
        Ok(())
    }

    #[test]
    fn force_installs_what_is_there_again() -> TestResult {
        let core = World::new();
        let world = current_world();
        let options = UpdateOptions {
            scope: UpdateScope::All,
            force: true,
        };
        let check = update_check(&core.deps(), &world.deps(), options)?;
        assert_eq!(check.plan.binary, cargo_path());
        assert_eq!(check.plan.plugin, PluginStep::Reinstall);
        assert_eq!(check.schema, SchemaCheck::Unknown);
        assert_eq!(world.harness().current_calls(), 0);
        Ok(())
    }

    /// Counts how often git is asked.
    #[derive(Default)]
    struct CountingGit(AtomicUsize);

    impl GitInfo for CountingGit {
        fn checkout(&self, _: &Path) -> Result<CheckoutInfo, GitError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(GitError::NotARepo)
        }
        fn root(&self, _: &Path) -> Result<Option<PathBuf>, GitError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    #[test]
    fn an_install_that_is_not_local_compares_nothing() -> TestResult {
        let gh = MarketplaceSource::GitHub {
            repo: "o/ts".into(),
            git_ref: None,
        };
        for source in [
            InstallSource::CratesIo {
                version: "0.1.0".into(),
            },
            InstallSource::CargoGit {
                url: "https://x.test/ts.git".into(),
                rev: Some("a1b2c3d".into()),
            },
        ] {
            for marketplace in [gh.clone(), dir("/src/ts")] {
                let core = World::new();
                let mut world = install_world();
                world.build.sha = Some("a1b2c3d".into());
                world.add_probe("cargo", Ok(Some(source.clone())));
                let status = installed(marketplace);
                world.harness().set_status(Ok(status.clone()));
                world.harness().set_current(true);
                let git = Arc::new(CountingGit::default());
                let mut deps = world.deps();
                deps.git = Arc::<CountingGit>::clone(&git);
                let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
                assert_eq!(check.plan, plan_update(&source, &status, UpdateScope::All));
                assert_eq!(check.checkout, None);
                assert_eq!(world.harness().current_calls(), 0);
                assert_eq!(git.0.load(Ordering::SeqCst), 0, "{source:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn check_lists_running_and_schema() -> TestResult {
        let core = World::new();
        let live = running(&core, "web", InstanceState::Ready)?;
        running(
            &core,
            "old",
            InstanceState::Stopped {
                reason: StopReason::Requested,
            },
        )?;
        let world = local_world();
        world.updater().set_schema(Ok(Some(2)));
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::All)?;
        assert_eq!(check.plan.binary, cargo_path());
        assert_eq!(check.plan.plugin, PluginStep::Reinstall);
        assert_eq!(check.running, vec![live.id]);
        assert_eq!(check.schema, SchemaCheck::Unknown);
        assert_eq!(check.version, "0.1.0");
        assert_eq!(check.install_line, "local checkout /src/ts");
        assert_eq!(
            check.harness,
            Some((
                "claude",
                HarnessStatus::Installed {
                    marketplace: dir("/src/ts"),
                    plugin_version: Some("0.1.0".into())
                }
            ))
        );
        // Nothing ran.
        assert_eq!(world.updater().steps(), vec![]);
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn check_counts_instance_files_with_another_schema() -> TestResult {
        let core = World::new();
        let live = running(&core, "web", InstanceState::Ready)?;
        core.store()
            .mark_other_schema_instance("/s/instances/a.json", 2);
        core.store()
            .mark_other_schema_instance("/s/instances/b.json", 2);
        core.store()
            .mark_other_schema_instance("/s/instances/c.json", 0);
        let world = local_world();
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::All)?;
        assert_eq!(check.running, vec![live.id]);
        assert_eq!(check.other_schema, BTreeMap::from([(0, 1), (2, 2)]));
        Ok(())
    }

    #[test]
    fn check_does_not_probe_schema() -> TestResult {
        let core = World::new();
        let world = local_world();
        world.updater().set_schema(Ok(Some(2)));
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::All)?;
        assert_eq!(check.schema, SchemaCheck::Unknown);
        assert_eq!(world.updater().schema_calls(), vec![]);
        assert_eq!(check.plan.plugin, PluginStep::NotSetUp);
        assert_eq!(check.harness, None);
        assert_eq!(check.running, vec![]);
        Ok(())
    }

    #[test]
    fn probe_schema_same_differs_and_unknown() -> TestResult {
        let core = World::new();
        let world = local_world();
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        for (found, expected) in [
            (Some(1), SchemaCheck::Same(1)),
            (Some(2), SchemaCheck::Differs { ours: 1, new: 2 }),
            (None, SchemaCheck::Unknown),
        ] {
            world.updater().set_schema(Ok(found));
            let probed = probe_schema(&deps, &check, &Unobserved)?;
            assert_eq!(probed.schema, expected);
            assert_eq!(probed.plan, check.plan);
        }
        assert_eq!(world.updater().schema_calls(), vec![cargo_path(); 3]);
        Ok(())
    }

    #[test]
    fn probe_schema_failure_is_the_updater_error() -> TestResult {
        let core = World::new();
        let world = local_world();
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        world.updater().set_schema(Err(InstallError::Tool {
            tool: "cargo".into(),
            message: "boom".into(),
        }));
        assert_eq!(
            expect_err(probe_schema(&deps, &check, &Unobserved))?,
            AppError::External {
                tool: "cargo".into(),
                message: "boom".into()
            }
        );
        Ok(())
    }

    #[test]
    fn probe_schema_with_nothing_to_install_asks_no_updater() -> TestResult {
        let core = World::new();
        let world = local_world();
        world.updater().set_schema(Ok(Some(2)));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::PluginOnly)?;
        assert_eq!(check.plan.binary, BinaryStep::Skip);
        let probed = probe_schema(&deps, &check, &Unobserved)?;
        assert_eq!(probed.schema, SchemaCheck::Unknown);
        assert_eq!(world.updater().schema_calls(), vec![]);
        Ok(())
    }

    #[test]
    fn check_binary_only_does_not_ask_the_harness() -> TestResult {
        let core = World::new();
        let world = local_world();
        world
            .harness()
            .set_status(Err(InstallError::Io("claude is broken".into())));
        let check = update_check(&core.deps(), &world.deps(), UpdateScope::BinaryOnly)?;
        assert_eq!(check.plan.plugin, PluginStep::Skip);
        assert_eq!(check.harness, None);
        Ok(())
    }

    #[test]
    fn apply_local_runs_updater_then_reinstall() -> TestResult {
        let core = World::new();
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let report = update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(world.updater().steps(), vec![cargo_path()]);
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Update(dir("/src/ts"), PluginStep::Reinstall)]
        );
        assert_eq!(
            report,
            UpdateReport {
                binary: Some(UpdatedBinary {
                    version: "0.2.0".into(),
                    changed: true,
                }),
                plugin: Ok(()),
                still_running: vec![],
            }
        );
        Ok(())
    }

    #[test]
    fn apply_without_set_up_plugin_touches_no_harness() -> TestResult {
        let core = World::new();
        let world = local_world();
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let report = update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(report.plugin, Ok(()));
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn apply_refuse_is_unknown_install() -> TestResult {
        let core = World::new();
        let world = install_world();
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let BinaryStep::Refuse(msg) = check.plan.binary.clone() else {
            return Err("expected Refuse".into());
        };
        let err = expect_err(update_apply(
            &core.deps(),
            &deps,
            &check,
            false,
            &Unobserved,
        ))?;
        assert_eq!(err, AppError::UnknownInstall(msg));
        assert_eq!(world.updater().steps(), vec![]);
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn binary_failure_skips_plugin() -> TestResult {
        let core = World::new();
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        world.updater().set_result(Err(InstallError::Tool {
            tool: "cargo".into(),
            message: "boom".into(),
        }));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let err = expect_err(update_apply(
            &core.deps(),
            &deps,
            &check,
            false,
            &Unobserved,
        ))?;
        assert_eq!(
            err,
            AppError::External {
                tool: "cargo".into(),
                message: "boom".into()
            }
        );
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn plugin_failure_after_binary_reports_partial() -> TestResult {
        let core = World::new();
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        world.harness().set_failure(Some(InstallError::Tool {
            tool: "claude".into(),
            message: "no network".into(),
        }));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let report = update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(
            report.binary,
            Some(UpdatedBinary {
                version: "0.2.0".into(),
                changed: true,
            })
        );
        assert_eq!(report.plugin, Err("claude: no network".to_owned()));
        Ok(())
    }

    #[test]
    fn schema_differs_and_stop_running_stops_first() -> TestResult {
        let core = World::new();
        let mut core_deps = core.deps();
        core_deps.settings.stop_grace = Duration::ZERO;
        let live = running(&core, "web", InstanceState::Ready)?;
        let world = local_world();
        world.updater().set_schema(Ok(Some(2)));
        let store = Arc::clone(&core_deps.store);
        let id = live.id.clone();
        let callbacks = CallbackLog::default();
        let log = callbacks.clone();
        world.updater().on_update(Box::new(move || {
            log.record(|| {
                let inst = store.instance(&id)?.ok_or("the instance is not stored")?;
                assert!(
                    matches!(inst.state, InstanceState::Stopping { .. }),
                    "{:?}",
                    inst.state
                );
                Ok(())
            });
        }));
        let deps = world.deps();
        let check = update_check(&core_deps, &deps, UpdateScope::All)?;
        let check = probe_schema(&deps, &check, &Unobserved)?;
        assert_eq!(check.schema, SchemaCheck::Differs { ours: 1, new: 2 });
        let report = update_apply(&core_deps, &deps, &check, true, &Unobserved)?;
        assert_eq!(world.updater().steps(), vec![cargo_path()]);
        // No supervisor finishes the stop here, so the instance is still live.
        assert_eq!(report.still_running, vec![live.id]);
        callbacks.check()
    }

    #[test]
    fn apply_without_stop_running_keeps_instances_and_lists_them() -> TestResult {
        let core = World::new();
        let live = running(&core, "web", InstanceState::Ready)?;
        let world = local_world();
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let report = update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(report.still_running, vec![live.id.clone()]);
        let inst = core
            .store()
            .instance(&live.id)?
            .ok_or("the instance is not stored")?;
        assert_eq!(inst.state, InstanceState::Ready);
        Ok(())
    }

    #[test]
    fn stop_all_returns_only_instances_that_are_still_live() -> TestResult {
        let core = World::new();
        let live = running(&core, "web", InstanceState::Ready)?;
        let gone = running(&core, "api", InstanceState::Ready)?;
        let deps = core.deps();
        // The supervisor of `api` finishes its stop as soon as it is asked.
        let store = Arc::clone(&deps.store);
        let api = gone.id.clone();
        let callbacks = CallbackLog::default();
        let log = callbacks.clone();
        core.store().on_put_instance(Box::new(move |i| {
            if i.id == api && matches!(i.state, InstanceState::Stopping { .. }) {
                log.record(|| Ok(store.delete_instance(&i.id)?));
            }
        }));
        let left = stop_all(
            &deps,
            &[live.id.clone(), gone.id],
            Duration::from_secs(1),
            &Unobserved,
        )?;
        assert_eq!(left, vec![live.id]);
        callbacks.check()
    }

    #[test]
    fn stop_all_reports_how_many_instances_have_ended() -> TestResult {
        let core = World::new();
        let live = running(&core, "web", InstanceState::Ready)?;
        let gone = running(&core, "api", InstanceState::Ready)?;
        let deps = core.deps();
        let store = Arc::clone(&deps.store);
        let api = gone.id.clone();
        let callbacks = CallbackLog::default();
        let log = callbacks.clone();
        core.store().on_put_instance(Box::new(move |i| {
            if i.id == api && matches!(i.state, InstanceState::Stopping { .. }) {
                log.record(|| Ok(store.delete_instance(&i.id)?));
            }
        }));
        let seen = RecordingObserver::new();
        let ids = [live.id, gone.id];
        stop_all(&deps, &ids, Duration::from_secs(1), &seen)?;
        let stopping =
            |done| InstallProgress::new(InstallPhase::Stopping).amount(Amount::items(done, 2));
        // One instance ends at once, the other never does: one report for each change.
        assert_eq!(seen.seen(), vec![stopping(1)]);
        callbacks.check()
    }

    #[test]
    fn stop_all_ends_an_instance_of_an_older_schema_by_sigterm_and_writes_nothing() -> TestResult {
        let core = World::new();
        let old = running(&core, "web", InstanceState::Ready)?;
        core.store().mark_older_schema_record(&old.id);
        let left = stop_all(
            &core.deps(),
            std::slice::from_ref(&old.id),
            Duration::ZERO,
            &Unobserved,
        )?;
        // The old supervisor deletes its record; none does here.
        assert_eq!(left, vec![old.id.clone()]);
        assert_eq!(
            core.processes().supervisors_terminated(),
            vec![old.supervisor.clone().ok_or("no supervisor")?]
        );
        assert_eq!(core.processes().notified(), vec![]);
        assert_eq!(core.store().pending_request(&old.id), None);
        assert_eq!(core.store().instance(&old.id)?, Some(old));
        Ok(())
    }

    #[test]
    fn stop_all_with_an_unproven_supervisor_of_an_older_schema_sends_nothing() -> TestResult {
        let core = World::new();
        let old = running(&core, "web", InstanceState::Ready)?;
        core.store().mark_older_schema_record(&old.id);
        core.processes().kill(100);
        let err = expect_err(stop_all(
            &core.deps(),
            std::slice::from_ref(&old.id),
            Duration::ZERO,
            &Unobserved,
        ))?;
        assert_eq!(err, AppError::StateSchema { found: 1, ours: 2 });
        assert_eq!(core.processes().supervisors_terminated(), vec![]);
        Ok(())
    }

    #[test]
    fn stop_all_with_nothing_to_stop_reports_nothing() -> TestResult {
        let core = World::new();
        let seen = RecordingObserver::new();
        stop_all(&core.deps(), &[], Duration::from_secs(1), &seen)?;
        assert_eq!(seen.seen(), vec![]);
        Ok(())
    }

    #[test]
    fn apply_with_stop_running_reports_stopping_then_the_binary_then_the_plugin() -> TestResult {
        let core = World::new();
        let mut core_deps = core.deps();
        core_deps.settings.stop_grace = Duration::ZERO;
        let live = running(&core, "web", InstanceState::Ready)?;
        let world = local_world();
        world.harness().set_status(Ok(installed(dir("/src/ts"))));
        world.updater().set_update_progress(vec![
            InstallProgress::new(InstallPhase::Building).amount(Amount::items(1, 2)),
        ]);
        let deps = world.deps();
        let check = update_check(&core_deps, &deps, UpdateScope::All)?;
        assert_eq!(check.running, vec![live.id]);
        let seen = RecordingObserver::new();
        update_apply(&core_deps, &deps, &check, true, &seen)?;
        let phases = seen.phases();
        assert_eq!(phases.first(), Some(&InstallPhase::Stopping));
        let at = |p: InstallPhase| phases.iter().position(|x| *x == p);
        assert!(
            at(InstallPhase::Stopping) < at(InstallPhase::Building),
            "{phases:?}"
        );
        assert!(
            at(InstallPhase::Building) < at(InstallPhase::Plugin),
            "{phases:?}"
        );
        Ok(())
    }

    #[test]
    fn probe_schema_lets_the_updater_report_the_probe_build() -> TestResult {
        let core = World::new();
        let world = local_world();
        world.updater().set_schema(Ok(Some(1)));
        world
            .updater()
            .set_schema_progress(vec![InstallProgress::new(InstallPhase::Building)]);
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        let seen = RecordingObserver::new();
        probe_schema(&deps, &check, &seen)?;
        assert_eq!(seen.phases(), [InstallPhase::Building]);
        Ok(())
    }

    #[test]
    fn release_plugin_step_gets_tag() -> TestResult {
        let core = World::new();
        let mut world = install_world();
        world.build.kind = BuildKind::Release;
        world.add_probe(
            "dist",
            Ok(Some(InstallSource::Release {
                version: "0.1.0".into(),
                receipt: "/r".into(),
            })),
        );
        let gh = MarketplaceSource::GitHub {
            repo: "owner/timeshare".into(),
            git_ref: Some("v0.1.0".into()),
        };
        world.harness().set_status(Ok(installed(gh.clone())));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        assert_eq!(check.plan.binary, BinaryStep::Release);
        assert_eq!(check.plan.plugin, PluginStep::Update { git_ref: None });
        update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Update(
                gh,
                PluginStep::Update {
                    git_ref: Some("v0.2.0".into())
                }
            )]
        );
        Ok(())
    }

    #[test]
    fn crates_io_plugin_step_gets_tag_of_new_version() -> TestResult {
        let core = World::new();
        let world = install_world();
        world.add_probe(
            "cargo",
            Ok(Some(InstallSource::CratesIo {
                version: "0.1.0".into(),
            })),
        );
        let gh = MarketplaceSource::GitHub {
            repo: "owner/timeshare".into(),
            git_ref: Some("v0.1.0".into()),
        };
        world.harness().set_status(Ok(installed(gh.clone())));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        assert_eq!(check.plan.binary, BinaryStep::CratesIo);
        update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(world.updater().steps(), vec![BinaryStep::CratesIo]);
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Update(
                gh,
                PluginStep::Update {
                    git_ref: Some("v0.2.0".into())
                }
            )]
        );
        Ok(())
    }

    #[test]
    fn plugin_only_release_pins_to_receipt_version() -> TestResult {
        let core = World::new();
        let mut world = install_world();
        world.build.kind = BuildKind::Release;
        world.add_probe(
            "dist",
            Ok(Some(InstallSource::Release {
                version: "0.3.0".into(),
                receipt: "/r".into(),
            })),
        );
        let gh = MarketplaceSource::GitHub {
            repo: "owner/timeshare".into(),
            git_ref: Some("v0.1.0".into()),
        };
        world.harness().set_status(Ok(installed(gh.clone())));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::PluginOnly)?;
        assert_eq!(check.plan.binary, BinaryStep::Skip);
        update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(world.updater().steps(), vec![]);
        assert_eq!(
            world.harness().calls(),
            vec![HarnessCall::Update(
                gh,
                PluginStep::Update {
                    git_ref: Some("v0.3.0".into())
                }
            )]
        );
        Ok(())
    }

    #[test]
    fn harness_status_error_skips_plugin_not_binary() -> TestResult {
        let core = World::new();
        let world = local_world();
        world
            .harness()
            .set_status(Err(InstallError::Io("claude is broken".into())));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        assert_eq!(check.plan.binary, cargo_path());
        assert_eq!(check.plan.plugin, PluginStep::Skip);
        assert_eq!(check.harness, None);
        assert_eq!(check.harness_error, Some("claude is broken".to_owned()));
        let report = update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(world.updater().steps(), vec![cargo_path()]);
        assert_eq!(world.harness().calls(), vec![]);
        assert_eq!(report.plugin, Ok(()));
        assert!(report.binary.is_some());
        Ok(())
    }

    #[test]
    fn harness_status_error_with_plugin_only_is_an_error() -> TestResult {
        let core = World::new();
        let world = local_world();
        world
            .harness()
            .set_status(Err(InstallError::Io("claude is broken".into())));
        let err = expect_err(update_check(
            &core.deps(),
            &world.deps(),
            UpdateScope::PluginOnly,
        ))?;
        assert_eq!(err, AppError::Internal("claude is broken".into()));
        Ok(())
    }

    #[test]
    fn partial_plugin_needs_setup_and_touches_no_harness() -> TestResult {
        let core = World::new();
        let world = local_world();
        let partial = HarnessStatus::Partial {
            marketplace: dir("/src/ts"),
        };
        world.harness().set_status(Ok(partial.clone()));
        let deps = world.deps();
        let check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        assert_eq!(check.plan.plugin, PluginStep::Unfinished);
        assert_eq!(check.harness, Some(("claude", partial)));
        let report = update_apply(&core.deps(), &deps, &check, false, &Unobserved)?;
        assert_eq!(report.plugin, Ok(()));
        assert_eq!(world.updater().steps(), vec![cargo_path()]);
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }

    #[test]
    fn plugin_step_without_harness_is_internal() -> TestResult {
        let core = World::new();
        let world = local_world();
        let deps = world.deps();
        let mut check = update_check(&core.deps(), &deps, UpdateScope::All)?;
        assert_eq!(check.harness, None);
        for step in [PluginStep::Reinstall, PluginStep::Update { git_ref: None }] {
            check.plan.plugin = step;
            let err = expect_err(update_apply(
                &core.deps(),
                &deps,
                &check,
                false,
                &Unobserved,
            ))?;
            assert!(matches!(err, AppError::Internal(_)), "{err:?}");
        }
        // Nothing ran: the binary step does not start with a plugin step it cannot do.
        assert_eq!(world.updater().steps(), vec![]);
        assert_eq!(world.harness().calls(), vec![]);
        Ok(())
    }
}
