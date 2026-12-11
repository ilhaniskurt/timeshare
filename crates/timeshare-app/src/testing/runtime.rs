use crate::config::ServiceConfig;
use crate::runtime::{
    ChildStdin, GuardFacts, LaunchPlan, ReadyCheck, ReadySpec, RuntimeAdapter, RuntimeError,
    StopSignal,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use timeshare_domain::fingerprint::ReloadMode;
use timeshare_domain::guard::{GuardShape, LaunchSignature, TokenPattern};

/// Runtime `"fake"`: runs `fake-server --port {port}` in the root and watches files.
pub struct FakeRuntime;

impl RuntimeAdapter for FakeRuntime {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn entry_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "stop_signal": { "enum": ["term", "int"] } },
            "additionalProperties": false
        })
    }
    /// Entry `stop_signal = "int"` plans SIGINT, as the dotnet adapter does.
    fn plan(&self, svc: &ServiceConfig, root: &Path) -> Result<LaunchPlan, RuntimeError> {
        let stop_signal = match svc.entry.get("stop_signal").and_then(|v| v.as_str()) {
            Some("int") => StopSignal::Int,
            _ => StopSignal::Term,
        };
        Ok(LaunchPlan {
            argv: ["fake-server", "--port", "{port}"]
                .map(String::from)
                .to_vec(),
            cwd: root.to_path_buf(),
            env: BTreeMap::new(),
            reload: ReloadMode::Watch,
            ready: ReadySpec {
                check: ReadyCheck::Http {
                    path: "/".into(),
                    insecure_tls: false,
                },
                timeout: Duration::from_secs(5),
            },
            port_conflict_patterns: vec!["EADDRINUSE".into()],
            stop_signal,
            stdin: ChildStdin::Null,
        })
    }
    /// `fake-server`, and the script body of the facts as one more program (shape `Binary`).
    fn launch_signatures(
        &self,
        _: &ServiceConfig,
        _: &Path,
        facts: &GuardFacts,
    ) -> Vec<LaunchSignature> {
        let signature = |program: &str, shape| LaunchSignature {
            prefix: vec![TokenPattern::Exact(program.into())],
            workdir: None,
            dir_flags: Vec::new(),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
            no_arguments: false,
            shape,
        };
        let mut sigs = vec![signature("fake-server", GuardShape::Direct)];
        sigs.extend(
            facts
                .script_body
                .iter()
                .map(|body| signature(body, GuardShape::Binary)),
        );
        sigs
    }
    fn default_inputs(&self, _: &ServiceConfig, _: &Path) -> Vec<String> {
        vec!["**".into()]
    }
}
