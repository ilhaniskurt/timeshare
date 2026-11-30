//! The composition root: the one place that picks the adapters (and the platform).

use crate::args::UserCommand;
use crate::output::say;
use crate::release::{DistReceiptProbe, ReleaseUpdater};
use std::path::PathBuf;
use std::sync::Arc;
use timeshare_app::deps::{Deps, InstallDeps, Settings};
use timeshare_app::ports::harness::HarnessRegistry;
use timeshare_app::ports::install::{InstallProbe, SourceUpdater};
use timeshare_app::ports::session::env;
pub(crate) use timeshare_app::ports::session::{CallerMode, EnvSnapshot};
use timeshare_app::ports::terminal::Terminal;
use timeshare_app::telemetry::Telemetry;
use timeshare_infra::{
    CargoGitUpdater, CargoPathUpdater, CargoProbe, ClaudeCodeHarness, CratesIoUpdater, FileLogSink,
    GitCli, GitFingerprinter, HttpReadiness, JsonDevRunStore, JsonStateStore, JsonTelemetryStore,
    JsonlEventLog, SchemaPolicy, SelectingFingerprinter, StdFiles, SystemClock, TomlConfigLoader,
    UuidIds, WalkFingerprinter, load_settings,
};

#[cfg(not(target_os = "linux"))]
compile_error!("timeshare supports Linux (WSL2) only");

/// Every port wired to its real adapter, for a caller of `mode` running `command` (a
/// CLI command; `None` for the hook and the MCP server), in the environment of this
/// process. The state store reads other schemas as [`schema_policy`] decides.
pub(crate) fn deps_for(mode: CallerMode, command: Option<&UserCommand>) -> Deps {
    deps_with(&EnvSnapshot::capture(), mode, schema_policy(mode, command))
}

/// How a caller of `mode` running `command` treats state files with another schema.
/// The hook reads state leniently and the MCP server refuses. Of the CLI commands, the
/// supervisor keeps running, `doctor` reports them and `update` must still work; every
/// other command, also a new one, refuses.
fn schema_policy(mode: CallerMode, command: Option<&UserCommand>) -> SchemaPolicy {
    match mode {
        CallerMode::Hook => SchemaPolicy::Skip,
        CallerMode::Mcp => SchemaPolicy::Refuse,
        CallerMode::Cli => match command {
            Some(
                UserCommand::Supervise { .. } | UserCommand::Doctor | UserCommand::Update { .. },
            ) => SchemaPolicy::Skip,
            _ => SchemaPolicy::Refuse,
        },
    }
}

/// Every port wired to its real adapter, for a caller of `mode`, with the state store's
/// schema policy `policy`. With telemetry off, no telemetry adapter is built.
pub(crate) fn deps_with(env: &EnvSnapshot, mode: CallerMode, policy: SchemaPolicy) -> Deps {
    let root = state_dir(env);
    let (settings, telemetry_on) = settings(env, mode);
    let telemetry = telemetry_on.then(|| Telemetry {
        store: Arc::new(JsonTelemetryStore::new(root.join("telemetry"))),
        probe: platform::resource_probe(),
    });
    let git = Arc::new(GitCli);
    let store = Arc::new(JsonStateStore::with_policy(root.clone(), policy));
    let platform = platform::adapters(
        env,
        mode,
        Arc::<JsonStateStore>::clone(&store),
        root.clone(),
    );
    Deps {
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidIds),
        config: Arc::new(TomlConfigLoader::new(Arc::<GitCli>::clone(&git))),
        fingerprinter: Arc::new(SelectingFingerprinter::new(
            Arc::<GitCli>::clone(&git),
            Arc::new(GitFingerprinter),
            Arc::new(WalkFingerprinter),
        )),
        git,
        store,
        dev_runs: Arc::new(JsonDevRunStore::with_policy(root.clone(), policy)),
        events: Arc::new(JsonlEventLog::new(root.clone())),
        lock: platform.lock,
        spawner: platform.spawner,
        signaller: platform.signaller,
        identity: platform.identity,
        ports: platform.ports,
        readiness: Arc::new(HttpReadiness),
        logs: Arc::new(FileLogSink::new(root)),
        sessions: platform.sessions,
        runtimes: Arc::new(timeshare_runtimes::default_registry()),
        telemetry,
        settings,
    }
}

/// What `doctor`, `setup` and `update` need. Built on demand: the hook path never calls it.
pub(crate) fn install_deps(env: &EnvSnapshot) -> InstallDeps {
    let paths = platform::user_paths(env);
    let repo = env!("CARGO_PKG_REPOSITORY");
    let cargo_home = paths.cargo_home.clone();
    let github_repo = github_repo(repo);
    let probes: Vec<Arc<dyn InstallProbe>> = vec![Arc::new(DistReceiptProbe), Arc::new(CargoProbe)];
    let updaters: Vec<Arc<dyn SourceUpdater>> = vec![
        Arc::new(CargoPathUpdater {
            cargo: "cargo".into(),
            cargo_home: cargo_home.clone(),
        }),
        Arc::new(CargoGitUpdater {
            cargo: "cargo".into(),
            cargo_home: cargo_home.clone(),
        }),
        Arc::new(CratesIoUpdater {
            cargo: "cargo".into(),
            cargo_home,
        }),
        Arc::new(ReleaseUpdater::new(github_repo, "https://github.com")),
    ];
    let mut harnesses = HarnessRegistry::new();
    harnesses.register(Arc::new(ClaudeCodeHarness {
        claude: "claude".into(),
        marketplace: "timeshare".into(),
        plugin: "timeshare".into(),
    }));
    InstallDeps {
        build: crate::build_info(),
        exe: platform::current_exe(),
        paths,
        probes,
        updaters,
        harnesses: Arc::new(harnesses),
        git: Arc::new(GitCli),
        files: Arc::new(StdFiles),
        github_repo: github_repo.to_owned(),
        state_schema: timeshare_infra::STATE_SCHEMA,
    }
}

/// `owner/repo` from a repository URL: drops a leading `https://github.com/`, then any
/// trailing `/` and `.git`, in any combination. The placeholder owner `OWNER` gives `""`: no
/// repository is configured.
fn github_repo(url: &str) -> &str {
    let mut repo = url.strip_prefix("https://github.com/").unwrap_or(url);
    loop {
        let trimmed = repo
            .strip_suffix('/')
            .or_else(|| repo.strip_suffix(".git"))
            .unwrap_or(repo);
        if trimmed.len() == repo.len() {
            break;
        }
        repo = trimmed;
    }
    if repo.split('/').next() == Some("OWNER") {
        ""
    } else {
        repo
    }
}

/// `TIMESHARE_STATE_DIR`, else `$XDG_STATE_HOME/timeshare`, else `~/.local/state/timeshare`.
pub(crate) fn state_dir(env: &EnvSnapshot) -> PathBuf {
    if let Some(dir) = env.get(env::STATE_DIR) {
        return dir.into();
    }
    platform::user_paths(env).state_home.join("timeshare")
}

/// The terminal of this process, for the `dev` viewer.
pub(crate) fn terminal() -> Box<dyn Terminal> {
    platform::terminal()
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;
    use std::sync::Arc;
    use timeshare_app::ports::install::{CurrentExe, UserPaths};
    use timeshare_app::ports::lock::Lock;
    use timeshare_app::ports::port_probe::PortProbe;
    use timeshare_app::ports::process::{ProcessIdentityProbe, ProcessSignaller, ProcessSpawner};
    use timeshare_app::ports::session::{CallerMode, EnvSnapshot, SessionResolver};
    use timeshare_app::ports::store::StateStore;
    use timeshare_app::ports::telemetry::ResourceProbe;
    use timeshare_app::ports::terminal::Terminal;
    use timeshare_platform_linux::identity::LinuxIdentityProbe;
    use timeshare_platform_linux::install::ProcSelfExe;
    use timeshare_platform_linux::lock::FlockLock;
    use timeshare_platform_linux::ports::LinuxPortProbe;
    use timeshare_platform_linux::resources::LinuxResourceProbe;
    use timeshare_platform_linux::session::LinuxSessionResolver;
    use timeshare_platform_linux::signal::LinuxSignaller;
    use timeshare_platform_linux::spawn::LinuxSpawner;
    use timeshare_platform_linux::terminal::LinuxTerminal;

    pub(super) const NAME: &str = "linux";

    pub(super) fn terminal() -> Box<dyn Terminal> {
        Box::new(LinuxTerminal::new())
    }

    pub(super) fn current_exe() -> Arc<dyn CurrentExe> {
        Arc::new(ProcSelfExe)
    }

    pub(super) fn user_paths(env: &EnvSnapshot) -> UserPaths {
        timeshare_platform_linux::install::user_paths(env)
    }

    pub(super) fn resource_probe() -> Arc<dyn ResourceProbe> {
        Arc::new(LinuxResourceProbe::new())
    }

    pub(super) struct Adapters {
        pub lock: Arc<dyn Lock>,
        pub spawner: Arc<dyn ProcessSpawner>,
        pub signaller: Arc<dyn ProcessSignaller>,
        pub identity: Arc<dyn ProcessIdentityProbe>,
        pub ports: Arc<dyn PortProbe>,
        pub sessions: Arc<dyn SessionResolver>,
    }

    pub(super) fn adapters(
        env: &EnvSnapshot,
        mode: CallerMode,
        store: Arc<dyn StateStore>,
        root: PathBuf,
    ) -> Adapters {
        let probe = Arc::new(LinuxIdentityProbe::new());
        Adapters {
            lock: Arc::new(FlockLock::new(root)),
            spawner: Arc::new(LinuxSpawner::new()),
            signaller: Arc::new(LinuxSignaller::new(LinuxIdentityProbe::new())),
            identity: Arc::<LinuxIdentityProbe>::clone(&probe),
            ports: Arc::new(LinuxPortProbe),
            sessions: Arc::new(LinuxSessionResolver::new(env.clone(), store, probe, mode)),
        }
    }
}

/// The settings from the user config and the env overrides, and whether telemetry is on.
/// Only CLI callers are told what was ignored, because hooks must stay quiet.
fn settings(env: &EnvSnapshot, mode: CallerMode) -> (Settings, bool) {
    let config = platform::user_paths(env)
        .config_dir
        .join("timeshare/config.toml");
    let loaded = load_settings(&config, env);
    if mode == CallerMode::Cli {
        for line in &loaded.warnings {
            say(&format!("timeshare: {line}\n"));
        }
    }
    let settings = Settings {
        platform: platform::NAME.into(),
        ..loaded.settings
    };
    (settings, loaded.telemetry_on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use timeshare_app::testing::TestResult;
    use timeshare_domain::time::Timestamp;

    fn env(vars: &[(&str, &str)]) -> EnvSnapshot {
        vars.iter().copied().collect()
    }

    /// The deps of a caller of `mode` outside a CLI command, in `env`.
    fn deps(env: &EnvSnapshot, mode: CallerMode) -> Deps {
        deps_with(env, mode, schema_policy(mode, None))
    }

    #[track_caller]
    fn policy_of(argv: &[&str]) -> TestResult<Option<SchemaPolicy>> {
        Ok(match crate::args::Cli::try_parse_from(argv)?.command {
            crate::args::Command::User(command) => {
                Some(schema_policy(CallerMode::Cli, Some(&command)))
            }
            crate::args::Command::Edge(_) => None,
        })
    }

    #[test]
    fn supervise_update_and_doctor_read_state_leniently() -> TestResult {
        for argv in [
            &["timeshare", "__supervise", "web-1"][..],
            &["timeshare", "update", "--check"],
            &["timeshare", "doctor"],
        ] {
            assert_eq!(policy_of(argv)?, Some(SchemaPolicy::Skip), "{argv:?}");
        }
        for argv in [
            &["timeshare", "ls"][..],
            &["timeshare", "up"],
            &["timeshare", "stop", "web"],
            &["timeshare", "sweep"],
            &["timeshare", "events"],
        ] {
            assert_eq!(policy_of(argv)?, Some(SchemaPolicy::Refuse), "{argv:?}");
        }
        Ok(())
    }

    #[test]
    fn hook_reads_state_leniently_mcp_and_bare_cli_refuse() {
        assert_eq!(schema_policy(CallerMode::Hook, None), SchemaPolicy::Skip);
        assert_eq!(schema_policy(CallerMode::Mcp, None), SchemaPolicy::Refuse);
        assert_eq!(schema_policy(CallerMode::Cli, None), SchemaPolicy::Refuse);
    }

    #[test]
    fn state_dir_order() {
        assert_eq!(
            state_dir(&env(&[
                ("TIMESHARE_STATE_DIR", "/s"),
                ("XDG_STATE_HOME", "/x")
            ])),
            PathBuf::from("/s")
        );
        assert_eq!(
            state_dir(&env(&[("XDG_STATE_HOME", "/x"), ("HOME", "/h")])),
            PathBuf::from("/x/timeshare")
        );
        assert_eq!(
            state_dir(&env(&[("HOME", "/h")])),
            PathBuf::from("/h/.local/state/timeshare")
        );
    }

    #[test]
    fn settings_read_the_xdg_config_and_name_the_platform() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        let cfg = dir.path().join("timeshare");
        std::fs::create_dir_all(&cfg)?;
        std::fs::write(cfg.join("config.toml"), "port_range = \"30000-30010\"\n")?;
        let xdg = dir.path().to_str().ok_or("the temp path is not UTF-8")?;

        let (from_file, _) = settings(&env(&[("XDG_CONFIG_HOME", xdg)]), CallerMode::Hook);
        assert_eq!(from_file.port_range, 30000..=30010);
        assert_eq!(from_file.platform, "linux");
        assert_eq!(from_file.user_config_path, cfg.join("config.toml"));

        let (overridden, on) = settings(
            &env(&[
                ("XDG_CONFIG_HOME", xdg),
                ("TIMESHARE_PORT_RANGE", "40000-40001"),
                ("TIMESHARE_TELEMETRY", "0"),
            ]),
            CallerMode::Hook,
        );
        assert_eq!(overridden.port_range, 40000..=40001);
        assert!(!on);
        Ok(())
    }

    #[test]
    fn defaults_without_config() {
        let (s, on) = settings(&env(&[("HOME", "/nonexistent")]), CallerMode::Hook);
        assert_eq!(s.max_instances, None);
        assert_eq!(
            s.user_config_path,
            PathBuf::from("/nonexistent/.config/timeshare/config.toml")
        );
        assert!(on);
    }

    #[test]
    fn off_wires_no_telemetry() -> TestResult {
        let state = tempfile::TempDir::new()?;
        let state_dir = state.path().to_str().ok_or("the temp path is not UTF-8")?;
        let base = [("HOME", "/nonexistent"), ("TIMESHARE_STATE_DIR", state_dir)];
        let off = env(&[base[0], base[1], ("TIMESHARE_TELEMETRY", "0")]);
        assert!(deps(&off, CallerMode::Hook).telemetry.is_none());
        let on = deps(&env(&base), CallerMode::Hook);
        let t = on.telemetry.ok_or("telemetry on by default")?;
        assert_eq!(t.store.root(), state.path().join("telemetry"));
        Ok(())
    }

    #[test]
    fn github_repo_strips_url_decoration() {
        for (url, expected) in [
            ("https://github.com/acme/timeshare", "acme/timeshare"),
            ("https://github.com/acme/timeshare/", "acme/timeshare"),
            ("https://github.com/acme/timeshare.git", "acme/timeshare"),
            ("https://github.com/acme/timeshare.git/", "acme/timeshare"),
            ("acme/timeshare.git", "acme/timeshare"),
            ("", ""),
        ] {
            assert_eq!(github_repo(url), expected, "{url}");
        }
    }

    #[test]
    fn hook_and_lenient_deps_skip_another_schema_others_refuse() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        std::fs::create_dir_all(dir.path().join("instances"))?;
        std::fs::write(
            dir.path().join("instances/future.json"),
            r#"{"schema":2,"value":{}}"#,
        )?;
        let state_dir = dir.path().to_str().ok_or("the temp path is not UTF-8")?;
        let e = env(&[("TIMESHARE_STATE_DIR", state_dir)]);
        assert_eq!(deps(&e, CallerMode::Hook).store.instances(), Ok(vec![]));
        assert_eq!(
            deps_with(&e, CallerMode::Cli, SchemaPolicy::Skip)
                .store
                .instances(),
            Ok(vec![])
        );
        let refused = Err(timeshare_app::ports::store::StoreError::Schema { found: 2, ours: 1 });
        assert_eq!(deps(&e, CallerMode::Cli).store.instances(), refused);
        assert_eq!(deps(&e, CallerMode::Mcp).store.instances(), refused);
        Ok(())
    }

    #[test]
    fn dev_runs_live_in_the_state_dir_and_follow_the_schema_policy() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        let state_dir = dir.path().to_str().ok_or("the temp path is not UTF-8")?;
        let e = env(&[("TIMESHARE_STATE_DIR", state_dir)]);
        let run = timeshare_app::testing::dev_run("r1", "app-00000000", Timestamp(1));
        deps(&e, CallerMode::Cli).dev_runs.put(&run)?;
        assert!(
            dir.path()
                .join("projects/app-00000000/dev-runs/r1.json")
                .is_file()
        );
        let future = dir
            .path()
            .join("projects/app-00000000/dev-runs/future.json");
        std::fs::write(future, r#"{"schema":2,"value":{}}"#)?;

        let refused = Err(timeshare_app::ports::store::StoreError::Schema { found: 2, ours: 1 });
        assert_eq!(deps(&e, CallerMode::Cli).dev_runs.list_all(), refused);
        assert_eq!(deps(&e, CallerMode::Mcp).dev_runs.list_all(), refused);
        assert_eq!(
            deps(&e, CallerMode::Hook).dev_runs.list_all(),
            Ok(vec![run])
        );
        Ok(())
    }

    #[test]
    fn github_repo_placeholder_owner_is_not_configured() {
        for url in [
            "https://github.com/OWNER/timeshare",
            "https://github.com/OWNER/timeshare.git/",
            "OWNER/timeshare",
        ] {
            assert_eq!(github_repo(url), "", "{url}");
        }
        // Only an owner segment of exactly `OWNER` is the placeholder.
        assert_eq!(
            github_repo("https://github.com/owner/timeshare"),
            "owner/timeshare"
        );
        assert_eq!(
            github_repo("https://github.com/OWNERS/timeshare"),
            "OWNERS/timeshare"
        );
    }
}
