//! The `npm` runtime: a package script run with npm, pnpm or yarn.

use crate::util::{Entry, inputs_under, object_schema, strings};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::config::ServiceConfig;
use timeshare_app::runtime::{
    ChildStdin, GuardFacts, LaunchPlan, ReadyCheck, ReadySpec, RuntimeAdapter, RuntimeError,
    ScriptSource, StopSignal,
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

/// Words that are never the dev binary of a project: runners, shells, common commands and
/// the tools that run another command (`cross-env A=1 vite`).
const NOT_A_PROJECT_BINARY: [&str; 27] = [
    "node",
    "npm",
    "pnpm",
    "yarn",
    "npx",
    "pnpx",
    "bun",
    "bunx",
    "deno",
    "sh",
    "bash",
    "zsh",
    "dash",
    "env",
    "echo",
    "cd",
    "exit",
    "exec",
    "rm",
    "git",
    "cross-env",
    "dotenv",
    "env-cmd",
    "concurrently",
    "run-p",
    "run-s",
    "npm-run-all",
];

/// The characters of a shell operator, a substitution or a line break.
const SHELL_SYNTAX: [char; 9] = ['&', '|', ';', '<', '>', '(', ')', '`', '\n'];

/// The subcommands that are not the launch of a dev server.
const NOT_A_LAUNCH_WORD: [&str; 3] = ["build", "preview", "optimize"];

/// The command that a script body runs, as far as the guard can match it.
#[derive(Debug, PartialEq, Eq)]
struct ScriptCommand<'a> {
    binary: &'a str,
    /// The word after the binary, when it is a plain subcommand (`next dev`, `ng serve`).
    subcommand: Option<&'a str>,
}

/// The command of a script body. The body is one plain command: no shell operator, a bare
/// first word that is not a runner. Nothing when a signature could deny more than the launch:
/// a watch flag (the command must carry it too), a second word that is a variable, `--`
/// or a file, or a word that is a one-shot subcommand (`build`).
/// `vite --port 5173` gives `vite`; `next dev` gives `next` and `dev`.
fn script_command(body: &str) -> Option<ScriptCommand<'_>> {
    if body.contains(SHELL_SYNTAX) || body.contains('\r') {
        return None;
    }
    let mut words = body.split_whitespace();
    let binary = words.next()?;
    let plain = binary.starts_with(|c: char| c.is_ascii_alphanumeric())
        && binary
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain || NOT_A_PROJECT_BINARY.contains(&binary) {
        return None;
    }
    let rest: Vec<&str> = words.collect();
    if rest.iter().any(|word| is_watch_flag(word)) {
        return None;
    }
    let subcommand = match rest.first() {
        None => None,
        Some(&"--") => return None,
        Some(word) if word.contains('=') => return None,
        Some(word) if word.starts_with('-') => None,
        Some(word) if is_subcommand(word) && !NOT_A_LAUNCH_WORD.contains(word) => Some(*word),
        Some(_) => return None,
    };
    Some(ScriptCommand { binary, subcommand })
}

fn is_watch_flag(word: &str) -> bool {
    word == "-w" || word == "--watch" || word.starts_with("--watch=")
}

fn is_subcommand(word: &str) -> bool {
    !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The ways to run `command` by name in `dir`: the binary, then its subcommand.
fn binary_signatures(command: &ScriptCommand<'_>, dir: &Path) -> Vec<LaunchSignature> {
    let exact = |word: &str| TokenPattern::Exact(word.into());
    let binary = command.binary;
    let prefixes = [
        vec![TokenPattern::NodeBin(binary.into())],
        vec![exact("npx"), exact(binary)],
        vec![exact("pnpm"), exact("exec"), exact(binary)],
        vec![exact("yarn"), exact(binary)],
        vec![exact("bunx"), exact(binary)],
    ]
    .map(|mut prefix| {
        prefix.extend(command.subcommand.map(exact));
        prefix
    });
    prefixes
        .into_iter()
        .map(|prefix| LaunchSignature {
            prefix,
            workdir: Some(dir.to_path_buf()),
            dir_flags: strings(&["--prefix", "-C", "--cwd", "--dir"]),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: strings(&[
                "build",
                "preview",
                "optimize",
                "--help",
                "--version",
                "-h",
                "-v",
                "run",
                "--run",
            ]),
            no_arguments: false,
            shape: GuardShape::Binary,
        })
        .collect()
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

    fn launch_signatures(
        &self,
        svc: &ServiceConfig,
        root: &Path,
        facts: &GuardFacts,
    ) -> Vec<LaunchSignature> {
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
            no_arguments: false,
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
        if let Some(command) = facts.script_body.as_deref().and_then(script_command) {
            sigs.extend(binary_signatures(&command, &parsed.dir));
        }
        sigs
    }

    fn script_source(&self, svc: &ServiceConfig, root: &Path) -> Option<ScriptSource> {
        let parsed = parse(svc, root).ok()?;
        Some(ScriptSource {
            file: parsed.dir.join("package.json"),
            script: parsed.script,
        })
    }

    fn default_inputs(&self, svc: &ServiceConfig, root: &Path) -> Vec<String> {
        parse(svc, root).map_or_default(|p| inputs_under(root, &p.dir, &["node_modules", "dist"]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{guarded, guarded_with, root, test_service};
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
        let sigs = NpmRuntime.launch_signatures(&svc, root(), &GuardFacts::default());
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
                no_arguments: false,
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

    fn body(text: &str) -> GuardFacts {
        GuardFacts {
            script_body: Some(text.into()),
        }
    }

    fn denied_in(facts: &GuardFacts, cwd: &str, cmd: &str) -> bool {
        guarded_with(
            &NpmRuntime,
            &svc(json!({"dir": "web"})),
            facts,
            Path::new(cwd),
            cmd,
        )
    }

    fn binary_sigs(facts: &GuardFacts) -> Vec<LaunchSignature> {
        NpmRuntime
            .launch_signatures(&svc(json!({"dir": "web"})), root(), facts)
            .into_iter()
            .filter(|sig| sig.shape == GuardShape::Binary)
            .collect()
    }

    #[test]
    fn the_binary_of_the_script_is_denied_in_the_service_dir() {
        let facts = body("vite");
        for cmd in [
            "npx vite --port 5299",
            "vite",
            "pnpm exec vite",
            "yarn vite",
            "bunx vite --host",
            "node_modules/.bin/vite --host 127.0.0.1",
            "nohup npx vite &",
        ] {
            assert!(denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
        assert!(denied_in(&facts, "/repo", "npx vite --prefix web"));
        assert!(denied_in(&facts, "/repo", "cd web && npx vite"));
    }

    #[test]
    fn the_binary_of_the_script_that_does_not_launch_is_allowed() {
        let facts = body("vite");
        for cmd in [
            "vite build",
            "npx vite preview --outDir x",
            "npx vite --help",
            "npx vite --version",
            "vite -v",
            "pnpm exec vite optimize",
            "npx vitest",
            "echo vite",
            "grep vite package.json",
            "./scripts/vitest",
        ] {
            assert!(!denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
    }

    #[test]
    fn a_one_shot_run_of_the_binary_of_the_script_is_allowed() {
        let facts = body("vitest");
        for cmd in [
            "npx vitest run",
            "npx vitest run src/a.test.ts",
            "npx vitest --run",
            "vitest run",
            "node_modules/.bin/vitest --run",
        ] {
            assert!(!denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
        for cmd in ["npx vitest", "npx vitest --ui", "vitest --watch"] {
            assert!(denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
    }

    #[test]
    fn the_binary_of_the_script_in_another_directory_is_allowed() {
        let facts = body("vite");
        for cwd in ["/repo", "/repo/api", "/repo/web/src", "/tmp"] {
            for cmd in ["npx vite --port 5299", "vite", "node_modules/.bin/vite"] {
                assert!(!denied_in(&facts, cwd, cmd), "{cmd} in {cwd}");
            }
        }
    }

    #[test]
    fn the_binary_is_the_first_word_of_the_script() {
        let sigs = binary_sigs(&body("vite --port 5173 --strictPort"));
        let prefixes: Vec<_> = sigs.iter().map(|sig| sig.prefix.clone()).collect();
        let exact = |word: &str| TokenPattern::Exact(word.into());
        assert_eq!(
            prefixes,
            vec![
                vec![TokenPattern::NodeBin("vite".into())],
                vec![exact("npx"), exact("vite")],
                vec![exact("pnpm"), exact("exec"), exact("vite")],
                vec![exact("yarn"), exact("vite")],
                vec![exact("bunx"), exact("vite")],
            ]
        );
        for sig in &sigs {
            assert_eq!(sig.workdir, Some(PathBuf::from("/repo/web")));
            assert_eq!(
                sig.dir_flags,
                ["--prefix", "-C", "--cwd", "--dir"].map(String::from)
            );
            assert_eq!(
                sig.excluded_words,
                [
                    "build",
                    "preview",
                    "optimize",
                    "--help",
                    "--version",
                    "-h",
                    "-v",
                    "run",
                    "--run"
                ]
                .map(String::from)
            );
            assert!(!sig.no_arguments);
        }
    }

    #[test]
    fn a_script_without_a_plain_binary_has_no_binary_signature() {
        for text in [
            "node server.js",
            "a && b",
            "vite && vite preview",
            "vite | tee log",
            "vite; echo done",
            "vite > out.log",
            "vite &",
            "(vite)",
            "vite $(cat port)",
            "vite `cat port`",
            "NODE_ENV=x vite",
            "./node_modules/.bin/vite",
            "../bin/vite",
            "npm run other",
            "pnpm dev",
            "yarn start",
            "npx vite",
            "bun run dev",
            "bash dev.sh",
            "echo hi",
            "",
            "   ",
            "\"vite\" --port 1",
            "vite\nvite",
        ] {
            assert_eq!(binary_sigs(&body(text)), vec![], "{text:?}");
        }
        assert_eq!(binary_sigs(&GuardFacts::default()), vec![]);
    }

    #[test]
    fn a_script_binary_that_follows_other_words_is_not_confused() {
        // The scripts differ in everything but the first word: the same signatures.
        let plain = binary_sigs(&body("vite"));
        assert_eq!(binary_sigs(&body("vite --port 5173")), plain);
        assert_eq!(binary_sigs(&body("  vite  --host ")), plain);
        assert_eq!(plain.len(), 5);
    }

    #[test]
    fn a_one_shot_use_of_the_script_binary_is_allowed() {
        for (script, cmd) in [
            ("ng serve", "npx ng generate component x"),
            ("ng serve", "npx ng test"),
            ("ng serve", "ng build"),
            ("nx serve app", "npx nx test app"),
            ("tsx watch src/index.ts", "npx tsx scripts/seed.ts"),
            ("tsx watch src/index.ts", "tsx scripts/seed.ts"),
            ("webpack serve", "npx webpack --mode production"),
            ("tsc -w", "npx tsc --noEmit"),
            ("tsc --watch", "tsc --noEmit"),
            ("next dev", "npx next lint"),
            ("next dev", "npx next info"),
            ("next dev", "pnpm exec next lint"),
            ("next dev", "yarn next info"),
            ("next dev", "node_modules/.bin/next lint"),
            ("turbo dev", "npx turbo lint"),
            (
                "cross-env NODE_ENV=development vite",
                "npx cross-env NODE_ENV=test jest",
            ),
            ("cross-env NODE_ENV=development vite", "cross-env A=1 vite"),
            ("dotenv -e .env -- vite", "dotenv -e .env.test -- jest"),
            ("dotenv -e .env -- vite", "npx dotenv -e .env -- vite"),
            ("concurrently \"a\" \"b\"", "npx concurrently a b"),
            ("run-p a b", "npx run-p test"),
            ("npm-run-all --parallel a b", "npx npm-run-all test"),
        ] {
            let facts = body(script);
            assert!(!denied_in(&facts, "/repo/web", cmd), "{script:?}: {cmd}");
        }
    }

    #[test]
    fn the_launch_of_a_script_with_a_subcommand_is_denied() {
        for (script, cmd) in [
            ("next dev", "npx next dev"),
            ("next dev", "next dev --port 1"),
            ("next dev", "npx --yes next dev --port 1"),
            ("next dev", "pnpm exec next dev"),
            ("next dev", "yarn next dev"),
            ("next dev", "bunx next dev"),
            ("next dev", "node_modules/.bin/next dev"),
            ("ng serve", "ng serve"),
            ("ng serve --open", "npx ng serve --port 4300"),
            ("tsx watch src/index.ts", "npx tsx watch src/index.ts"),
            ("nx serve app", "npx nx serve app --port 1"),
            ("webpack serve --mode development", "npx webpack serve"),
            ("vite --port 5173 --strictPort", "npx vite --port 5299"),
            ("vite", "npx vite --port 5299"),
        ] {
            let facts = body(script);
            assert!(denied_in(&facts, "/repo/web", cmd), "{script:?}: {cmd}");
            assert!(
                !denied_in(&facts, "/repo", cmd),
                "{script:?}: {cmd} in /repo"
            );
        }
    }

    #[test]
    fn a_script_binary_signature_ends_in_the_subcommand_of_the_script() {
        for sig in binary_sigs(&body("next dev --port 3000")) {
            assert_eq!(
                sig.prefix.last(),
                Some(&TokenPattern::Exact("dev".into())),
                "{sig:?}"
            );
        }
        let plain = binary_sigs(&body("vite --port 5173"));
        assert!(
            plain
                .iter()
                .all(|sig| { sig.prefix.last() != Some(&TokenPattern::Exact("--port".into())) })
        );
        assert_eq!(plain.len(), 5);
    }

    #[test]
    fn a_script_that_cannot_be_matched_cleanly_has_no_binary_signature() {
        for text in [
            "tsc -w",
            "tsc --watch",
            "tsc -p . -w",
            "tsc --watch --preserveWatchOutput",
            "ng serve --watch",
            "vite --watch=true",
            "cross-env NODE_ENV=development vite",
            "dotenv -e .env -- vite",
            "env-cmd -f .env vite",
            "concurrently \"a\" \"b\"",
            "run-p a b",
            "run-s a b",
            "npm-run-all --parallel a b",
            "tsx src/index.ts",
            "node-sass .",
            "vite --",
            "vite =",
            "vite A=1",
            "next Dev",
        ] {
            assert_eq!(binary_sigs(&body(text)), vec![], "{text:?}");
        }
    }

    #[test]
    fn a_local_script_named_like_the_binary_is_allowed() {
        let facts = body("vite");
        for cmd in [
            "./scripts/vite",
            "scripts/vite --port 1",
            "./vite",
            "bin/vite",
            "/abs/vite",
            "/repo/web/vite --host",
            "node_modules/vite",
            "node_modules/.bin/foo/vite",
            "bash scripts/vite",
        ] {
            assert!(!denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
        for cmd in [
            "node_modules/.bin/vite --host 127.0.0.1",
            "./node_modules/.bin/vite",
            "/repo/web/node_modules/.bin/vite",
            "../web/node_modules/.bin/vite",
        ] {
            assert!(denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
    }

    #[test]
    fn a_lookup_of_the_script_binary_is_allowed() {
        let facts = body("vite");
        for cmd in [
            "command -v vite",
            "command -V vite",
            "which vite",
            "type vite",
            "hash vite",
            "whereis vite",
            "/usr/bin/which vite",
        ] {
            assert!(!denied_in(&facts, "/repo/web", cmd), "{cmd}");
        }
    }

    proptest::proptest! {
        #[test]
        fn a_script_body_never_panics_the_command_reader(body in "\\PC{0,40}") {
            let _ = script_command(&body);
        }

        #[test]
        fn a_plain_command_gives_its_first_word(
            word in "[a-z][a-z0-9_.-]{0,8}",
            args in "( --[a-vx-z][a-zA-Z0-9:./$]{0,6}){0,3}",
        ) {
            proptest::prop_assume!(!NOT_A_PROJECT_BINARY.contains(&word.as_str()));
            let body = format!("{word}{args}");
            proptest::prop_assert_eq!(
                script_command(&body),
                Some(ScriptCommand { binary: word.as_str(), subcommand: None })
            );
        }

        #[test]
        fn every_signature_of_a_script_ends_in_its_subcommand(
            word in "[a-z][a-z0-9_.-]{0,8}",
            subcommand in "[a-z][a-z0-9-]{0,6}",
            args in "( --[a-vx-z][a-zA-Z0-9:./$]{0,6}){0,3}",
        ) {
            proptest::prop_assume!(!NOT_A_PROJECT_BINARY.contains(&word.as_str()));
            proptest::prop_assume!(!NOT_A_LAUNCH_WORD.contains(&subcommand.as_str()));
            let body = format!("{word} {subcommand}{args}");
            let Some(command) = script_command(&body) else {
                return Err(proptest::test_runner::TestCaseError::fail("no command"));
            };
            proptest::prop_assert_eq!(command.subcommand, Some(subcommand.as_str()));
            let sigs = binary_signatures(&command, Path::new("/repo/web"));
            proptest::prop_assert_eq!(sigs.len(), 5);
            for sig in sigs {
                proptest::prop_assert_eq!(
                    sig.prefix.last(),
                    Some(&TokenPattern::Exact(subcommand.clone()))
                );
            }
        }

        #[test]
        fn a_watch_flag_anywhere_gives_no_command(
            before in "( [a-z]{1,5}){0,2}",
            flag in proptest::sample::select(vec!["-w", "--watch", "--watch=true"]),
            after in "( [a-z]{1,5}){0,2}",
        ) {
            let body = format!("vite{before} {flag}{after}");
            proptest::prop_assert_eq!(script_command(&body), None);
        }

        #[test]
        fn a_shell_operator_anywhere_gives_no_command(
            before in "[a-z ]{0,6}",
            operator in proptest::sample::select(vec!["&&", "||", "|", ";", "&", ">", "<", "(", "`", "\n"]),
            after in "[a-z ]{0,6}",
        ) {
            let body = format!("vite {before}{operator}{after}");
            proptest::prop_assert_eq!(script_command(&body), None);
        }

        #[test]
        fn a_first_word_with_a_slash_or_an_assignment_gives_no_command(
            head in "[a-zA-Z_.]{1,5}",
            tail in "[a-z]{1,5}",
            glue in proptest::sample::select(vec!["/", "="]),
        ) {
            let body = format!("{head}{glue}{tail} vite");
            proptest::prop_assert_eq!(script_command(&body), None);
        }

        #[test]
        fn a_second_word_that_is_a_variable_a_separator_or_a_file_gives_no_command(
            second in proptest::sample::select(vec!["--", "A=1", "src/index.ts", ".", "Dev", "a.b"]),
        ) {
            let body = format!("tool {second} x");
            proptest::prop_assert_eq!(script_command(&body), None);
        }
    }

    #[test]
    fn the_script_source_is_the_package_json_of_the_service() -> TestResult {
        let source = NpmRuntime
            .script_source(&svc(json!({"dir": "web", "script": "serve"})), root())
            .ok_or("no script source")?;
        assert_eq!(source.file, PathBuf::from("/repo/web/package.json"));
        assert_eq!(source.script, "serve");
        let default = NpmRuntime
            .script_source(&svc(json!({"dir": "web"})), root())
            .ok_or("no script source")?;
        assert_eq!(default.script, "dev");
        assert_eq!(
            NpmRuntime.script_source(&svc(json!({"dir": "../web"})), root()),
            None
        );
        Ok(())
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
                NpmRuntime
                    .launch_signatures(&svc, root(), &GuardFacts::default())
                    .is_empty(),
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
        let sigs = NpmRuntime.launch_signatures(&svc, root(), &GuardFacts::default());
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
