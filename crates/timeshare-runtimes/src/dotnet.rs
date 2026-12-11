//! The `dotnet` runtime: `dotnet watch` or `dotnet run` on a project.

use crate::util::{Entry, inputs_under, object_schema, strings};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::config::ServiceConfig;
use timeshare_app::runtime::{
    ChildStdin, GuardFacts, LaunchPlan, ReadyCheck, ReadySpec, RuntimeAdapter, RuntimeError,
    StopSignal,
};
use timeshare_domain::fingerprint::ReloadMode;
use timeshare_domain::guard::{GuardShape, LaunchSignature, TokenPattern};

/// Runs a .NET project with `dotnet watch` (default) or `dotnet run`.
pub(crate) struct DotnetRuntime;

const EXCLUDED_WORDS: [&str; 10] = [
    "test", "build", "publish", "pack", "clean", "restore", "format", "msbuild", "tool", "--list",
];

/// No build server outlives the instance's process group. The service `env`
/// overrides these.
const BUILD_SERVERS_OFF: [(&str, &str); 4] = [
    ("MSBUILDDISABLENODEREUSE", "1"),
    ("DOTNET_CLI_USE_MSBUILD_SERVER", "0"),
    ("UseSharedCompilation", "false"),
    ("UseRazorBuildServer", "false"),
];

/// The extension of a project file.
const PROJECT_EXTENSION: &str = "csproj";

struct Parsed {
    /// As written in the config; passed to `--project` unchanged.
    project: String,
    dir: PathBuf,
    csproj: Option<PathBuf>,
    watch: bool,
    launch_profile: Option<String>,
}

fn schema() -> Value {
    object_schema(
        &json!({
            "project": {"type": "string"},
            "watch": {"type": "boolean"},
            "launch_profile": {"type": "string"},
        }),
        &["project"],
    )
}

fn parse(svc: &ServiceConfig, root: &Path) -> Result<Parsed, RuntimeError> {
    let entry = Entry::new(svc, &schema())?;
    let project = entry.required_str("project")?;
    let resolved = entry.path(root, "project", project)?;
    let is_file = project
        .strip_suffix(PROJECT_EXTENSION)
        .is_some_and(|stem| stem.ends_with('.'));
    let (dir, csproj) = if is_file {
        let dir = resolved
            .parent()
            .map_or_else(|| root.to_path_buf(), Path::to_path_buf);
        (dir, Some(resolved))
    } else {
        (resolved, None)
    };
    Ok(Parsed {
        project: project.to_owned(),
        dir,
        csproj,
        watch: entry.boolean("watch")?.unwrap_or(true),
        launch_profile: entry.string("launch_profile")?.map(String::from),
    })
}

/// The name of the built assembly: the stem of the project file, or the name of the
/// project directory (a directory at the root of the repository has none that we can trust).
fn project_name(parsed: &Parsed, root: &Path) -> Option<String> {
    let path = match &parsed.csproj {
        Some(csproj) => csproj.file_stem(),
        None if parsed.dir == root => None,
        None => parsed.dir.file_name(),
    };
    path.and_then(|name| name.to_str()).map(str::to_owned)
}

impl RuntimeAdapter for DotnetRuntime {
    fn name(&self) -> &'static str {
        "dotnet"
    }

    fn entry_schema(&self) -> Value {
        schema()
    }

    fn plan(&self, svc: &ServiceConfig, root: &Path) -> Result<LaunchPlan, RuntimeError> {
        let parsed = parse(svc, root)?;
        let mut argv = strings(&["dotnet"]);
        if parsed.watch {
            // `--non-interactive`: with a terminal on stdin, never prompt for input.
            argv.extend(strings(&["watch", "--non-interactive", "--project"]));
            argv.push(parsed.project);
            argv.push("run".into());
        } else {
            argv.extend(strings(&["run", "--project"]));
            argv.push(parsed.project);
        }
        match parsed.launch_profile {
            Some(name) => argv.extend(["--launch-profile".to_owned(), name]),
            None => argv.push("--no-launch-profile".into()),
        }
        argv.extend(strings(&["--", "--urls", "{scheme}://localhost:{port}"]));
        let env = [
            ("DOTNET_SYSTEM_CONSOLE_ALLOW_ANSI_COLOR_REDIRECTION", "true"),
            ("DOTNET_WATCH_RESTART_ON_RUDE_EDIT", "true"),
            ("DOTNET_WATCH_SUPPRESS_LAUNCH_BROWSER", "true"),
        ]
        .into_iter()
        .chain(BUILD_SERVERS_OFF)
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        Ok(LaunchPlan {
            argv,
            cwd: root.to_path_buf(),
            env,
            reload: if parsed.watch {
                ReloadMode::Watch
            } else {
                ReloadMode::NoReload
            },
            ready: ReadySpec {
                check: ReadyCheck::Http {
                    path: "/".into(),
                    insecure_tls: false,
                },
                timeout: Duration::from_secs(120),
            },
            port_conflict_patterns: strings(&[
                "address already in use",
                "Failed to bind to address",
            ]),
            // On SIGTERM to the group, dotnet watch outlives its app (it waits for
            // a file change). `dotnet run` also stops cleanly on SIGINT (Ctrl+C).
            stop_signal: StopSignal::Int,
            // Since SDK 11, dotnet watch handles SIGINT only when stdin is a terminal.
            stdin: if parsed.watch {
                ChildStdin::Terminal
            } else {
                ChildStdin::Null
            },
        })
    }

    fn launch_signatures(
        &self,
        svc: &ServiceConfig,
        root: &Path,
        _: &GuardFacts,
    ) -> Vec<LaunchSignature> {
        let Ok(parsed) = parse(svc, root) else {
            return Vec::new();
        };
        let mut sigs: Vec<LaunchSignature> = ["watch", "run"]
            .into_iter()
            .map(|verb| LaunchSignature {
                prefix: vec![
                    TokenPattern::Exact("dotnet".into()),
                    TokenPattern::Exact(verb.into()),
                ],
                workdir: Some(parsed.dir.clone()),
                dir_flags: strings(&["--project", "-p"]),
                target_files: parsed.csproj.iter().cloned().collect(),
                target_extensions: strings(&[PROJECT_EXTENSION]),
                excluded_words: strings(&EXCLUDED_WORDS),
                no_arguments: false,
                shape: GuardShape::Direct,
            })
            .collect();
        sigs.extend(project_name(&parsed, root).map(|name| LaunchSignature {
            prefix: vec![
                TokenPattern::Exact("dotnet".into()),
                TokenPattern::Basename(format!("{name}.dll")),
            ],
            workdir: None,
            dir_flags: Vec::new(),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
            no_arguments: true,
            shape: GuardShape::Dll,
        }));
        sigs
    }

    fn default_inputs(&self, svc: &ServiceConfig, root: &Path) -> Vec<String> {
        parse(svc, root).map_or_default(|p| inputs_under(root, &p.dir, &["bin", "obj"]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{guarded, root, test_service};
    use std::collections::BTreeMap;
    use timeshare_app::config::ReadyOverride;
    use timeshare_domain::testing::{TestResult, expect_err};

    fn svc(entry: Value) -> ServiceConfig {
        test_service("dotnet", entry)
    }

    #[track_caller]
    fn plan(entry: Value) -> TestResult<LaunchPlan> {
        Ok(DotnetRuntime.plan(&svc(entry), root())?)
    }

    #[test]
    fn watch_argv_exact() -> TestResult {
        let plan = plan(json!({"project": "src/Api"}))?;
        assert_eq!(
            plan.argv,
            [
                "dotnet",
                "watch",
                "--non-interactive",
                "--project",
                "src/Api",
                "run",
                "--no-launch-profile",
                "--",
                "--urls",
                "{scheme}://localhost:{port}",
            ]
        );
        assert_eq!(plan.cwd, Path::new("/repo"));
        assert_eq!(plan.reload, ReloadMode::Watch);
        // dotnet watch stays after SIGTERM to the group (its app exits); SIGINT ends it.
        assert_eq!(plan.stop_signal, StopSignal::Int);
        // Since SDK 11, dotnet watch handles SIGINT only when stdin is a terminal.
        assert_eq!(plan.stdin, ChildStdin::Terminal);
        assert_eq!(
            plan.ready,
            ReadySpec {
                check: ReadyCheck::Http {
                    path: "/".into(),
                    insecure_tls: false,
                },
                timeout: Duration::from_secs(120),
            }
        );
        assert_eq!(
            plan.port_conflict_patterns,
            ["address already in use", "Failed to bind to address"]
        );
        Ok(())
    }

    #[test]
    fn launch_profile_replaces_no_launch_profile() -> TestResult {
        let plan = plan(json!({"project": "src/Api", "launch_profile": "https"}))?;
        assert_eq!(
            plan.argv,
            [
                "dotnet",
                "watch",
                "--non-interactive",
                "--project",
                "src/Api",
                "run",
                "--launch-profile",
                "https",
                "--",
                "--urls",
                "{scheme}://localhost:{port}",
            ]
        );
        Ok(())
    }

    #[test]
    fn no_watch_is_noreload() -> TestResult {
        let plan = plan(json!({"project": "src/Api", "watch": false}))?;
        assert_eq!(
            plan.argv,
            [
                "dotnet",
                "run",
                "--project",
                "src/Api",
                "--no-launch-profile",
                "--",
                "--urls",
                "{scheme}://localhost:{port}",
            ]
        );
        assert_eq!(plan.reload, ReloadMode::NoReload);
        assert_eq!(plan.stop_signal, StopSignal::Int);
        assert_eq!(plan.stdin, ChildStdin::Null);
        Ok(())
    }

    #[test]
    fn color_and_rude_edit_env() -> TestResult {
        let plan = plan(json!({"project": "src/Api"}))?;
        assert_eq!(
            plan.env,
            BTreeMap::from([
                (
                    "DOTNET_SYSTEM_CONSOLE_ALLOW_ANSI_COLOR_REDIRECTION".to_owned(),
                    "true".to_owned()
                ),
                (
                    "DOTNET_WATCH_RESTART_ON_RUDE_EDIT".to_owned(),
                    "true".to_owned()
                ),
                (
                    "DOTNET_WATCH_SUPPRESS_LAUNCH_BROWSER".to_owned(),
                    "true".to_owned()
                ),
                ("MSBUILDDISABLENODEREUSE".to_owned(), "1".to_owned()),
                ("DOTNET_CLI_USE_MSBUILD_SERVER".to_owned(), "0".to_owned()),
                ("UseSharedCompilation".to_owned(), "false".to_owned()),
                ("UseRazorBuildServer".to_owned(), "false".to_owned()),
            ])
        );
        Ok(())
    }

    #[test]
    fn adapter_ignores_service_args_env_and_ready() -> TestResult {
        let mut svc = svc(json!({"project": "src/Api"}));
        svc.args = vec!["--x".into()];
        svc.env.insert("A".into(), "b".into());
        svc.ready = Some(ReadyOverride {
            http: Some("/health".into()),
            timeout_s: Some(5),
            ..ReadyOverride::default()
        });
        let with = DotnetRuntime.plan(&svc, root())?;
        assert_eq!(with, plan(json!({"project": "src/Api"}))?);
        Ok(())
    }

    #[test]
    fn signatures_target_project() {
        let svc = svc(json!({"project": "src/Api/Api.csproj"}));
        let sigs = DotnetRuntime.launch_signatures(&svc, root(), &GuardFacts::default());
        let excluded: Vec<String> = [
            "test", "build", "publish", "pack", "clean", "restore", "format", "msbuild", "tool",
            "--list",
        ]
        .map(String::from)
        .into();
        let expected = |verb: &str| LaunchSignature {
            prefix: vec![
                TokenPattern::Exact("dotnet".into()),
                TokenPattern::Exact(verb.into()),
            ],
            workdir: Some(PathBuf::from("/repo/src/Api")),
            dir_flags: vec!["--project".into(), "-p".into()],
            target_files: vec![PathBuf::from("/repo/src/Api/Api.csproj")],
            target_extensions: vec!["csproj".into()],
            excluded_words: excluded.clone(),
            no_arguments: false,
            shape: GuardShape::Direct,
        };
        let dll = LaunchSignature {
            prefix: vec![
                TokenPattern::Exact("dotnet".into()),
                TokenPattern::Basename("Api.dll".into()),
            ],
            workdir: None,
            dir_flags: vec![],
            target_files: vec![],
            target_extensions: vec![],
            excluded_words: vec![],
            no_arguments: true,
            shape: GuardShape::Dll,
        };
        assert_eq!(sigs, vec![expected("watch"), expected("run"), dll]);

        let hit = |cmd: &str| guarded(&DotnetRuntime, &svc, root(), cmd);
        assert!(hit("dotnet watch --project src/Api/Api.csproj run"));
        assert!(hit("dotnet run --project src/Api"));
        assert!(hit("cd src/Api && dotnet watch"));
        assert!(!hit("dotnet watch --project src/Other run"));
        assert!(!hit("dotnet watch --project src/Api test"));
        assert!(!hit("dotnet run --project src/Api --list"));
        // `-p` is the deprecated short form of `--project` (NETSDK1174), still honoured by
        // `dotnet watch` on .NET 10. `-p:Name=Value` is an MSBuild property.
        assert!(hit("dotnet watch -p src/Api/Api.csproj run"));
        assert!(hit("dotnet run -p src/Api"));
        assert!(!hit("dotnet watch -p src/Other run"));
        assert!(hit(
            "cd src/Api && dotnet watch run -p:Configuration=Release"
        ));
    }

    #[test]
    fn built_dll_is_denied() {
        let api = svc(json!({"project": "src/backend/Rota.Api"}));
        let worker = svc(json!({"project": "src/backend/Rota.Worker/Rota.Worker.csproj"}));
        let hit = |svc: &ServiceConfig, cwd: &str, cmd: &str| {
            guarded(&DotnetRuntime, svc, Path::new(cwd), cmd)
        };
        assert!(hit(
            &worker,
            "/repo/artifacts/bin",
            "dotnet Rota.Worker.dll"
        ));
        assert!(hit(&worker, "/tmp", "dotnet Rota.Worker.dll"));
        assert!(hit(
            &api,
            "/repo",
            "dotnet artifacts/bin/Rota.Api/release/Rota.Api.dll"
        ));
        assert!(hit(
            &api,
            "/",
            "nohup dotnet /abs/Rota.Api.dll --urls http://127.0.0.1:5391"
        ));
        assert!(hit(&api, "/repo", "./with-db.sh dotnet Rota.Api.dll"));
    }

    #[test]
    fn dll_signature_has_the_dll_shape_and_no_directory() {
        let api = svc(json!({"project": "src/backend/Rota.Api"}));
        let sigs = DotnetRuntime.launch_signatures(&api, root(), &GuardFacts::default());
        assert_eq!(
            sigs.last(),
            Some(&LaunchSignature {
                prefix: vec![
                    TokenPattern::Exact("dotnet".into()),
                    TokenPattern::Basename("Rota.Api.dll".into()),
                ],
                workdir: None,
                dir_flags: vec![],
                target_files: vec![],
                target_extensions: vec![],
                excluded_words: vec![],
                no_arguments: true,
                shape: GuardShape::Dll,
            })
        );
    }

    #[test]
    fn dll_with_a_subcommand_is_allowed() {
        let api = svc(json!({"project": "src/backend/Rota.Api"}));
        let hit = |cmd: &str| guarded(&DotnetRuntime, &api, root(), cmd);
        assert!(!hit("dotnet Rota.Api.dll migrate-database"));
        assert!(!hit("dotnet Rota.Api.dll -- migrate"));
        assert!(!hit("command -v dotnet Rota.Api.dll"));
        assert!(!hit("dotnet /abs/Rota.Api.dll seed --urls http://x:1"));
        assert!(hit("dotnet Rota.Api.dll --urls http://127.0.0.1:5391"));
    }

    #[test]
    fn another_dll_is_allowed() {
        let api = svc(json!({"project": "src/backend/Rota.Api"}));
        let hit = |cmd: &str| guarded(&DotnetRuntime, &api, root(), cmd);
        assert!(!hit("dotnet Other.dll"));
        assert!(!hit("dotnet /abs/Rota.Api.Tests.dll"));
        assert!(!hit("dotnet Rota.Api.dll.bak"));
        assert!(!hit("dotnet Rota.Api"));
        assert!(!hit("cat Rota.Api.dll"));
        assert!(!hit("echo dotnet Rota.Api.dll"));
        assert!(!hit("dotnet build Rota.Api.dll"));
    }

    #[test]
    fn a_project_at_the_root_has_no_dll_signature_without_a_csproj_name() {
        let at_root = svc(json!({"project": "."}));
        let sigs = DotnetRuntime.launch_signatures(&at_root, root(), &GuardFacts::default());
        assert_eq!(sigs.len(), 2);
        assert!(sigs.iter().all(|sig| sig.shape == GuardShape::Direct));
    }

    #[test]
    fn csproj_path_project_resolves_dir() {
        let csproj = svc(json!({"project": "./src/Api/Api.csproj"}));
        assert_eq!(
            DotnetRuntime.default_inputs(&csproj, root()),
            ["src/Api/**", "!src/Api/**/bin/**", "!src/Api/**/obj/**"]
        );
        let sigs = DotnetRuntime.launch_signatures(&csproj, root(), &GuardFacts::default());
        assert_eq!(sigs[0].workdir, Some(PathBuf::from("/repo/src/Api")));

        let dir = svc(json!({"project": "src/Api"}));
        let sigs = DotnetRuntime.launch_signatures(&dir, root(), &GuardFacts::default());
        assert_eq!(sigs[0].workdir, Some(PathBuf::from("/repo/src/Api")));
        assert_eq!(sigs[0].target_files, Vec::<PathBuf>::new());

        let bare = svc(json!({"project": "Api.csproj"}));
        let sigs = DotnetRuntime.launch_signatures(&bare, root(), &GuardFacts::default());
        assert_eq!(sigs[0].workdir, Some(PathBuf::from("/repo")));
        assert_eq!(
            DotnetRuntime.default_inputs(&bare, root()),
            ["**", "!**/bin/**", "!**/obj/**"]
        );
    }

    #[test]
    fn project_outside_the_repository_is_refused() -> TestResult {
        for project in ["../Api", "../Api/Api.csproj", "/srv/Api", "src/../.."] {
            let svc = svc(json!({"project": project}));
            assert_eq!(
                expect_err(DotnetRuntime.plan(&svc, root()))?.to_string(),
                "services.api: key 'project' must stay inside the repository",
                "{project}"
            );
            assert!(
                DotnetRuntime.default_inputs(&svc, root()).is_empty(),
                "{project}"
            );
            assert!(
                DotnetRuntime
                    .launch_signatures(&svc, root(), &GuardFacts::default())
                    .is_empty(),
                "{project}"
            );
        }
        let inside = svc(json!({"project": "/repo/src/Api"}));
        assert!(DotnetRuntime.plan(&inside, root()).is_ok());
        assert_eq!(
            DotnetRuntime.default_inputs(&inside, root()),
            ["src/Api/**", "!src/Api/**/bin/**", "!src/Api/**/obj/**"]
        );
        Ok(())
    }

    #[test]
    fn dir_project_guards_csproj_inside() {
        let svc = svc(json!({"project": "src/Api"}));
        let hit = |cmd: &str| guarded(&DotnetRuntime, &svc, root(), cmd);
        assert!(hit("dotnet watch --project src/Api/Api.csproj run"));
        assert!(!hit("dotnet watch --project src/Other/Other.csproj run"));
    }

    #[test]
    fn dotnet_requires_project_and_rejects_unknown_keys() -> TestResult {
        let missing = expect_err(DotnetRuntime.plan(&svc(json!({})), root()))?;
        assert_eq!(missing.to_string(), "services.api: missing key 'project'");
        let unknown =
            expect_err(DotnetRuntime.plan(&svc(json!({"project": "a", "x": 1})), root()))?;
        assert_eq!(
            unknown.to_string(),
            "services.api: unknown key 'x' (valid keys: launch_profile, project, watch)"
        );
        let typed =
            expect_err(DotnetRuntime.plan(&svc(json!({"project": "a", "watch": "yes"})), root()))?;
        assert_eq!(
            typed.to_string(),
            "services.api: key 'watch' must be a boolean"
        );
        Ok(())
    }

    #[test]
    fn entry_schema_lists_required_keys() -> TestResult {
        let schema = DotnetRuntime.entry_schema();
        assert_eq!(schema["required"], json!(["project"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        let keys: Vec<_> = schema["properties"]
            .as_object()
            .ok_or("schema has no properties object")?
            .keys()
            .collect();
        assert_eq!(keys, ["launch_profile", "project", "watch"]);
        Ok(())
    }
}
