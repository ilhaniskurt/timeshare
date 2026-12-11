//! `timeshare mcp`, driven by an rmcp client over the stdio of the real binary.
//!
//! Under Claude Code the server anchors to the nearest `claude` ancestor (the outer
//! session). Each test uses one session only, so that is acceptable here.

mod support;

use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::{ServiceError, ServiceExt};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use support::KillOnDrop;
use support::detached::Seen;
use tempfile::TempDir;
use timeshare_app::ports::process::ProcessIdentityProbe;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::fingerprint::{Fingerprint, ReloadMode};
use timeshare_domain::ids::{InstanceKey, ProjectId, ServiceName};
use timeshare_domain::instance::{Instance, InstanceState};
use timeshare_domain::time::Timestamp;
use timeshare_infra::JsonStateStore;
use timeshare_platform_linux::identity::LinuxIdentityProbe;

const CONFIG: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["python3", "-I", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
ready = { http = "/" }
"#;

type Client = RunningService<RoleClient, ()>;

/// A state dir and a git repo with a `command`-runtime `timeshare.toml`, and a port range
/// of its own: two state dirs do not see each other's ports, so two worlds that start a
/// service at once would both take the lowest free port of the default range.
struct World {
    state: TempDir,
    repo: TempDir,
    home: TempDir,
    ports: support::PortRange,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        Self::with_config(CONFIG)
    }

    #[track_caller]
    fn with_config(config: &str) -> TestResult<Self> {
        let test = std::thread::current().name().unwrap_or("main").to_owned();
        Ok(Self {
            ports: support::port_range(&test)?,
            state: TempDir::new()?,
            repo: support::git_repo(|repo| Ok(fs::write(repo.join("timeshare.toml"), config)?))?,
            home: TempDir::new()?,
        })
    }

    #[track_caller]
    fn root(&self) -> TestResult<PathBuf> {
        Ok(fs::canonicalize(self.repo.path())?)
    }

    /// `timeshare mcp` in `cwd` with the clean environment and the Claude Code variables
    /// that an MCP server gets.
    fn server(&self, cwd: &Path) -> StdCommand {
        let mut cmd = support::timeshare(
            self.home.path(),
            self.state.path(),
            cwd,
            &support::host_path(),
        );
        cmd.arg("mcp")
            .env(
                "TIMESHARE_PORT_RANGE",
                format!("{}-{}", self.ports.first, self.ports.last),
            )
            .env("CLAUDECODE", "1")
            .env("CLAUDE_CODE_SESSION_ID", "mcp-test");
        cmd
    }

    /// `timeshare mcp` in the repo, connected to an rmcp client.
    async fn client(&self) -> TestResult<Client> {
        let cmd = tokio::process::Command::from(self.server(self.repo.path()));
        Ok(().serve(TokioChildProcess::new(cmd)?).await?)
    }

    /// Writes an instance of `web` (ordinal 0, this checkout) into the state dir.
    #[track_caller]
    fn put_web(&self, state: InstanceState, supervisor: Option<u32>) -> TestResult<Instance> {
        let root = self.root()?;
        let project = ProjectId::derive("demo", &fs::canonicalize(root.join(".git"))?);
        let supervisor = supervisor
            .map(|pid| LinuxIdentityProbe::new().current(pid))
            .map(|identity| identity.ok_or("the supervisor has no identity"))
            .transpose()?;
        let key = InstanceKey {
            project,
            service: ServiceName("web".into()),
            checkout: root,
            ordinal: 0,
            variant: None,
        };
        let id = key.id();
        let fp = Fingerprint {
            full: "f".into(),
            groups: BTreeMap::from([("other".to_owned(), "f".to_owned())]),
        };
        let inst = Instance {
            state,
            port: 20500,
            url: "http://localhost:20500".into(),
            fingerprint_at_start: fp,
            reload: ReloadMode::NoReload,
            log_path: self.state.path().join("logs").join(format!("{}.log", id.0)),
            supervisor,
            ..testing::instance(key, Timestamp(1))
        };
        self.store().put_instance(&inst)?;
        Ok(inst)
    }

    fn store(&self) -> JsonStateStore {
        JsonStateStore::new(self.state.path().to_path_buf())
    }
}

/// Calls `tool`: the answer of the server, or its protocol error. The outer error is a
/// mistake of the test (`args` is not an object).
async fn call_raw(
    client: &Client,
    tool: &str,
    args: Value,
) -> TestResult<Result<CallToolResult, ServiceError>> {
    let Value::Object(args) = args else {
        return Err("arguments must be an object".into());
    };
    Ok(client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await)
}

/// Calls `tool` and returns whether the result is a tool error, and the envelope.
async fn call(client: &Client, tool: &str, args: Value) -> TestResult<(bool, Value)> {
    let result = call_raw(client, tool, args).await??;
    let [ContentBlock::Text(text)] = result.content.as_slice() else {
        return Err(format!("expected one text content: {result:?}").into());
    };
    let envelope: Value = serde_json::from_str(&text.text)?;
    Ok((result.is_error == Some(true), envelope))
}

async fn tool_names(client: &Client) -> TestResult<Vec<String>> {
    let mut names: Vec<String> = client
        .list_all_tools()
        .await?
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    Ok(names)
}

#[tokio::test]
async fn lists_exactly_nine_tools() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    assert_eq!(
        tool_names(&client).await?,
        [
            "doctor", "events", "hold", "leave", "logs", "ls", "note", "restart", "up"
        ]
    );
    let tools = client.list_all_tools().await?;
    assert!(
        tools
            .iter()
            .all(|t| t.description.as_deref().is_some_and(|d| !d.is_empty())),
        "every tool has a description"
    );
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn every_tool_has_annotations() -> TestResult {
    // (tool, readOnlyHint, destructiveHint, idempotentHint); openWorldHint is false for all.
    let expected = [
        ("ls", Some(true), None, None),
        ("logs", Some(true), None, None),
        ("doctor", Some(true), None, None),
        ("events", Some(false), Some(false), None),
        ("up", Some(false), Some(false), Some(true)),
        ("hold", Some(false), Some(false), Some(true)),
        ("leave", Some(false), Some(false), Some(false)),
        ("note", Some(false), Some(false), Some(false)),
        ("restart", Some(false), Some(false), Some(false)),
    ];
    let world = World::new()?;
    let client = world.client().await?;
    let tools = client.list_all_tools().await?;
    assert_eq!(tools.len(), expected.len());
    for (name, read_only, destructive, idempotent) in expected {
        let tool = tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| format!("no {name} tool"))?;
        let a = tool
            .annotations
            .as_ref()
            .ok_or_else(|| format!("{name} has no annotations"))?;
        assert_eq!(a.read_only_hint, read_only, "{name} read_only_hint");
        assert_eq!(a.destructive_hint, destructive, "{name} destructive_hint");
        assert_eq!(a.idempotent_hint, idempotent, "{name} idempotent_hint");
        assert_eq!(a.open_world_hint, Some(false), "{name} open_world_hint");
    }
    let restart = tools
        .iter()
        .find(|t| t.name == "restart")
        .ok_or("no restart tool")?;
    let description = restart.description.as_deref().ok_or("no description")?;
    assert!(
        description.contains(
            "The call returns when the service is ready, which can take as long as its readiness timeout."
        ),
        "{description}"
    );
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_has_a_variant_parameter_that_says_when_to_use_it() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let tools = client.list_all_tools().await?;
    let up = tools.iter().find(|t| t.name == "up").ok_or("no up tool")?;
    let schema = Value::Object((*up.input_schema).clone());
    let help = schema["properties"]["variant"]["description"]
        .as_str()
        .ok_or("variant has no description")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(help.contains("test database"), "{help}");
    assert!(help.contains("never joins the default instance"), "{help}");
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_has_start_order_and_no_deps_parameters() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let tools = client.list_all_tools().await?;
    let up = tools.iter().find(|t| t.name == "up").ok_or("no up tool")?;
    let schema = Value::Object((*up.input_schema).clone());
    for parameter in ["start_order", "no_deps"] {
        assert!(
            schema["properties"][parameter]["description"].is_string(),
            "{parameter}: {schema}"
        );
    }
    let description = up.description.as_deref().ok_or("up has no description")?;
    assert!(description.contains("start_order"), "{description}");
    assert!(description.contains("no_deps"), "{description}");
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_refuses_no_deps_without_a_name_and_with_shared_deps_and_a_start_order_for_nobody()
-> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    for args in [
        json!({"no_deps": true}),
        json!({"services": ["web"], "no_deps": true, "shared_deps": true}),
        json!({"services": ["web"], "start_order": {"nope": 1}}),
    ] {
        let (is_error, env) = call(&client, "up", args.clone()).await?;
        assert!(is_error, "{args}: {env}");
        assert_eq!(env["code"], "usage", "{args}: {env}");
    }
    client.cancel().await?;
    Ok(())
}

const VARIANT_CONFIG: &str = r#"
[variants.testdb]

[variants.testdb.services.web.env]
DB_NAME = "testdb"
"#;

#[tokio::test]
async fn up_with_a_variant_starts_an_instance_in_it_and_a_bad_one_is_a_usage_error() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);

    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "variant": "testdb"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    let web = &env["data"]["services"][0];
    assert_eq!(web["variant"], "testdb");
    assert_eq!(web["action"], "started");
    assert!(
        web["instance"]
            .as_str()
            .is_some_and(|id| id.ends_with(".0.testdb")),
        "{web}"
    );

    for (variant, wants) in [("nope", "testdb"), ("a/b", "variant name")] {
        let (is_error, env) = call(
            &client,
            "up",
            json!({"services": ["web"], "variant": variant}),
        )
        .await?;
        assert!(is_error, "{env}");
        assert_eq!(env["code"], "usage", "{variant}");
        let message = env["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(wants), "{variant}: {message}");
    }
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn restart_logs_leave_and_note_have_a_variant_parameter_and_hold_has_none() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let tools = client.list_all_tools().await?;
    for tool in ["restart", "logs", "leave", "note"] {
        let t = tools
            .iter()
            .find(|t| t.name == tool)
            .ok_or_else(|| format!("no {tool} tool"))?;
        let schema = Value::Object((*t.input_schema).clone());
        let help = schema["properties"]["variant"]["description"]
            .as_str()
            .ok_or_else(|| format!("{tool} has no variant parameter"))?;
        assert!(help.contains("variant"), "{tool}: {help}");
    }
    let hold = tools
        .iter()
        .find(|t| t.name == "hold")
        .ok_or("no hold tool")?;
    assert!(
        hold.input_schema["properties"].get("variant").is_none(),
        "hold names no service, so no variant"
    );
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn leave_has_a_now_parameter_and_says_what_it_does() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let tools = client.list_all_tools().await?;
    let leave = tools
        .iter()
        .find(|t| t.name == "leave")
        .ok_or("no leave tool")?;
    let schema = Value::Object((*leave.input_schema).clone());
    let kinds = schema["properties"]["now"]["type"].to_string();
    assert!(kinds.contains("boolean"), "{schema}");
    let description = leave.description.as_deref().ok_or("no description")?;
    assert!(
        description.contains(
            "With now: true, each instance that this call leaves and that nobody else holds \
stops at once, and its port is free. Use it before a command that starts its own servers \
in this checkout."
        ),
        "{description}"
    );
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn leave_with_now_stops_what_it_left_and_without_it_lists_what_lingers() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);
    let (is_error, env) = call(&client, "up", json!({"services": ["web"]})).await?;
    assert!(!is_error, "{env}");
    let id = env["data"]["services"][0]["instance"].clone();
    let port = env["data"]["services"][0]["port"].clone();

    let (is_error, env) = call(&client, "leave", json!({"services": ["web"]})).await?;
    assert!(!is_error, "{env}");
    let data = &env["data"];
    assert_eq!(data["left"], json!([id]), "{env}");
    assert_eq!(data["stopped"], json!([]), "{env}");
    assert_eq!(data["kept"], json!([]), "{env}");
    assert_eq!(data["lingering"][0]["instance"], id, "{env}");
    assert_eq!(data["lingering"][0]["port"], port, "{env}");
    assert!(data["lingering"][0]["until"].is_u64(), "{env}");

    let (is_error, env) = call(&client, "up", json!({"services": ["web"]})).await?;
    assert!(!is_error, "{env}");
    let (is_error, env) = call(&client, "leave", json!({"services": ["web"], "now": true})).await?;
    assert!(!is_error, "{env}");
    let data = &env["data"];
    assert_eq!(data["left"], json!([id]), "{env}");
    assert_eq!(data["stopped"], json!([id]), "{env}");
    assert_eq!(data["lingering"], json!([]), "{env}");
    let store = world.store();
    assert!(
        support::wait_for(std::time::Duration::from_secs(20), || store
            .instances()
            .is_ok_and(|all| all.is_empty())),
        "the instance is gone"
    );
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn restart_logs_note_and_leave_act_on_the_variant_they_name() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);
    let (is_error, env) = call(&client, "up", json!({"services": ["web"]})).await?;
    assert!(!is_error, "{env}");
    let default_id = env["data"]["services"][0]["instance"].clone();
    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "variant": "testdb"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    let variant_id = env["data"]["services"][0]["instance"].clone();
    assert_ne!(default_id, variant_id);

    let (is_error, env) = call(
        &client,
        "restart",
        json!({"service": "web", "variant": "testdb"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    assert_eq!(env["data"]["instance"], variant_id, "{env}");
    assert_eq!(env["data"]["variant"], "testdb");

    let (is_error, env) = call(
        &client,
        "logs",
        json!({"service": "web", "variant": "testdb"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    assert!(env["data"]["lines"].is_array(), "{env}");

    let (is_error, env) = call(
        &client,
        "note",
        json!({"services": ["web"], "variant": "testdb", "text": "on testdb"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    let notes: Vec<_> = world
        .store()
        .instances()?
        .into_iter()
        .map(|i| {
            (
                i.key.variant.map(|v| v.0),
                i.holders.first().and_then(|c| c.note.clone()).is_some(),
            )
        })
        .collect();
    assert!(notes.contains(&(Some("testdb".into()), true)), "{notes:?}");
    assert!(notes.contains(&(None, false)), "{notes:?}");

    let (is_error, env) = call(
        &client,
        "leave",
        json!({"services": ["web"], "variant": "testdb"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    assert_eq!(env["data"]["left"], json!([variant_id]));

    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn a_bad_variant_or_a_variant_without_a_service_is_a_usage_error() -> TestResult {
    let world = World::with_config(&format!("{CONFIG}{VARIANT_CONFIG}"))?;
    let client = world.client().await?;
    for (tool, args) in [
        ("restart", json!({"service": "web", "variant": "a/b"})),
        ("logs", json!({"service": "web", "variant": "a/b"})),
        ("leave", json!({"services": ["web"], "variant": "a/b"})),
        ("leave", json!({"all": true, "variant": "testdb"})),
        ("note", json!({"variant": "testdb", "text": "x"})),
    ] {
        let (is_error, env) = call(&client, tool, args).await?;
        assert!(is_error, "{tool}: {env}");
        assert_eq!(env["code"], "usage", "{tool}: {env}");
    }
    let (is_error, env) = call(
        &client,
        "logs",
        json!({"service": "web", "variant": "nope"}),
    )
    .await?;
    assert!(is_error, "{env}");
    assert_eq!(env["code"], "not_found");
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_has_an_env_parameter_that_says_where_the_values_are_kept() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let tools = client.list_all_tools().await?;
    let up = tools.iter().find(|t| t.name == "up").ok_or("no up tool")?;
    let schema = Value::Object((*up.input_schema).clone());
    let help = schema["properties"]["env"]["description"]
        .as_str()
        .ok_or("env has no description")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(help.contains("state directory"), "{help}");
    assert!(help.contains("never pass a secret"), "{help}");
    assert!(help.contains("ad hoc"), "{help}");
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_with_env_makes_an_adhoc_variant_and_other_values_are_a_mismatch() -> TestResult {
    let world = World::with_config(CONFIG)?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);

    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "variant": "load", "env": {"LoadTest__Enabled": "true"}}),
    )
    .await?;
    assert!(!is_error, "{env}");
    let web = &env["data"]["services"][0];
    assert_eq!(web["variant"], "load");
    assert_eq!(web["action"], "started");

    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "variant": "load"}),
    )
    .await?;
    assert!(!is_error, "{env}");
    assert_eq!(env["data"]["services"][0]["action"], "joined");

    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "variant": "load", "env": {"LoadTest__Enabled": "s3cret"}}),
    )
    .await?;
    assert!(is_error, "{env}");
    assert_eq!(env["code"], "mismatch");
    assert_eq!(env["exit_code"], 10);
    assert_eq!(
        env["error"]["message"],
        "variant load of web runs with other --env values"
    );
    assert_eq!(
        env["error"]["hint_commands"][0],
        "timeshare stop web --variant load"
    );
    assert!(!env.to_string().contains("s3cret"), "{env}");

    for (args, wants) in [
        (
            json!({"services": ["web"], "env": {"A": "s3cret"}}),
            "--variant",
        ),
        (
            json!({"services": ["web"], "variant": "v", "env": {"1A": "s3cret"}}),
            "name",
        ),
    ] {
        let (is_error, env) = call(&client, "up", args).await?;
        assert!(is_error, "{env}");
        assert_eq!(env["code"], "usage");
        let message = env["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(wants), "{message}");
        assert!(!message.contains("s3cret"), "{message}");
    }
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn doctor_tool_has_install_field() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let (is_error, env) = call(&client, "doctor", json!({})).await?;
    assert!(!is_error, "{env}");
    let data = &env["data"];
    assert!(
        data["install"].is_string() || data["install_error"].is_string(),
        "{env}"
    );
    assert!(
        data["binary"]
            .as_str()
            .ok_or("binary is not a string")?
            .ends_with("timeshare"),
        "{env}"
    );
    assert_eq!(data["state_schema"], 2);
    client.cancel().await?;
    Ok(())
}

/// The same failed report as `doctor --json`: the error next to the data.
#[tokio::test]
async fn doctor_tool_with_invalid_config_is_a_tool_error_with_data() -> TestResult {
    let world = World::new()?;
    let dir = TempDir::new()?;
    fs::write(dir.path().join("timeshare.toml"), "name = ")?;
    let client = world.client().await?;
    let (is_error, env) = call(&client, "doctor", json!({"cwd": dir.path()})).await?;
    assert!(is_error, "{env}");
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "config_error");
    assert_eq!(env["exit_code"], 3);
    assert!(env["error"]["message"].is_string(), "{env}");
    assert!(env["data"]["config"].is_null(), "{env}");
    assert!(env["data"]["config_error"].is_string(), "{env}");
    assert!(env["data"]["state_dir"].is_string(), "{env}");
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn doctor_tool_reports_another_schema_once_and_ls_refuses() -> TestResult {
    let world = World::new()?;
    let dir = world.state.path().join("instances");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("future.json"), r#"{"schema":3,"value":{}}"#)?;
    let client = world.client().await?;

    let (is_error, env) = call(&client, "doctor", json!({})).await?;
    assert!(!is_error, "{env}");
    let warnings: Vec<&str> = env["data"]["warnings"]
        .as_array()
        .ok_or("warnings is not an array")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|w| w.contains("schema version 3"))
        .collect();
    assert_eq!(warnings.len(), 1, "{env}");
    assert!(warnings[0].contains("future.json"), "{env}");

    let (is_error, env) = call(&client, "ls", json!({})).await?;
    assert!(is_error, "{env}");
    assert_eq!(env["code"], "state_schema");
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn dev_is_not_a_tool() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    assert!(!tool_names(&client).await?.iter().any(|n| n == "dev"));
    assert!(call_raw(&client, "dev", json!({})).await?.is_err());
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn ls_returns_envelope() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let (is_error, env) = call(&client, "ls", json!({})).await?;
    assert!(!is_error);
    assert_eq!(env["ok"], true);
    assert_eq!(env["code"], "ok");
    assert_eq!(env["exit_code"], 0);
    assert_eq!(env["error"], Value::Null);
    assert_eq!(env["data"]["instances"], json!([]));
    client.cancel().await?;
    Ok(())
}

/// `ls` through a server started in `cwd` with `CLAUDE_PROJECT_DIR=project_dir`; the
/// number of instances it sees.
async fn instances_seen(world: &World, cwd: &Path, project_dir: &Path) -> TestResult<usize> {
    let mut cmd = tokio::process::Command::from(world.server(cwd));
    cmd.env("CLAUDE_PROJECT_DIR", project_dir);
    let client = ().serve(TokioChildProcess::new(cmd)?).await?;
    let (is_error, env) = call(&client, "ls", json!({})).await?;
    assert!(!is_error, "{env}");
    let count = env["data"]["instances"]
        .as_array()
        .ok_or("instances is not an array")?
        .len();
    client.cancel().await?;
    Ok(count)
}

#[tokio::test]
async fn claude_project_dir_is_the_server_cwd() -> TestResult {
    let world = World::new()?;
    world.put_web(InstanceState::Ready, None)?;
    let elsewhere = TempDir::new()?;
    assert_eq!(
        instances_seen(&world, elsewhere.path(), world.repo.path()).await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn bad_claude_project_dir_falls_back_to_the_cwd() -> TestResult {
    let world = World::new()?;
    world.put_web(InstanceState::Ready, None)?;
    let missing = world.home.path().join("no-such-dir");
    for bad in [Path::new(""), Path::new("relative/dir"), missing.as_path()] {
        // Started in the repo: a used bad value would lose the project.
        assert_eq!(
            instances_seen(&world, world.repo.path(), bad).await?,
            1,
            "{bad:?}"
        );
    }
    // Started elsewhere, the cwd is not the project, so the bad value is not used.
    let elsewhere = TempDir::new()?;
    assert_eq!(instances_seen(&world, elsewhere.path(), &missing).await?, 0);
    Ok(())
}

/// Kills the supervisors and child groups of every stored instance when it drops, each only
/// while it is still the process the store recorded.
struct KillStarted<'a>(&'a World);

impl Drop for KillStarted<'_> {
    fn drop(&mut self) {
        for inst in self.0.store().instances().unwrap_or_default() {
            if let Some(child) = inst.child {
                kill_seen(&Seen::from_identity(child), true);
            }
            if let Some(sup) = inst.supervisor {
                kill_seen(&Seen::from_identity(sup), false);
            }
        }
    }
}

/// SIGKILLs the process (or its group) while it is the one that was seen. It cannot fail,
/// so that `Drop` can use it.
fn kill_seen(seen: &Seen, group: bool) {
    if let Err(e) = seen.signal("KILL", group) {
        eprintln!("kill {}: {e:?}", seen.pid());
    }
}

/// Adds a git worktree `wt` next to the repo and returns its canonical path.
#[track_caller]
fn add_worktree(world: &World) -> TestResult<PathBuf> {
    let worktree = world.home.path().join("wt");
    let dir = worktree.to_str().ok_or("the worktree path is not UTF-8")?;
    support::git(
        world.repo.path(),
        &["worktree", "add", "-q", "-b", "wt", dir],
    )?;
    Ok(fs::canonicalize(&worktree)?)
}

/// The one session that the server stored.
#[track_caller]
fn only_session(world: &World) -> TestResult<timeshare_domain::session::Session> {
    let mut sessions = world.store().sessions()?;
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    Ok(sessions.remove(0))
}

#[tokio::test]
async fn explicit_cwd_of_up_is_the_work_dir() -> TestResult {
    let world = World::new()?;
    let worktree = add_worktree(&world)?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);

    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "mode": "here", "cwd": worktree}),
    )
    .await?;

    assert!(!is_error, "{env}");
    assert_eq!(only_session(&world)?.work_dir, Some(worktree));
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn restart_stores_the_work_dir_only_with_an_explicit_cwd() -> TestResult {
    let world = World::new()?;
    let worktree = add_worktree(&world)?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);
    let up = json!({"services": ["web"], "mode": "here", "cwd": worktree});
    let (is_error, env) = call(&client, "up", up).await?;
    assert!(!is_error, "{env}");

    let (is_error, env) = call(&client, "restart", json!({"service": "web"})).await?;
    assert!(!is_error, "{env}");
    assert_eq!(
        only_session(&world)?.work_dir,
        Some(worktree.clone()),
        "no cwd: the stored dir stays"
    );
    forget_work_dir(&world)?;
    let (is_error, env) = call(&client, "restart", json!({"service": "web"})).await?;
    assert!(!is_error, "{env}");
    assert_eq!(
        only_session(&world)?.work_dir,
        None,
        "no cwd: nothing stored"
    );

    let with_cwd = json!({"service": "web", "cwd": worktree});
    let (is_error, env) = call(&client, "restart", with_cwd).await?;
    assert!(!is_error, "{env}");
    assert_eq!(only_session(&world)?.work_dir, Some(worktree));
    client.cancel().await?;
    Ok(())
}

/// Forgets the work dir of the one stored session.
#[track_caller]
fn forget_work_dir(world: &World) -> TestResult {
    let mut session = only_session(world)?;
    session.work_dir = None;
    Ok(world.store().put_session(&session)?)
}

#[tokio::test]
async fn cwd_of_ls_is_not() -> TestResult {
    let world = World::new()?;
    let worktree = add_worktree(&world)?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);
    let (is_error, env) = call(&client, "up", json!({"services": ["web"]})).await?;
    assert!(!is_error, "{env}");

    let (is_error, env) = call(&client, "ls", json!({"cwd": worktree})).await?;

    assert!(!is_error, "{env}");
    assert_eq!(
        only_session(&world)?.work_dir,
        None,
        "an `up` without cwd and an `ls` with one"
    );
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_with_cwd_uses_that_worktree() -> TestResult {
    let world = World::new()?;
    let worktree = add_worktree(&world)?;
    let client = world.client().await?;
    let _cleanup = KillStarted(&world);

    for bad in ["relative/dir", "/no/such/dir"] {
        let (is_error, env) = call(&client, "up", json!({"services": ["web"], "cwd": bad})).await?;
        assert!(is_error, "{env}");
        assert_eq!(env["code"], "usage", "{env}");
        assert!(
            env["error"]["message"]
                .as_str()
                .ok_or("the error message is not a string")?
                .contains("cwd")
        );
    }

    let (is_error, env) = call(
        &client,
        "up",
        json!({"services": ["web"], "mode": "here", "cwd": worktree}),
    )
    .await?;
    assert!(!is_error, "{env}");
    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 1, "{instances:?}");
    assert_eq!(instances[0].key.checkout, worktree);
    assert!(
        (world.ports.first..=world.ports.last).contains(&instances[0].port),
        "the port is outside the range of the test: {instances:?}"
    );
    let primary = InstanceKey {
        checkout: world.root()?,
        ..instances[0].key.clone()
    };
    assert_ne!(instances[0].id, primary.id());
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn up_mismatch_returns_code_mismatch_and_hints() -> TestResult {
    let world = World::new()?;
    // A live process stands in for the supervisor, so the instance counts as running.
    let supervisor = KillOnDrop(StdCommand::new("sleep").arg("60").spawn()?);
    let before = world.put_web(InstanceState::Ready, Some(supervisor.0.id()))?;
    let client = world.client().await?;

    let (is_error, env) = call(&client, "up", json!({"services": ["web"]})).await?;
    assert!(is_error, "{env}");
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "mismatch");
    assert_eq!(env["exit_code"], 10);
    assert_eq!(
        env["error"]["hint_commands"],
        json!(["timeshare up web --shared", "timeshare up web --here"])
    );
    // Nothing was started.
    let instances = world.store().instances()?;
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].id, before.id);
    assert_eq!(instances[0].state, InstanceState::Ready);
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn logs_strips_ansi() -> TestResult {
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    fs::create_dir_all(inst.log_path.parent().ok_or("the log path has no parent")?)?;
    fs::write(&inst.log_path, "plain\n\x1b[31mred\x1b[0m\n")?;
    let client = world.client().await?;

    let (is_error, env) = call(&client, "logs", json!({"service": "web"})).await?;
    assert!(!is_error, "{env}");
    assert_eq!(env["data"]["lines"], json!(["plain", "red"]));
    let (_, raw) = call(
        &client,
        "logs",
        json!({"service": "web", "raw": true, "lines": 5000}),
    )
    .await?;
    assert_eq!(raw["data"]["lines"], json!(["plain", "\x1b[31mred\x1b[0m"]));
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn domain_error_is_tool_error_not_protocol_error() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    let (is_error, env) = call(&client, "logs", json!({"service": "nosuch"})).await?;
    assert!(is_error);
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "not_found");
    assert_eq!(env["exit_code"], 17);
    assert!(
        env["error"]["message"]
            .as_str()
            .ok_or("the error message is not a string")?
            .contains("nosuch")
    );
    let (is_error, env) = call(&client, "hold", json!({"minutes": 61})).await?;
    assert!(is_error);
    assert_eq!(env["code"], "usage");
    assert_eq!(env["exit_code"], 2);
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn usage_errors_and_a_bad_mode_are_tool_errors() -> TestResult {
    let world = World::new()?;
    let client = world.client().await?;
    for (tool, message) in [
        ("leave", "give services or all"),
        ("note", "give text or clear"),
    ] {
        let (is_error, env) = call(&client, tool, json!({})).await?;
        assert!(is_error, "{tool}: {env}");
        assert_eq!(env["code"], "usage", "{tool}");
        assert_eq!(env["error"]["message"], message, "{tool}");
    }
    let (is_error, env) = call(&client, "leave", json!({"services": ["web"], "all": true})).await?;
    assert!(is_error);
    assert_eq!(env["error"]["message"], "give services or all, not both");
    let (is_error, env) = call(&client, "note", json!({"text": "hi", "clear": true})).await?;
    assert!(is_error);
    assert_eq!(env["error"]["message"], "give text or clear, not both");

    let bogus = call_raw(&client, "up", json!({"mode": "bogus"})).await??;
    assert_eq!(bogus.is_error, Some(true), "{bogus:?}");
    let [ContentBlock::Text(text)] = bogus.content.as_slice() else {
        return Err(format!("expected one text content: {bogus:?}").into());
    };
    assert!(
        text.text.contains("mode"),
        "the message names `mode`: {text:?}"
    );
    // The server is still there.
    let (is_error, _) = call(&client, "ls", json!({})).await?;
    assert!(!is_error);
    client.cancel().await?;
    Ok(())
}

/// Reads stdout lines into `lines` up to and including the response with `id`.
#[track_caller]
fn read_until_id(stdout: &mut impl BufRead, id: u64, lines: &mut Vec<String>) -> TestResult {
    loop {
        let mut line = String::new();
        assert_ne!(stdout.read_line(&mut line)?, 0, "server closed stdout");
        let done = serde_json::from_str::<Value>(&line).is_ok_and(|v| v["id"] == id);
        lines.push(line);
        if done {
            return Ok(());
        }
    }
}

#[test]
fn stdout_carries_only_jsonrpc() -> TestResult {
    let world = World::new()?;
    let mut cmd = world.server(world.repo.path());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut server = KillOnDrop(cmd.spawn()?);
    let mut stdin = server
        .0
        .stdin
        .take()
        .ok_or("the server has no stdin pipe")?;
    let mut stdout = BufReader::new(
        server
            .0
            .stdout
            .take()
            .ok_or("the server has no stdout pipe")?,
    );
    let mut lines = Vec::new();
    let requests = [
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "0"}
            }
        }),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "doctor", "arguments": {}}
        }),
    ];
    for (n, request) in (1..).zip(requests) {
        writeln!(stdin, "{request}")?;
        read_until_id(&mut stdout, n, &mut lines)?;
        if n == 1 {
            let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            writeln!(stdin, "{initialized}")?;
        }
    }
    drop(stdin);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest)?;
    lines.extend(rest.lines().map(str::to_owned));

    for line in &lines {
        let msg: Value =
            serde_json::from_str(line).map_err(|e| format!("not JSON ({e}): {line:?}"))?;
        assert_eq!(msg["jsonrpc"], "2.0", "{line}");
    }
    assert_eq!(lines.len(), 3, "{lines:?}");
    let status = server.0.wait()?;
    assert!(status.success(), "{status}");
    Ok(())
}
