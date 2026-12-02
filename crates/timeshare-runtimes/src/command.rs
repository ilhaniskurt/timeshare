//! The `command` runtime: an arbitrary argv.

use crate::util::{Entry, inputs_under, object_schema};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::config::ServiceConfig;
use timeshare_app::runtime::{
    ChildStdin, GuardFacts, LaunchPlan, ReadyCheck, ReadySpec, RuntimeAdapter, RuntimeError,
    StopSignal,
};
use timeshare_domain::fingerprint::ReloadMode;
use timeshare_domain::guard::{GuardShape, LaunchSignature, TokenPattern};

/// Runs `cmd` as given.
pub(crate) struct CommandRuntime;

struct Parsed {
    cmd: Vec<String>,
    cwd: PathBuf,
    color_env: BTreeMap<String, String>,
}

fn schema() -> Value {
    object_schema(
        &json!({
            "cmd": {"type": "array", "items": {"type": "string"}, "minItems": 1},
            "cwd": {"type": "string"},
            "color_env": {"type": "object", "additionalProperties": {"type": "string"}},
        }),
        &["cmd"],
    )
}

fn parse(svc: &ServiceConfig, root: &Path) -> Result<Parsed, RuntimeError> {
    let entry = Entry::new(svc, &schema())?;
    let cmd = entry.required_list("cmd")?;
    if cmd.is_empty() {
        return Err(entry.error(Some("cmd"), "key 'cmd' must not be empty"));
    }
    Ok(Parsed {
        cmd,
        cwd: entry.path(root, "cwd", entry.string("cwd")?.unwrap_or("."))?,
        color_env: entry.string_map("color_env")?.unwrap_or_default(),
    })
}

impl RuntimeAdapter for CommandRuntime {
    fn name(&self) -> &'static str {
        "command"
    }

    fn entry_schema(&self) -> Value {
        schema()
    }

    fn plan(&self, svc: &ServiceConfig, root: &Path) -> Result<LaunchPlan, RuntimeError> {
        let parsed = parse(svc, root)?;
        Ok(LaunchPlan {
            argv: parsed.cmd,
            cwd: parsed.cwd,
            env: parsed.color_env,
            reload: ReloadMode::NoReload,
            ready: ReadySpec {
                check: ReadyCheck::Tcp,
                timeout: Duration::from_secs(30),
            },
            port_conflict_patterns: Vec::new(),
            stop_signal: StopSignal::Term,
            stdin: ChildStdin::Null,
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
        let prefix: Vec<TokenPattern> = parsed
            .cmd
            .iter()
            .take_while(|t| !t.contains('{'))
            .map(|t| TokenPattern::Exact(t.clone()))
            .collect();
        // One token (`python`) would also match unrelated runs of that tool.
        if prefix.len() < 2 {
            return Vec::new();
        }
        vec![LaunchSignature {
            prefix,
            workdir: Some(parsed.cwd),
            dir_flags: Vec::new(),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
            no_arguments: false,
            shape: GuardShape::Direct,
        }]
    }

    fn default_inputs(&self, svc: &ServiceConfig, root: &Path) -> Vec<String> {
        parse(svc, root).map_or_default(|p| inputs_under(root, &p.cwd, &[]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{guarded, root, test_service};
    use timeshare_app::config::ReadyOverride;
    use timeshare_domain::testing::{TestResult, expect_err};

    fn svc(entry: Value) -> ServiceConfig {
        test_service("command", entry)
    }

    #[test]
    fn command_plan_keeps_templates() -> TestResult {
        let svc = svc(json!({
            "cmd": ["python", "-m", "http.server", "{port}"],
            "color_env": {"FORCE_COLOR": "1"},
        }));
        let plan = CommandRuntime.plan(&svc, root())?;
        assert_eq!(plan.argv, ["python", "-m", "http.server", "{port}"]);
        assert_eq!(plan.cwd, Path::new("/repo"));
        assert_eq!(plan.reload, ReloadMode::NoReload);
        assert_eq!(
            plan.env,
            BTreeMap::from([("FORCE_COLOR".to_owned(), "1".to_owned())])
        );
        assert_eq!(
            plan.ready,
            ReadySpec {
                check: ReadyCheck::Tcp,
                timeout: Duration::from_secs(30),
            }
        );
        assert_eq!(plan.port_conflict_patterns, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn command_cwd_resolves_against_root() -> TestResult {
        let svc = svc(json!({"cmd": ["run"], "cwd": "tools/./web"}));
        let plan = CommandRuntime.plan(&svc, root())?;
        assert_eq!(plan.cwd, Path::new("/repo/tools/web"));
        Ok(())
    }

    #[test]
    fn command_cwd_outside_the_repository_is_refused() -> TestResult {
        for cwd in ["../tools", "..", "/srv/tools", "a/../../b"] {
            let svc = svc(json!({"cmd": ["node", "server.js"], "cwd": cwd}));
            assert_eq!(
                expect_err(CommandRuntime.plan(&svc, root()))?.to_string(),
                "services.api: key 'cwd' must stay inside the repository",
                "{cwd}"
            );
            assert!(
                CommandRuntime.default_inputs(&svc, root()).is_empty(),
                "{cwd}"
            );
            assert!(
                CommandRuntime
                    .launch_signatures(&svc, root(), &GuardFacts::default())
                    .is_empty(),
                "{cwd}"
            );
        }
        let inside = svc(json!({"cmd": ["run"], "cwd": "/repo/tools"}));
        assert_eq!(CommandRuntime.default_inputs(&inside, root()), ["tools/**"]);
        Ok(())
    }

    #[test]
    fn command_ignores_service_ready_args_and_env() -> TestResult {
        let unchanged = svc(json!({"cmd": ["run"]}));
        let mut svc = unchanged.clone();
        svc.args = vec!["--x".into()];
        svc.env.insert("A".into(), "b".into());
        svc.ready = Some(ReadyOverride {
            http: Some("/health".into()),
            timeout_s: Some(5),
            ..ReadyOverride::default()
        });
        let plan = CommandRuntime.plan(&svc, root())?;
        assert_eq!(plan.argv, ["run"]);
        assert!(plan.env.is_empty());
        assert_eq!(plan, CommandRuntime.plan(&unchanged, root())?);
        Ok(())
    }

    #[test]
    fn command_requires_cmd() -> TestResult {
        let err = expect_err(CommandRuntime.plan(&svc(json!({})), root()))?;
        assert_eq!(err.to_string(), "services.api: missing key 'cmd'");
        Ok(())
    }

    #[test]
    fn command_rejects_empty_cmd_and_bad_types() -> TestResult {
        let empty = expect_err(CommandRuntime.plan(&svc(json!({"cmd": []})), root()))?;
        assert_eq!(
            empty.to_string(),
            "services.api: key 'cmd' must not be empty"
        );
        let bad = expect_err(CommandRuntime.plan(&svc(json!({"cmd": "run"})), root()))?;
        assert_eq!(
            bad.to_string(),
            "services.api: key 'cmd' must be a list of strings"
        );
        Ok(())
    }

    #[test]
    fn command_rejects_unknown_key() -> TestResult {
        let err = expect_err(CommandRuntime.plan(&svc(json!({"cmd": ["run"], "x": 1})), root()))?;
        assert_eq!(
            err.to_string(),
            "services.api: unknown key 'x' (valid keys: cmd, color_env, cwd)"
        );
        Ok(())
    }

    #[test]
    fn command_signature_stops_at_first_template() {
        let svc = svc(json!({
            "cmd": ["node", "server.js", "--port", "{port}", "--verbose"],
            "cwd": "web",
        }));
        let sigs = CommandRuntime.launch_signatures(&svc, root(), &GuardFacts::default());
        assert_eq!(
            sigs,
            vec![LaunchSignature {
                prefix: vec![
                    TokenPattern::Exact("node".into()),
                    TokenPattern::Exact("server.js".into()),
                    TokenPattern::Exact("--port".into()),
                ],
                workdir: Some(PathBuf::from("/repo/web")),
                dir_flags: vec![],
                target_files: vec![],
                target_extensions: vec![],
                excluded_words: vec![],
                no_arguments: false,
                shape: GuardShape::Direct,
            }]
        );
    }

    #[test]
    fn command_signature_is_empty_when_cmd_starts_with_template() {
        let svc = svc(json!({"cmd": ["{port}"]}));
        assert_eq!(
            CommandRuntime.launch_signatures(&svc, root(), &GuardFacts::default()),
            Vec::<LaunchSignature>::new()
        );
    }

    #[test]
    fn command_signature_needs_two_tokens_before_the_template() {
        let one = svc(json!({"cmd": ["python", "{x}"]}));
        assert_eq!(
            CommandRuntime.launch_signatures(&one, root(), &GuardFacts::default()),
            Vec::<LaunchSignature>::new()
        );
    }

    #[test]
    fn command_signature_guards_only_the_same_launch() {
        let svc = svc(json!({"cmd": ["python3", "-m", "http.server", "{port}"]}));
        let hit = |cmd: &str| guarded(&CommandRuntime, &svc, root(), cmd);
        assert!(hit("python3 -m http.server 8000"));
        assert!(!hit("python3 scripts/x.py"));
    }

    #[test]
    fn unknown_keys_rejected_by_schema() -> TestResult {
        let schema = CommandRuntime.entry_schema();
        assert_eq!(schema["additionalProperties"], json!(false));
        let keys: Vec<_> = schema["properties"]
            .as_object()
            .ok_or("schema has no properties object")?
            .keys()
            .collect();
        assert_eq!(keys, ["cmd", "color_env", "cwd"]);
        Ok(())
    }

    #[test]
    fn entry_schema_lists_required_keys() {
        assert_eq!(CommandRuntime.entry_schema()["required"], json!(["cmd"]));
    }

    #[test]
    fn default_inputs_are_relative() {
        let with_cwd = svc(json!({"cmd": ["run"], "cwd": "web"}));
        assert_eq!(CommandRuntime.default_inputs(&with_cwd, root()), ["web/**"]);
        let without = svc(json!({"cmd": ["run"]}));
        assert_eq!(CommandRuntime.default_inputs(&without, root()), ["**"]);
    }
}
