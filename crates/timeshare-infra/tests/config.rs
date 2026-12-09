mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use timeshare_app::config::{ProjectConfig, ReadyOverride, Toggle};
use timeshare_app::ports::config::{ConfigError, ConfigLoader, GuardConfig, LoadedConfig};
use timeshare_app::ports::git::{CheckoutInfo, GitError, GitInfo};
use timeshare_app::runtime::GuardFacts;
use timeshare_app::testing::{FakeGit, TestResult, expect_err};
use timeshare_domain::ids::{CapabilityName, ServiceName, VariantName};
use timeshare_domain::resolution::Mode;
use timeshare_infra::{GitCli, TomlConfigLoader, json_schema};
use timeshare_runtimes::default_registry;

fn checkout(root: &Path) -> CheckoutInfo {
    CheckoutInfo {
        root: root.to_path_buf(),
        common_dir: Some(root.join(".git")),
        is_primary: true,
        branch: Some("main".into()),
        head: Some("abc".into()),
        dirty: false,
    }
}

fn loader_for(root: &Path) -> TomlConfigLoader {
    let git = FakeGit::default();
    git.set(root, checkout(root));
    TomlConfigLoader::new(Arc::new(git))
}

fn load_at(root: &Path, cwd: &Path) -> Result<Option<LoadedConfig>, ConfigError> {
    loader_for(root).load(cwd, &default_registry())
}

#[track_caller]
fn project(files: &[(&str, &str)]) -> TestResult<TempDir> {
    let dir = tempfile::tempdir()?;
    for (name, text) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
        fs::write(path, text)?;
    }
    Ok(dir)
}

/// The outer result is the test's own failure (no config found); the inner one is the loader's.
#[track_caller]
fn load_project(dir: &TempDir) -> TestResult<Result<ProjectConfig, ConfigError>> {
    Ok(match load_at(dir.path(), dir.path()) {
        Ok(found) => Ok(found.ok_or("a config")?.config),
        Err(e) => Err(e),
    })
}

#[track_caller]
fn load_text(text: &str) -> TestResult<Result<ProjectConfig, ConfigError>> {
    load_project(&project(&[("timeshare.toml", text)])?)
}

#[track_caller]
fn err_of(text: &str) -> TestResult<ConfigError> {
    load_text(text)?.map_or_else(Ok, |_| Err("config must be rejected".into()))
}

fn svc(name: &str) -> ServiceName {
    ServiceName(name.into())
}

fn variant(name: &str) -> VariantName {
    VariantName(name.into())
}

fn cap(name: &str) -> CapabilityName {
    CapabilityName(name.into())
}

/// A valid config that ends inside `[services.api]`, so extra lines extend that service.
const BASE: &str = r#"name = "p"

[services.api]
runtime = "command"
cmd = ["run", "{port}"]
"#;

fn with_api(extra: &str) -> String {
    format!("{BASE}{extra}\n")
}

#[track_caller]
fn assert_rejected(text: &str, key: &str, message: &str) -> TestResult {
    let err = err_of(text)?;
    assert_eq!(err.key.as_deref(), Some(key), "{err}");
    assert!(err.message.contains(message), "{err}");
    Ok(())
}

#[track_caller]
fn example(name: &str) -> TestResult<PathBuf> {
    // The loader works on canonical paths, so the expected ones must be canonical too.
    Ok(fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples")
            .join(name),
    )?)
}

#[track_caller]
fn load_example(name: &str) -> TestResult<LoadedConfig> {
    let root = example(name)?;
    Ok(load_at(&root, &root)?.ok_or("example config")?)
}

#[test]
fn loads_generic_example() -> TestResult {
    let loaded = load_example("generic")?;
    let config = loaded.config;
    assert_eq!(config.name, "my-app");
    assert_eq!(config.root, example("generic")?);
    assert_eq!(loaded.checkout.root, example("generic")?);

    assert_eq!(config.capabilities.len(), 2);
    assert_eq!(config.capabilities[&cap("payments-sandbox")].decl.limit, 1);
    assert_eq!(config.capabilities[&cap("mail-relay")].decl.limit, 3);
    assert_eq!(
        config.capabilities[&cap("payments-sandbox")]
            .description
            .as_deref(),
        Some("Vendor allows one webhook listener per key")
    );

    let api = &config.services[&svc("api")];
    assert_eq!(api.runtime, "dotnet");
    assert_eq!(api.preferred_port, Some(5000));
    assert_eq!(api.max_instances, Some(2));
    assert_eq!(api.linger, Some(Duration::from_secs(600)));
    assert_eq!(api.guard, ["scripts/launch-dev.sh"]);
    assert_eq!(
        api.ready,
        Some(ReadyOverride {
            http: Some("/health".into()),
            ..ReadyOverride::default()
        })
    );
    assert_eq!(
        api.capabilities,
        [cap("payments-sandbox"), cap("mail-relay")]
    );
    assert_eq!(
        api.without[&cap("payments-sandbox")],
        Toggle {
            env: [("Payments__Enabled".to_owned(), "false".to_owned())].into(),
            args: vec![],
        }
    );
    assert_eq!(api.without[&cap("mail-relay")].args, ["--no-mail"]);
    assert_eq!(api.entry["project"], "src/Api");
    assert_eq!(api.entry["watch"], true);
    assert!(!api.entry.contains_key("runtime"));
    assert!(api.enabled && api.respect_gitignore);

    let web = &config.services[&svc("web")];
    assert_eq!(web.depends_on, [svc("api")]);
    assert_eq!(web.env["API_URL"], "{services.api.url}");
    assert_eq!(web.entry["port_arg"], "--port");

    let docs = &config.services[&svc("docs")];
    assert_eq!(docs.entry["cmd"][3], "{port}");

    assert_eq!(
        config.profiles["default"].services,
        [svc("api"), svc("web")]
    );
    assert_eq!(config.profiles["default"].mode, Mode::Here);
    assert_eq!(config.profiles["front"].mode, Mode::Auto);
    Ok(())
}

#[test]
fn loads_dotnet_vite_example() -> TestResult {
    let config = load_example("dotnet-vite")?.config;
    assert_eq!(config.name, "webapp");
    assert_eq!(config.capabilities[&cap("upstream")].decl.limit, 1);

    let api = &config.services[&svc("api")];
    assert_eq!(api.scheme.as_deref(), Some("https"));
    assert_eq!(api.preferred_port, Some(7078));
    assert_eq!(
        api.env["DataProtection__KeyPath"],
        "{state_dir}/data-protection-keys"
    );
    assert_eq!(
        api.ready,
        Some(ReadyOverride {
            http: Some("/health".into()),
            tcp: false,
            timeout_s: Some(180),
            insecure_tls: Some(true),
        })
    );
    assert_eq!(
        api.without[&cap("upstream")].env["Upstream__Instance__Enabled"],
        "false"
    );

    let web = &config.services[&svc("web")];
    assert_eq!(web.args, ["--strictPort"]);
    assert_eq!(web.depends_on, [svc("api")]);
    assert_eq!(web.entry["dir"], "src/frontend/webapp-web");
    assert_eq!(config.profiles["default"].mode, Mode::Here);
    Ok(())
}

#[test]
fn local_overrides_merge_and_disable() -> TestResult {
    let dir = project(&[
        (
            "timeshare.toml",
            r#"name = "p"

[services.api]
runtime = "command"
cmd = ["run", "{port}"]
preferred_port = 5000
env = { A = "1", B = "2" }
guard = ["scripts/a.sh"]

[services.web]
runtime = "command"
cmd = ["web"]
"#,
        ),
        (
            "timeshare.local.toml",
            r#"[services.api]
preferred_port = 5100
env = { B = "local", C = "3" }
guard = ["scripts/b.sh"]
cmd = ["run", "--p", "{port}"]

[services.web]
enabled = false

[services.extra]
runtime = "command"
cmd = ["extra"]
"#,
        ),
    ])?;
    let config = load_project(&dir)??;
    let api = &config.services[&svc("api")];
    assert_eq!(api.preferred_port, Some(5100));
    assert_eq!(api.env["A"], "1");
    assert_eq!(api.env["B"], "local");
    assert_eq!(api.env["C"], "3");
    assert_eq!(api.guard, ["scripts/b.sh"]);
    assert_eq!(
        api.entry["cmd"],
        serde_json::json!(["run", "--p", "{port}"])
    );
    assert!(!config.services[&svc("web")].enabled);
    assert!(config.services[&svc("extra")].enabled);
    Ok(())
}

#[test]
fn disabled_service_keeps_its_port_free() -> TestResult {
    let dir = project(&[
        (
            "timeshare.toml",
            &format!(
                "{BASE}preferred_port = 5000\n[services.b]\nruntime = \"command\"\ncmd = [\"b\"]\npreferred_port = 5000\n"
            ),
        ),
        ("timeshare.local.toml", "[services.b]\nenabled = false\n"),
    ])?;
    assert!(load_project(&dir)?.is_ok());
    Ok(())
}

#[test]
fn discovers_from_subdir() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE), ("src/deep/readme.txt", "x")])?;
    let cwd = dir.path().join("src/deep");
    let loaded = load_at(dir.path(), &cwd)?.ok_or("a config")?;
    assert_eq!(loaded.config.root, dir.path());
    assert_eq!(loaded.checkout.root, dir.path());
    Ok(())
}

#[test]
fn nearest_config_wins_and_root_is_its_dir() -> TestResult {
    let dir = project(&[
        ("timeshare.toml", BASE),
        (
            "apps/one/timeshare.toml",
            &BASE.replace("\"p\"", "\"inner\""),
        ),
    ])?;
    let cwd = dir.path().join("apps/one");
    let loaded = load_at(dir.path(), &cwd)?.ok_or("a config")?;
    assert_eq!(loaded.config.name, "inner");
    assert_eq!(loaded.config.root, cwd);
    assert_eq!(loaded.checkout.root, dir.path());
    Ok(())
}

#[test]
fn none_outside_project() -> TestResult {
    let dir = project(&[("src/a.txt", "x")])?;
    assert_eq!(load_at(dir.path(), &dir.path().join("src")), Ok(None));
    let outside = project(&[("a.txt", "x")])?;
    assert_eq!(load_at(dir.path(), outside.path()), Ok(None));
    Ok(())
}

#[test]
fn non_git_project_uses_config_dir_as_checkout() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE), ("src/a.txt", "x")])?;
    let loaded = TomlConfigLoader::new(Arc::new(FakeGit::default()))
        .load(&dir.path().join("src"), &default_registry())?
        .ok_or("a config")?;
    assert_eq!(loaded.config.root, dir.path());
    assert_eq!(
        loaded.checkout,
        CheckoutInfo {
            root: dir.path().to_path_buf(),
            common_dir: None,
            is_primary: true,
            branch: None,
            head: None,
            dirty: false,
        }
    );
    Ok(())
}

#[test]
fn config_above_the_checkout_root_is_not_found() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE), ("inner/a.txt", "x")])?;
    let inner = dir.path().join("inner");
    assert_eq!(load_at(&inner, &inner), Ok(None));
    Ok(())
}

#[test]
fn defaults_apply() -> TestResult {
    let config = load_text(BASE)??;
    let api = &config.services[&svc("api")];
    assert!(api.enabled && api.respect_gitignore);
    assert_eq!(api.linger, None);
    assert_eq!(api.preferred_port, None);
    assert!(api.ready.is_none() && api.guard.is_empty());
    let config = load_text(&format!(
        "{BASE}linger = \"90s\"\nrespect_gitignore = false\ninputs = [\"src/**\"]\ninput_groups = {{ db = [\"migrations/**\"] }}\nscheme = \"https\"\nargs = [\"--x\"]\n\n[capabilities.c]\n[profiles.p]\nservices = [\"api\"]\n"
    ))??;
    let api = &config.services[&svc("api")];
    assert_eq!(api.linger, Some(Duration::from_secs(90)));
    assert!(!api.respect_gitignore);
    assert_eq!(api.inputs, ["src/**"]);
    assert_eq!(api.input_groups["db"], ["migrations/**"]);
    assert_eq!(config.capabilities[&cap("c")].decl.limit, 1);
    assert_eq!(config.profiles["p"].mode, Mode::Here);
    Ok(())
}

#[test]
fn error_names_file_and_key() -> TestResult {
    let err = err_of(&with_api("linger = \"10x\""))?;
    assert_eq!(err.key.as_deref(), Some("services.api.linger"));
    assert_eq!(err.message, "invalid duration \"10x\"");
    assert!(
        err.file
            .ok_or("the error names no file")?
            .ends_with("timeshare.toml")
    );
    Ok(())
}

#[test]
fn error_names_the_local_file_for_keys_it_set() -> TestResult {
    let dir = project(&[
        ("timeshare.toml", BASE),
        ("timeshare.local.toml", "[services.api]\nlinger = \"10x\"\n"),
    ])?;
    let err = expect_err(load_project(&dir)?)?;
    assert_eq!(err.file, Some(dir.path().join("timeshare.local.toml")));
    assert_eq!(err.key.as_deref(), Some("services.api.linger"));

    let dir = project(&[
        ("timeshare.toml", &with_api("linger = \"10x\"")),
        (
            "timeshare.local.toml",
            "[services.api]\npreferred_port = 5100\n",
        ),
    ])?;
    let err = expect_err(load_project(&dir)?)?;
    assert_eq!(err.file, Some(dir.path().join("timeshare.toml")));
    Ok(())
}

#[test]
fn syntax_errors_name_the_file() -> TestResult {
    let dir = project(&[
        ("timeshare.toml", BASE),
        ("timeshare.local.toml", "[services.api\n"),
    ])?;
    let err = expect_err(load_project(&dir)?)?;
    assert_eq!(err.file, Some(dir.path().join("timeshare.local.toml")));
    assert!(err.key.is_none());
    Ok(())
}

#[test]
fn rejects_unknown_top_level_key() -> TestResult {
    assert_rejected(&format!("bogus = 1\n{BASE}"), "bogus", "unknown key")?;
    Ok(())
}

#[test]
fn rejects_missing_or_bad_name() -> TestResult {
    let err = err_of("[services.api]\nruntime = \"command\"\ncmd = [\"x\"]\n")?;
    assert_eq!(err.message, "missing key 'name'");
    assert_rejected(&BASE.replace("\"p\"", "\"a b\""), "name", "letters, digits")?;
    Ok(())
}

#[test]
fn rejects_unknown_runtime() -> TestResult {
    assert_rejected(
        &BASE.replace("\"command\"", "\"cobol\""),
        "services.api.runtime",
        "unknown runtime \"cobol\" (known: command, dotnet, npm)",
    )?;
    let err = err_of("name = \"p\"\n[services.api]\ncmd = [\"x\"]\n")?;
    assert_eq!(err.message, "missing key 'runtime'");
    assert_eq!(err.key.as_deref(), Some("services.api"));
    Ok(())
}

#[test]
fn rejects_runtime_keys_that_fail_the_adapter() -> TestResult {
    assert_rejected(
        &with_api("bogus = 1"),
        "services.api.bogus",
        "unknown key 'bogus'",
    )?;
    assert_rejected(
        "name = \"p\"\n[services.api]\nruntime = \"command\"\n",
        "services.api",
        "missing key 'cmd'",
    )?;
    assert_rejected(
        &BASE.replace("[\"run\", \"{port}\"]", "\"run\""),
        "services.api.cmd",
        "must be a list of strings",
    )?;
    Ok(())
}

#[test]
fn rejects_unknown_service_dependency() -> TestResult {
    assert_rejected(
        &with_api("depends_on = [\"ghost\"]"),
        "services.api.depends_on",
        "unknown service \"ghost\"",
    )?;
    Ok(())
}

#[test]
fn rejects_dependency_cycle() -> TestResult {
    let text = format!(
        "{BASE}depends_on = [\"b\"]\n[services.b]\nruntime = \"command\"\ncmd = [\"b\"]\ndepends_on = [\"api\"]\n"
    );
    let err = err_of(&text)?;
    assert_eq!(err.key.as_deref(), Some("services.api.depends_on"));
    assert_eq!(err.message, "dependency cycle among services: api, b");
    assert_rejected(
        &with_api("depends_on = [\"api\"]"),
        "services.api.depends_on",
        "cycle",
    )?;
    Ok(())
}

#[test]
fn start_order_is_read() -> TestResult {
    let config = load_text(&with_api("start_order = 2"))?.map_err(|e| e.to_string())?;
    assert_eq!(
        config.services.get(&svc("api")).ok_or("api")?.start_order,
        Some(2)
    );
    let config = load_text(&with_api(""))?.map_err(|e| e.to_string())?;
    assert_eq!(
        config.services.get(&svc("api")).ok_or("api")?.start_order,
        None
    );
    Ok(())
}

#[test]
fn start_order_rejects_bad_values() -> TestResult {
    for value in ["-1", "65536", "\"2\"", "1.5"] {
        let err = err_of(&with_api(&format!("start_order = {value}")))?;
        assert_eq!(
            err.key.as_deref(),
            Some("services.api.start_order"),
            "{value}: {err}"
        );
    }
    Ok(())
}

#[test]
fn start_order_that_contradicts_depends_on_is_an_error() -> TestResult {
    let text = |web: u16| {
        format!(
            "{BASE}start_order = 2\n[services.web]\nruntime = \"command\"\ncmd = [\"web\"]\n\
             depends_on = [\"api\"]\nstart_order = {web}\n"
        )
    };
    let err = err_of(&text(1))?;
    assert_eq!(
        err.key.as_deref(),
        Some("services.web.start_order"),
        "{err}"
    );
    assert!(
        err.message.contains("web") && err.message.contains("api"),
        "{err}"
    );
    load_text(&text(2))?.map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn a_variant_cannot_set_start_order() -> TestResult {
    assert_rejected(
        &with_variants("[variants.x.services.api]\nstart_order = 1"),
        "variants.x.services.api.start_order",
        "unknown key (valid keys: env, args, env_file)",
    )
}

#[test]
fn rejects_undeclared_capabilities() -> TestResult {
    assert_rejected(
        &with_api("capabilities = [\"ghost\"]"),
        "services.api.capabilities",
        "undeclared capability \"ghost\"",
    )?;
    assert_rejected(
        &with_api("without.ghost = { env = { A = \"b\" } }"),
        "services.api.without.ghost",
        "undeclared capability \"ghost\"",
    )?;
    Ok(())
}

#[test]
fn rejects_zero_limit_and_unknown_capability_keys() -> TestResult {
    let caps = "\n[capabilities.c]\nlimit = 0\n";
    assert_rejected(
        &format!("{BASE}{caps}"),
        "capabilities.c.limit",
        "must be at least 1",
    )?;
    assert_rejected(
        &format!("{BASE}\n[capabilities.c]\nlimt = 2\n"),
        "capabilities.c.limt",
        "unknown key",
    )?;
    Ok(())
}

#[test]
fn rejects_unknown_template_variable() -> TestResult {
    assert_rejected(
        &with_api("env = { A = \"{prot}\" }"),
        "services.api.env.A",
        "unknown template variable `prot`",
    )?;
    assert_rejected(
        &with_api("args = [\"--p\", \"{nope}\"]"),
        "services.api.args.1",
        "unknown template variable `nope`",
    )?;
    assert_rejected(
        &with_api("capabilities = [\"c\"]\nwithout.c = { args = [\"{nope}\"] }\n[capabilities.c]"),
        "services.api.without.c.args.0",
        "unknown template variable `nope`",
    )?;
    Ok(())
}

#[test]
fn accepts_known_template_variables() -> TestResult {
    let text = format!(
        "{BASE}env = {{ A = \"{{url}} {{scheme}} {{checkout}} {{state_dir}} {{{{literal}}}}\" }}\n"
    );
    assert!(load_text(&text)?.is_ok());
    Ok(())
}

#[test]
fn rejects_template_service_outside_depends_on() -> TestResult {
    let text = format!(
        "{BASE}env = {{ A = \"{{services.b.url}}\" }}\n[services.b]\nruntime = \"command\"\ncmd = [\"b\"]\n"
    );
    assert_rejected(&text, "services.api.env.A", "not in depends_on")?;
    let ok = text.replace("env =", "depends_on = [\"b\"]\nenv =");
    assert!(load_text(&ok)?.is_ok());
    assert_rejected(
        &with_api("env = { A = \"{services.zzz.port}\" }"),
        "services.api.env.A",
        "not in depends_on",
    )?;
    Ok(())
}

#[test]
fn rejects_duplicate_preferred_port() -> TestResult {
    let text = format!(
        "{BASE}preferred_port = 5000\n[services.b]\nruntime = \"command\"\ncmd = [\"b\"]\npreferred_port = 5000\n"
    );
    assert_rejected(
        &text,
        "services.b.preferred_port",
        "port 5000 is also the preferred_port of services.api",
    )?;
    Ok(())
}

#[test]
fn rejects_guard_entries_with_whitespace() -> TestResult {
    assert_rejected(
        &with_api("guard = [\"scripts/launch dev.sh --x\"]"),
        "services.api.guard",
        "guard entry \"scripts/launch dev.sh --x\" contains whitespace; list script paths, not commands",
    )?;
    Ok(())
}

#[test]
fn rejects_bad_common_values() -> TestResult {
    assert_rejected(
        &with_api("enabled = \"yes\""),
        "services.api.enabled",
        "must be a boolean",
    )?;
    assert_rejected(
        &with_api("preferred_port = 0"),
        "services.api.preferred_port",
        "1 to 65535",
    )?;
    assert_rejected(
        &with_api("preferred_port = 70000"),
        "services.api.preferred_port",
        "1 to 65535",
    )?;
    assert_rejected(
        &with_api("max_instances = 0"),
        "services.api.max_instances",
        "at least 1",
    )?;
    assert_rejected(
        &with_api("linger = 600"),
        "services.api.linger",
        "duration string",
    )?;
    assert_rejected(
        &with_api("args = [\"--ok\", 1]"),
        "services.api.args.1",
        "must be a string",
    )?;
    assert_rejected(
        &with_api("env = { A = 1 }"),
        "services.api.env.A",
        "must be a string",
    )?;
    assert_rejected(
        &with_api("ready = { htp = \"/\" }"),
        "services.api.ready.htp",
        "unknown key",
    )?;
    assert_rejected(
        &with_api("ready = { timeout_s = 0 }"),
        "services.api.ready.timeout_s",
        "at least 1",
    )?;
    assert_rejected(
        &with_api("ready = { timeout_s = -1 }"),
        "services.api.ready.timeout_s",
        "at least 1",
    )?;
    assert_rejected(
        &with_api("capabilities = [\"c\"]\nwithout.c = { arg = [] }\n[capabilities.c]"),
        "services.api.without.c.arg",
        "unknown key (valid keys: env, args)",
    )?;
    Ok(())
}

#[test]
fn rejects_bad_profiles() -> TestResult {
    let profile = |body: &str| format!("{BASE}\n[profiles.p]\n{body}\n");
    assert_rejected(
        &profile("services = [\"ghost\"]"),
        "profiles.p.services",
        "unknown service \"ghost\"",
    )?;
    assert_rejected(
        &profile("services = [\"api\"]\nmode = \"never\""),
        "profiles.p.mode",
        "here, auto or shared",
    )?;
    assert_rejected(
        &profile("mode = \"here\""),
        "profiles.p",
        "missing key 'services'",
    )?;
    assert_rejected(
        &profile("services = [\"api\"]\nextra = 1"),
        "profiles.p.extra",
        "unknown key",
    )?;
    Ok(())
}

#[test]
fn schema_file_matches_generated() -> TestResult {
    let generated = format!(
        "{}\n",
        serde_json::to_string_pretty(&json_schema(&default_registry()))?
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/timeshare.schema.json");
    if std::env::var("UPDATE_SCHEMA").is_ok_and(|v| v == "1") {
        fs::write(&path, &generated)?;
    }
    let committed = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "schema/timeshare.schema.json is stale; regenerate with: UPDATE_SCHEMA=1 cargo test -p timeshare-infra --test config schema_file_matches_generated"
    );
    Ok(())
}

#[test]
fn schema_and_loader_refuse_port_arg_together_with_port_env() -> TestResult {
    let schema = json_schema(&default_registry());
    let validator = jsonschema::draft202012::new(&schema)?;
    let web = |extra: &str| {
        format!("name = \"p\"\n\n[services.web]\nruntime = \"npm\"\ndir = \"web\"\n{extra}")
    };
    for one in ["", "port_arg = \"--port\"\n", "port_env = \"APP_PORT\"\n"] {
        let doc: serde_json::Value = toml::from_str(&web(one))?;
        assert!(validator.is_valid(&doc), "{one}");
    }
    let both = web("port_arg = \"--port\"\nport_env = \"APP_PORT\"\n");
    let doc: serde_json::Value = toml::from_str(&both)?;
    assert!(!validator.is_valid(&doc));
    assert_rejected(&both, "services.web.port_arg", "mutually exclusive")?;
    Ok(())
}

#[test]
fn schema_has_one_variant_per_runtime() -> TestResult {
    let schema = json_schema(&default_registry());
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    let variants = schema["$defs"]["service"]["oneOf"]
        .as_array()
        .ok_or("oneOf is not an array")?;
    let runtimes: Vec<_> = variants
        .iter()
        .map(|v| v["properties"]["runtime"]["const"].as_str())
        .collect::<Option<_>>()
        .ok_or("a runtime const is not a string")?;
    assert_eq!(runtimes, ["command", "dotnet", "npm"]);
    let npm = variants
        .iter()
        .find(|v| v["properties"]["runtime"]["const"] == "npm")
        .ok_or("no npm variant")?;
    assert_eq!(npm["additionalProperties"], false);
    assert_eq!(npm["required"], serde_json::json!(["runtime", "dir"]));
    for key in ["dir", "port_arg", "linger", "depends_on", "input_groups"] {
        assert!(npm["properties"].get(key).is_some(), "{key}");
    }
    assert_eq!(schema["additionalProperties"], false);
    Ok(())
}

#[test]
fn rejects_scheme_other_than_http_or_https() -> TestResult {
    assert_rejected(
        &with_api("scheme = \"ftp\""),
        "services.api.scheme",
        "\"http\" or \"https\"",
    )?;
    assert!(load_text(&with_api("scheme = \"http\""))?.is_ok());
    Ok(())
}

#[test]
fn rejects_without_for_a_capability_the_service_does_not_list() -> TestResult {
    let text = format!("{BASE}without.c = {{ env = {{ A = \"b\" }} }}\n[capabilities.c]\n");
    assert_rejected(
        &text,
        "services.api.without.c",
        "does not list capability \"c\"",
    )?;
    Ok(())
}

#[test]
fn rejects_invalid_names() -> TestResult {
    assert_rejected(
        &BASE.replace("[services.api]", "[services.\"a.b\"]"),
        "services.a.b",
        "invalid name \"a.b\"",
    )?;
    assert_rejected(
        &format!("{BASE}\n[capabilities.\"bad name\"]\n"),
        "capabilities.bad name",
        "invalid name",
    )?;
    Ok(())
}

#[test]
fn entry_template_unknown_var_errors() -> TestResult {
    assert_rejected(
        &BASE.replace("{port}", "{prot}"),
        "services.api.cmd.1",
        "unknown template variable `prot`",
    )?;
    let nested = "name = \"p\"\n[services.api]\nruntime = \"command\"\ncmd = [\"x\"]\ncolor_env = { A = \"{nope}\" }\n";
    assert_rejected(
        nested,
        "services.api.color_env.A",
        "unknown template variable `nope`",
    )?;
    Ok(())
}

#[test]
fn entry_template_service_not_in_depends_on_errors() -> TestResult {
    let text = format!(
        "{}[services.web]\nruntime = \"command\"\ncmd = [\"web\"]\n",
        BASE.replace("{port}", "{services.web.url}")
    );
    assert_rejected(&text, "services.api.cmd.1", "not in depends_on")?;
    let ok = text.replace("cmd = [\"run\"", "depends_on = [\"web\"]\ncmd = [\"run\"");
    assert!(load_text(&ok)?.is_ok());
    Ok(())
}

#[test]
fn runtime_error_from_a_local_key_names_the_local_file() -> TestResult {
    let dir = project(&[
        ("timeshare.toml", BASE),
        ("timeshare.local.toml", "[services.api]\nbogus = 1\n"),
    ])?;
    let err = expect_err(load_project(&dir)?)?;
    assert_eq!(err.file, Some(dir.path().join("timeshare.local.toml")));
    assert_eq!(err.key.as_deref(), Some("services.api.bogus"));
    Ok(())
}

struct BrokenCheckout;

impl GitInfo for BrokenCheckout {
    fn checkout(&self, _: &Path) -> Result<CheckoutInfo, GitError> {
        Err(GitError::Failed("permission denied".into()))
    }
    fn root(&self, dir: &Path) -> Result<Option<PathBuf>, GitError> {
        self.checkout(dir).map(|c| Some(c.root))
    }
}

#[test]
fn checkout_failure_other_than_not_a_repo_is_an_error() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE)])?;
    let loader = TomlConfigLoader::new(Arc::new(BrokenCheckout));
    let err = expect_err(loader.load(dir.path(), &default_registry()))?;
    assert_eq!(err.message, "git failed: permission denied");
    Ok(())
}

#[test]
fn examples_validate_against_the_committed_schema() -> TestResult {
    let schema_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/timeshare.schema.json");
    let schema: serde_json::Value = serde_json::from_str(&fs::read_to_string(schema_path)?)?;
    let validator = jsonschema::draft202012::new(&schema)?;
    for name in ["generic", "dotnet-vite"] {
        let text = fs::read_to_string(example(name)?.join("timeshare.toml"))?;
        let doc: serde_json::Value = toml::from_str(&text)?;
        assert!(validator.is_valid(&doc), "{name}");
    }
    let bad: serde_json::Value = toml::from_str(&with_api("bogus = 1"))?;
    assert!(!validator.is_valid(&bad));
    let bad_scheme: serde_json::Value = toml::from_str(&with_api("scheme = \"ftp\""))?;
    assert!(!validator.is_valid(&bad_scheme));
    Ok(())
}

#[test]
fn symlinked_cwd_resolves_to_the_canonical_checkout() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE), ("src/a.txt", "x")])?;
    common::git(dir.path(), &["init", "-q", "-b", "main"])?;
    let canonical = fs::canonicalize(dir.path())?;
    let links = tempfile::tempdir()?;
    let link = links.path().join("link");
    symlink(&canonical, &link)?;
    let loaded = TomlConfigLoader::new(Arc::new(GitCli))
        .load(&link.join("src"), &default_registry())?
        .ok_or("a config")?;
    assert_eq!(loaded.config.root, canonical);
    assert_eq!(loaded.checkout.root, canonical);
    Ok(())
}

#[test]
fn generic_example_loads_through_the_real_git() -> TestResult {
    let dir = project(&[])?;
    fs::copy(
        example("generic")?.join("timeshare.toml"),
        dir.path().join("timeshare.toml"),
    )?;
    common::git(dir.path(), &["init", "-q", "-b", "main"])?;
    let canonical = fs::canonicalize(dir.path())?;
    let loaded = TomlConfigLoader::new(Arc::new(GitCli))
        .load(dir.path(), &default_registry())?
        .ok_or("a config")?;
    assert_eq!(loaded.config.name, "my-app");
    assert_eq!(loaded.config.root, canonical);
    assert_eq!(
        loaded.checkout,
        CheckoutInfo {
            root: canonical.clone(),
            common_dir: Some(canonical.join(".git")),
            is_primary: true,
            branch: Some("main".into()),
            head: None,
            dirty: true,
        }
    );
    Ok(())
}

#[test]
fn rejects_an_input_group_named_other() -> TestResult {
    assert_rejected(
        &with_api("input_groups = { other = [\"src/**\"] }"),
        "services.api.input_groups.other",
        "`other` is reserved",
    )?;
    Ok(())
}

#[test]
fn rejects_an_input_group_named_config() -> TestResult {
    assert_rejected(
        &with_api("input_groups = { config = [\"timeshare.toml\"] }"),
        "services.api.input_groups.config",
        "`config` is reserved",
    )?;
    Ok(())
}

/// Knows only the root: `checkout` (which runs `git status`) must not be called.
struct RootOnly(Option<PathBuf>);

impl GitInfo for RootOnly {
    #[expect(
        clippy::panic,
        reason = "the test fails when the guard path calls this method"
    )]
    fn checkout(&self, _: &Path) -> Result<CheckoutInfo, GitError> {
        panic!("the guard path must not read the full checkout");
    }
    fn root(&self, _: &Path) -> Result<Option<PathBuf>, GitError> {
        Ok(self.0.clone())
    }
}

#[test]
fn load_for_guard_needs_only_the_root_and_matches_load() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE), ("src/a.txt", "x")])?;
    let canonical = fs::canonicalize(dir.path())?;
    let guard = TomlConfigLoader::new(Arc::new(RootOnly(Some(canonical.clone()))))
        .load_for_guard(&dir.path().join("src"), &default_registry())?
        .ok_or("a config")?;
    let full = load_at(&canonical, &canonical.join("src"))?.ok_or("a config")?;
    assert_eq!(guard.config, full.config);

    // The walk stops at the root: a config above it does not count.
    let inner = canonical.join("src");
    let none = TomlConfigLoader::new(Arc::new(RootOnly(Some(inner.clone()))))
        .load_for_guard(&inner, &default_registry())?;
    assert_eq!(none, None);
    Ok(())
}

const WEB: &str = r#"name = "p"

[services.web]
runtime = "npm"
dir = "web"

[services.api]
runtime = "command"
cmd = ["run", "{port}"]
"#;

/// The guard config of `dir`, loaded without a git call.
#[track_caller]
fn guard_of(dir: &TempDir) -> TestResult<GuardConfig> {
    let canonical = fs::canonicalize(dir.path())?;
    let loader = TomlConfigLoader::new(Arc::new(RootOnly(Some(canonical))));
    Ok(loader
        .load_for_guard(dir.path(), &default_registry())?
        .ok_or("a config")?)
}

fn facts_of(guard: &GuardConfig, service: &str) -> Option<GuardFacts> {
    guard.facts.get(&ServiceName(service.into())).cloned()
}

fn body(text: &str) -> GuardFacts {
    GuardFacts {
        script_body: Some(text.into()),
    }
}

#[test]
fn load_for_guard_reads_the_script_body() -> TestResult {
    let dir = project(&[
        ("timeshare.toml", WEB),
        (
            "web/package.json",
            r#"{"name": "web", "scripts": {"dev": "vite --port 5173", "build": "vite build"}}"#,
        ),
    ])?;

    let guard = guard_of(&dir)?;

    assert_eq!(facts_of(&guard, "web"), Some(body("vite --port 5173")));
    // A runtime without a script file has no facts.
    assert_eq!(facts_of(&guard, "api"), None);
    Ok(())
}

#[test]
fn load_for_guard_reads_the_script_that_the_service_names() -> TestResult {
    let text = WEB.replace("dir = \"web\"", "dir = \"web\"\nscript = \"serve\"");
    let dir = project(&[
        ("timeshare.toml", &text),
        (
            "web/package.json",
            r#"{"scripts": {"dev": "a", "serve": "vite"}}"#,
        ),
    ])?;

    assert_eq!(facts_of(&guard_of(&dir)?, "web"), Some(body("vite")));
    Ok(())
}

#[test]
fn a_broken_package_json_gives_no_body_and_no_error() -> TestResult {
    let huge = format!(
        r#"{{"scripts": {{"dev": "vite"}}, "pad": "{}"}}"#,
        "x".repeat(2 << 20)
    );
    for (label, text) in [
        ("not json", "{"),
        ("empty", ""),
        ("no scripts", r#"{"name": "web"}"#),
        ("no such script", r#"{"scripts": {"build": "x"}}"#),
        (
            "script is not a string",
            r#"{"scripts": {"dev": ["vite"]}}"#,
        ),
        ("scripts is not an object", r#"{"scripts": "vite"}"#),
        ("too big", huge.as_str()),
    ] {
        let dir = project(&[("timeshare.toml", WEB), ("web/package.json", text)])?;
        let guard = guard_of(&dir)?;
        assert_eq!(
            facts_of(&guard, "web"),
            Some(GuardFacts::default()),
            "{label}"
        );
    }
    Ok(())
}

#[test]
fn a_missing_or_odd_package_json_gives_no_body_and_no_error() -> TestResult {
    let missing = project(&[("timeshare.toml", WEB)])?;
    assert_eq!(
        facts_of(&guard_of(&missing)?, "web"),
        Some(GuardFacts::default())
    );

    let a_directory = project(&[("timeshare.toml", WEB), ("web/package.json/x", "")])?;
    assert_eq!(
        facts_of(&guard_of(&a_directory)?, "web"),
        Some(GuardFacts::default())
    );

    let outside = project(&[
        ("timeshare.toml", WEB),
        ("real.json", r#"{"scripts": {"dev": "vite"}}"#),
    ])?;
    fs::create_dir_all(outside.path().join("web"))?;
    symlink(
        outside.path().join("real.json"),
        outside.path().join("web/package.json"),
    )?;
    assert_eq!(facts_of(&guard_of(&outside)?, "web"), Some(body("vite")));
    Ok(())
}

#[test]
fn a_disabled_service_has_no_facts() -> TestResult {
    let text = WEB.replace("dir = \"web\"", "dir = \"web\"\nenabled = false");
    let dir = project(&[
        ("timeshare.toml", &text),
        ("web/package.json", r#"{"scripts": {"dev": "vite"}}"#),
    ])?;

    assert_eq!(facts_of(&guard_of(&dir)?, "web"), None);
    Ok(())
}

#[test]
fn git_cli_root_matches_checkout_root() -> TestResult {
    let dir = project(&[("timeshare.toml", BASE), ("src/a.txt", "x")])?;
    common::git(dir.path(), &["init", "-q", "-b", "main"])?;
    let sub = dir.path().join("src");
    assert_eq!(GitCli.root(&sub)?, Some(GitCli.checkout(&sub)?.root));
    let outside = tempfile::tempdir()?;
    assert_eq!(GitCli.checkout(outside.path()), Err(GitError::NotARepo));
    assert_eq!(GitCli.root(outside.path())?, None);
    Ok(())
}

/// `BASE` (service `api`) followed by `extra`, which starts its own tables.
fn with_variants(extra: &str) -> String {
    format!("{BASE}\n{extra}\n")
}

const TESTDB: &str = r#"
[variants.testdb]
linger = "1m"

[variants.testdb.services.api]
args = ["--no-launch-profile"]
env_file = "~/.config/rota/testdb.env"

[variants.testdb.services.api.env]
ArventoImportWorker__Enabled = "false"
"#;

#[test]
fn loads_a_variant() -> TestResult {
    let config = load_text(&with_variants(TESTDB))?.map_err(|e| e.to_string())?;
    let testdb = &config.variants[&variant("testdb")];
    assert_eq!(testdb.linger, Some(Duration::from_secs(60)));
    let api = &testdb.services[&svc("api")];
    assert_eq!(api.args, ["--no-launch-profile"]);
    assert_eq!(
        api.env_file,
        Some(PathBuf::from("~/.config/rota/testdb.env"))
    );
    assert_eq!(api.env["ArventoImportWorker__Enabled"], "false");
    assert_eq!(config.services[&svc("api")].env_file, None);
    Ok(())
}

#[test]
fn the_inline_env_table_of_a_variant_service_is_the_same_thing() -> TestResult {
    let config = load_text(&with_variants(
        "[variants.v.services.api]\nenv = { A = \"1\" }\n",
    ))?
    .map_err(|e| e.to_string())?;
    let api = &config.variants[&variant("v")].services[&svc("api")];
    assert_eq!(api.env["A"], "1");
    assert!(api.args.is_empty() && api.env_file.is_none());
    Ok(())
}

#[test]
fn a_variant_may_be_only_a_name() -> TestResult {
    let config = load_text(&with_variants("[variants.bare]"))?.map_err(|e| e.to_string())?;
    let bare = &config.variants[&variant("bare")];
    assert_eq!(bare.linger, None);
    assert!(bare.services.is_empty());
    assert!(
        load_text(BASE)?
            .map_err(|e| e.to_string())?
            .variants
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_variant_may_name_a_disabled_service() -> TestResult {
    let text = format!("{BASE}enabled = false\n[variants.v.services.api]\nargs = [\"--x\"]\n");
    let config = load_text(&text)?.map_err(|e| e.to_string())?;
    assert_eq!(
        config.variants[&variant("v")].services[&svc("api")].args,
        ["--x"]
    );
    Ok(())
}

#[test]
fn the_local_file_can_add_a_variant() -> TestResult {
    let dir = project(&[
        ("timeshare.toml", BASE),
        (
            "timeshare.local.toml",
            "[variants.mine]\nlinger = \"30s\"\n[variants.mine.services.api]\nenv_file = \"mine.env\"\n",
        ),
    ])?;
    let config = load_project(&dir)?.map_err(|e| e.to_string())?;
    let mine = &config.variants[&variant("mine")];
    assert_eq!(mine.linger, Some(Duration::from_secs(30)));
    assert_eq!(
        mine.services[&svc("api")].env_file,
        Some(PathBuf::from("mine.env"))
    );
    Ok(())
}

#[test]
fn rejects_bad_variants() -> TestResult {
    assert_rejected(
        &with_variants("[variants.v.services.ghost]\nargs = []"),
        "variants.v.services.ghost",
        "variant \"v\" names service \"ghost\", which the config does not have",
    )?;
    assert_rejected(
        &with_variants("[variants.\"a.b\"]"),
        "variants.a.b",
        "invalid name \"a.b\"",
    )?;
    assert_rejected(
        &with_variants("[variants.v]\nlinger = \"soon\""),
        "variants.v.linger",
        "invalid duration",
    )?;
    assert_rejected(
        &with_variants("[variants.v]\nlinger = 60"),
        "variants.v.linger",
        "duration string",
    )?;
    assert_rejected(
        &with_variants("[variants.v]\nenv = { A = \"1\" }"),
        "variants.v.env",
        "unknown key (valid keys: linger, services)",
    )?;
    assert_rejected(
        &with_variants("[variants.v.services.api]\nlinger = \"1m\""),
        "variants.v.services.api.linger",
        "unknown key (valid keys: env, args, env_file)",
    )?;
    assert_rejected(
        &with_variants("[variants.v.services.api]\nenv = { A = 1 }"),
        "variants.v.services.api.env.A",
        "must be a string",
    )?;
    assert_rejected(
        &with_variants("[variants.v.services.api]\nargs = [1]"),
        "variants.v.services.api.args.0",
        "must be a string",
    )?;
    assert_rejected(
        &with_variants("[variants.v.services.api]\nenv_file = 1"),
        "variants.v.services.api.env_file",
        "must be a string",
    )?;
    assert_rejected(
        &with_variants("[variants.v.services.api]\nenv_file = \"\""),
        "variants.v.services.api.env_file",
        "must not be empty",
    )?;
    assert_rejected(
        &with_variants("[variants.v.services.api]\nenv = { A = \"{services.web.url}\" }"),
        "variants.v.services.api.env.A",
        "not in depends_on",
    )?;
    Ok(())
}

#[test]
fn a_service_does_not_take_env_file() -> TestResult {
    let err = err_of(&with_api("env_file = \"x.env\""))?;
    assert!(
        err.key
            .as_deref()
            .is_some_and(|k| k.starts_with("services.api")),
        "{err}"
    );
    Ok(())
}

#[test]
fn schema_accepts_variants_and_refuses_unknown_keys_in_them() -> TestResult {
    let schema = json_schema(&default_registry());
    let validator = jsonschema::draft202012::new(&schema)?;
    let good: serde_json::Value = toml::from_str(&with_variants(TESTDB))?;
    assert!(validator.is_valid(&good));
    for extra in [
        "[variants.v]\nenv = {}",
        "[variants.v.services.api]\nlinger = \"1m\"",
        "[variants.v.services.api]\nenv_file = 1",
        "[variants.\"a b\"]",
    ] {
        let bad: serde_json::Value = toml::from_str(&with_variants(extra))?;
        assert!(!validator.is_valid(&bad), "{extra}");
    }
    Ok(())
}
