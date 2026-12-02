//! The `npm` runtime: a package script run with npm, pnpm or yarn.

use crate::util::{Entry, inputs_under, object_schema, strings};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::config::ServiceConfig;
use timeshare_app::runtime::{
    ChildStdin, LaunchPlan, ReadyCheck, ReadySpec, RuntimeAdapter, RuntimeError, StopSignal,
};
use timeshare_domain::fingerprint::ReloadMode;
use timeshare_domain::guard::{GuardShape, LaunchSignature, TokenPattern};

/// Runs a package script with `npm`, `pnpm` or `yarn`.
pub(crate) struct NpmRuntime;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackageManager {
    Npm,
    Pnpm,
    Yarn,
}

impl PackageManager {
    const ALL: [Self; 3] = [Self::Npm, Self::Pnpm, Self::Yarn];

    fn name(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
        }
    }

    fn names() -> Vec<&'static str> {
        Self::ALL.map(Self::name).to_vec()
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pm| pm.name() == name)
    }

    /// npm needs `--` before any flag so that appended args reach the script.
    fn needs_separator(self) -> bool {
        self == Self::Npm
    }

    /// pnpm and yarn run a package script without `run`: `pnpm dev`.
    fn runs_script_without_run(self) -> bool {
        self != Self::Npm
    }
}

/// How the allocated port reaches the script.
enum PortDelivery {
    Arg(String),
    Env(String),
}

struct Parsed {
    dir: PathBuf,
    script: String,
    package_manager: PackageManager,
    port: PortDelivery,
}

fn schema() -> Value {
    let mut schema = object_schema(
        &json!({
            "dir": {"type": "string"},
            "script": {"type": "string"},
            "package_manager": {"enum": PackageManager::names()},
            "port_arg": {"type": "string"},
            "port_env": {"type": "string"},
        }),
        &["dir"],
    );
    if let Some(object) = schema.as_object_mut() {
        object.insert("not".into(), json!({"required": ["port_arg", "port_env"]}));
    }
    schema
}

fn parse(svc: &ServiceConfig, root: &Path) -> Result<Parsed, RuntimeError> {
    let entry = Entry::new(svc, &schema())?;
    let package_manager = match entry.string("package_manager")? {
        None => PackageManager::Npm,
        Some(name) => PackageManager::parse(name).ok_or_else(|| {
            entry.error(
                Some("package_manager"),
                &format!(
                    "key 'package_manager' must be one of {}",
                    PackageManager::names().join(", ")
                ),
            )
        })?,
    };
    let port = match (entry.string("port_arg")?, entry.string("port_env")?) {
        (Some(_), Some(_)) => {
            return Err(entry.error(
                Some("port_arg"),
                "keys 'port_arg' and 'port_env' are mutually exclusive",
            ));
        }
        (Some(arg), None) => PortDelivery::Arg(arg.into()),
        (None, Some(name)) => PortDelivery::Env(name.into()),
        (None, None) => PortDelivery::Env("PORT".into()),
    };
    Ok(Parsed {
        dir: entry.path(root, "dir", entry.required_str("dir")?)?,
        script: entry.string("script")?.unwrap_or("dev").into(),
        package_manager,
        port,
    })
}

impl RuntimeAdapter for NpmRuntime {
    fn name(&self) -> &'static str {
        "npm"
    }

    fn entry_schema(&self) -> Value {
        schema()
    }

    fn plan(&self, svc: &ServiceConfig, root: &Path) -> Result<LaunchPlan, RuntimeError> {
        let parsed = parse(svc, root)?;
        let mut argv = vec![
            parsed.package_manager.name().to_owned(),
            "run".to_owned(),
            parsed.script,
        ];
        let mut env = BTreeMap::from([("FORCE_COLOR".to_owned(), "1".to_owned())]);
        if parsed.package_manager.needs_separator() {
            argv.push("--".into());
        }
        match parsed.port {
            PortDelivery::Arg(flag) => argv.extend([flag, "{port}".into()]),
            PortDelivery::Env(name) => {
                env.insert(name, "{port}".into());
            }
        }
        Ok(LaunchPlan {
            argv,
            cwd: parsed.dir,
            env,
            reload: ReloadMode::Watch,
            ready: ReadySpec {
                check: ReadyCheck::Http {
                    path: "/".into(),
                    insecure_tls: false,
                },
                timeout: Duration::from_secs(60),
            },
            port_conflict_patterns: strings(&["EADDRINUSE", r"Port \d+ is already in use"]),
            stop_signal: StopSignal::Term,
            stdin: ChildStdin::Null,
        })
    }

    fn launch_signatures(&self, svc: &ServiceConfig, root: &Path) -> Vec<LaunchSignature> {
        let Ok(parsed) = parse(svc, root) else {
            return Vec::new();
        };
        let managers = || TokenPattern::AnyOf(strings(&PackageManager::names()));
        let signature = |prefix| LaunchSignature {
            prefix,
            workdir: Some(parsed.dir.clone()),
            dir_flags: strings(&["--prefix", "-C", "--cwd", "--dir"]),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
            shape: GuardShape::Direct,
        };
        let mut sigs = vec![signature(vec![
            managers(),
            TokenPattern::AnyOf(strings(&["run", "run-script"])),
            TokenPattern::Exact(parsed.script.clone()),
        ])];
        if parsed.script == "start" {
            sigs.push(signature(vec![
                managers(),
                TokenPattern::Exact("start".into()),
            ]));
        } else if parsed.package_manager.runs_script_without_run() {
            sigs.push(signature(vec![
                TokenPattern::Exact(parsed.package_manager.name().into()),
                TokenPattern::Exact(parsed.script.clone()),
            ]));
        }
        sigs
    }

    fn default_inputs(&self, svc: &ServiceConfig, root: &Path) -> Vec<String> {
        parse(svc, root).map_or_default(|p| inputs_under(root, &p.dir, &["node_modules", "dist"]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{guarded, root, test_service};
    use timeshare_app::config::ReadyOverride;
    use timeshare_domain::ids::ServiceName;
    use timeshare_domain::testing::{TestResult, expect_err};

    fn svc(entry: Value) -> ServiceConfig {
        test_service("npm", entry)
    }

    #[track_caller]
    fn plan(entry: Value) -> TestResult<LaunchPlan> {
        Ok(NpmRuntime.plan(&svc(entry), root())?)
    }

    #[track_caller]
    fn invalid(entry: Value) -> TestResult<String> {
        Ok(expect_err(NpmRuntime.plan(&svc(entry), root()))?.to_string())
    }

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn npm_argv_with_port_arg() -> TestResult {
        let plan = plan(json!({"dir": "web", "port_arg": "--port"}))?;
        assert_eq!(plan.argv, ["npm", "run", "dev", "--", "--port", "{port}"]);
        assert_eq!(plan.cwd, Path::new("/repo/web"));
        assert_eq!(plan.reload, ReloadMode::Watch);
        assert_eq!(
            plan.ready,
            ReadySpec {
                check: ReadyCheck::Http {
                    path: "/".into(),
                    insecure_tls: false,
                },
                timeout: Duration::from_secs(60),
            }
        );
        assert_eq!(
            plan.port_conflict_patterns,
            ["EADDRINUSE", r"Port \d+ is already in use"]
        );
        Ok(())
    }

    #[test]
    fn pnpm_argv_without_double_dash() -> TestResult {
        let plan = plan(json!({
            "dir": "web",
            "package_manager": "pnpm",
            "script": "serve",
            "port_arg": "--port",
        }))?;
        assert_eq!(plan.argv, ["pnpm", "run", "serve", "--port", "{port}"]);
        let yarn = self::plan(json!({
            "dir": "web",
            "package_manager": "yarn",
            "port_arg": "-p",
        }))?;
        assert_eq!(yarn.argv, ["yarn", "run", "dev", "-p", "{port}"]);
        Ok(())
    }

    #[test]
    fn port_env_default_is_port() -> TestResult {
        let plan = plan(json!({"dir": "web"}))?;
        assert_eq!(plan.env, env(&[("FORCE_COLOR", "1"), ("PORT", "{port}")]));
        let custom = self::plan(json!({"dir": "web", "port_env": "VITE_PORT"}))?;
        assert_eq!(
            custom.env,
            env(&[("FORCE_COLOR", "1"), ("VITE_PORT", "{port}")])
        );
        Ok(())
    }

    #[test]
    fn npm_port_env_keeps_double_dash() -> TestResult {
        assert_eq!(
            plan(json!({"dir": "web"}))?.argv,
            ["npm", "run", "dev", "--"]
        );
        let pnpm = plan(json!({"dir": "web", "package_manager": "pnpm"}))?;
        assert_eq!(pnpm.argv, ["pnpm", "run", "dev"]);
        Ok(())
    }

    #[test]
    fn port_arg_and_env_conflict_errors() -> TestResult {
        assert_eq!(
            invalid(json!({"dir": "web", "port_arg": "--port", "port_env": "PORT"}))?,
            "services.api: keys 'port_arg' and 'port_env' are mutually exclusive"
        );
        Ok(())
    }

    #[test]
    fn force_color_env() -> TestResult {
        let plan = plan(json!({"dir": "web", "port_arg": "--port"}))?;
        assert_eq!(plan.env, env(&[("FORCE_COLOR", "1")]));
        Ok(())
    }

    #[test]
    fn adapter_ignores_service_args_env_and_ready() -> TestResult {
        let mut svc = svc(json!({"dir": "web"}));
        svc.args = vec!["--x".into()];
        svc.env.insert("A".into(), "b".into());
        svc.ready = Some(ReadyOverride {
            http: Some("/health".into()),
            timeout_s: Some(5),
            ..ReadyOverride::default()
        });
        let with = NpmRuntime.plan(&svc, root())?;
        assert_eq!(with, plan(json!({"dir": "web"}))?);
        Ok(())
    }

    #[test]
    fn rejects_bad_entries() -> TestResult {
        assert_eq!(invalid(json!({}))?, "services.api: missing key 'dir'");
        assert_eq!(
            invalid(json!({"dir": "w", "x": 1}))?,
            "services.api: unknown key 'x' (valid keys: dir, package_manager, port_arg, port_env, script)"
        );
        assert_eq!(
            invalid(json!({"dir": "w", "package_manager": "bun"}))?,
            "services.api: key 'package_manager' must be one of npm, pnpm, yarn"
        );
        assert_eq!(
            invalid(json!({"dir": 3}))?,
            "services.api: key 'dir' must be a string"
        );
        Ok(())
    }

    #[test]
    fn signatures_cover_prefix_flags() {
        let svc = svc(json!({"dir": "web", "script": "dev"}));
        let sigs = NpmRuntime.launch_signatures(&svc, root());
        let pms = || TokenPattern::AnyOf(vec!["npm".into(), "pnpm".into(), "yarn".into()]);
        assert_eq!(
            sigs,
            vec![LaunchSignature {
                prefix: vec![
                    pms(),
                    TokenPattern::AnyOf(vec!["run".into(), "run-script".into()]),
                    TokenPattern::Exact("dev".into()),
                ],
                workdir: Some(PathBuf::from("/repo/web")),
                dir_flags: ["--prefix", "-C", "--cwd", "--dir"]
                    .map(String::from)
                    .into(),
                target_files: vec![],
                target_extensions: vec![],
                excluded_words: vec![],
                shape: GuardShape::Direct,
            }]
        );

        let guard = |svc: &ServiceConfig, cmd: &str| guarded(&NpmRuntime, svc, root(), cmd);
        assert!(guard(&svc, "npm run dev --prefix web"));
        assert!(guard(&svc, "pnpm -C web run dev"));
        assert!(guard(&svc, "cd web && yarn run dev"));
        assert!(!guard(&svc, "npm run dev"));
        assert!(!guard(&svc, "npm run build --prefix web"));
        assert!(guard(&svc, "bash -o pipefail -c 'cd web && npm run dev'"));
        assert!(guard(&svc, "bash --rcfile f -c 'npm --prefix web run dev'"));
        assert!(guard(&svc, "env -C web npm run dev"));
        assert!(guard(&svc, "env --chdir=web pnpm run dev"));
        assert!(!guard(&svc, "bash -o pipefail -c 'npm run dev'"));
        assert!(!guard(
            &svc,
            "bash -o pipefail -c 'cd web && npm run build'"
        ));
        assert!(!guard(&svc, "env -C other npm run dev"));
    }

    #[test]
    fn dir_outside_the_repository_is_refused() -> TestResult {
        for dir in ["../web", "..", "/srv/web", "web/../../x"] {
            let svc = svc(json!({"dir": dir}));
            assert_eq!(
                expect_err(NpmRuntime.plan(&svc, root()))?,
                RuntimeError::Invalid {
                    service: ServiceName("api".into()),
                    key: Some("dir".into()),
                    message: "key 'dir' must stay inside the repository".into(),
                },
                "{dir}"
            );
            assert!(NpmRuntime.default_inputs(&svc, root()).is_empty(), "{dir}");
            assert!(
                NpmRuntime.launch_signatures(&svc, root()).is_empty(),
                "{dir}"
            );
        }
        let inside = svc(json!({"dir": "/repo/web/../app"}));
        assert_eq!(
            NpmRuntime.plan(&inside, root())?.cwd,
            Path::new("/repo/app")
        );
        Ok(())
    }

    #[test]
    fn entry_schema_refuses_port_arg_together_with_port_env() {
        assert_eq!(
            NpmRuntime.entry_schema()["not"],
            json!({"required": ["port_arg", "port_env"]})
        );
    }

    #[test]
    fn pnpm_and_yarn_script_shorthand_is_guarded() {
        let guard = |entry: Value, cwd: &str, cmd: &str| {
            guarded(&NpmRuntime, &svc(entry), Path::new(cwd), cmd)
        };
        let pnpm = json!({"dir": "web", "package_manager": "pnpm"});
        assert!(guard(pnpm.clone(), "/repo/web", "pnpm dev"));
        assert!(!guard(pnpm.clone(), "/repo/web", "pnpm install"));
        assert!(!guard(pnpm.clone(), "/repo", "pnpm dev"));
        assert!(guard(pnpm, "/repo", "pnpm -C web dev"));
        let yarn = json!({"dir": "web", "package_manager": "yarn", "script": "serve"});
        assert!(guard(yarn, "/repo/web", "yarn serve"));
        let npm = json!({"dir": "web"});
        assert!(!guard(npm, "/repo/web", "npm dev"));
    }

    #[test]
    fn start_script_also_matches_npm_start() {
        let svc = svc(json!({"dir": "web", "script": "start"}));
        let sigs = NpmRuntime.launch_signatures(&svc, root());
        assert_eq!(sigs.len(), 2);
        assert_eq!(
            sigs[1].prefix,
            vec![
                TokenPattern::AnyOf(vec!["npm".into(), "pnpm".into(), "yarn".into()]),
                TokenPattern::Exact("start".into()),
            ]
        );
        assert_eq!(sigs[1].workdir, Some(PathBuf::from("/repo/web")));
    }

    #[test]
    fn default_inputs_are_relative() {
        let svc = svc(json!({"dir": "./apps/web"}));
        assert_eq!(
            NpmRuntime.default_inputs(&svc, root()),
            [
                "apps/web/**",
                "!apps/web/**/node_modules/**",
                "!apps/web/**/dist/**"
            ]
        );
    }

    #[test]
    fn entry_schema_lists_required_keys() -> TestResult {
        let schema = NpmRuntime.entry_schema();
        assert_eq!(schema["required"], json!(["dir"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        let keys: Vec<_> = schema["properties"]
            .as_object()
            .ok_or("schema has no properties object")?
            .keys()
            .collect();
        assert_eq!(
            keys,
            ["dir", "package_manager", "port_arg", "port_env", "script"]
        );
        Ok(())
    }
}
