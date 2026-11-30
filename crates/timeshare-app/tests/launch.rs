#![cfg(feature = "testing")]
//! `render_launch` builds argv and env from the runtime plan, the config and the grants.

mod common;

use common::{MAIN, pay, running, world};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use timeshare_app::config::{ReadyOverride, ServiceConfig, Toggle};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::runtime::{
    ChildStdin, LaunchPlan, ReadyCheck, ReadySpec, RuntimeAdapter, RuntimeError, RuntimeRegistry,
    StopSignal,
};
use timeshare_app::testing::{TestResult, World};
use timeshare_app::usecases::launch::render_launch;
use timeshare_domain::capability::Grant;
use timeshare_domain::fingerprint::ReloadMode;
use timeshare_domain::guard::LaunchSignature;
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::instance::Instance;

/// Runtime `"stub"`: templated argv, three env keys, an insecure Http check and a
/// terminal stdin.
struct Stub;

impl RuntimeAdapter for Stub {
    fn name(&self) -> &'static str {
        "stub"
    }
    fn entry_schema(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn plan(&self, _: &ServiceConfig, root: &Path) -> Result<LaunchPlan, RuntimeError> {
        Ok(LaunchPlan {
            argv: ["srv", "--port", "{port}", "--api", "{services.api.url}"]
                .map(String::from)
                .to_vec(),
            cwd: root.to_path_buf(),
            env: ["A", "B", "C"]
                .map(|k| (k.to_owned(), "plan".to_owned()))
                .into(),
            reload: ReloadMode::Watch,
            ready: ReadySpec {
                check: ReadyCheck::Http {
                    path: "/health".into(),
                    insecure_tls: true,
                },
                timeout: Duration::from_secs(5),
            },
            port_conflict_patterns: Vec::new(),
            stop_signal: StopSignal::Term,
            stdin: ChildStdin::Terminal,
        })
    }
    fn launch_signatures(&self, _: &ServiceConfig, _: &Path) -> Vec<LaunchSignature> {
        Vec::new()
    }
    fn default_inputs(&self, _: &ServiceConfig, _: &Path) -> Vec<String> {
        Vec::new()
    }
}

fn web() -> ServiceConfig {
    let mut web = ServiceConfig::new("web", "stub");
    web.capabilities = vec![pay()];
    web.args = vec!["--x".into()];
    web.env = [("B", "svc"), ("C", "svc")]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
    web.without.insert(
        pay(),
        Toggle {
            env: BTreeMap::from([("C".into(), "without".into())]),
            args: vec!["--no-pay".into()],
        },
    );
    web
}

#[track_caller]
fn setup(svc: ServiceConfig) -> TestResult<(World, Deps, Instance)> {
    let world = world(&[svc], &[("pay", 1)]);
    let mut deps = world.deps();
    let mut runtimes = RuntimeRegistry::new();
    runtimes.register(Box::new(Stub));
    deps.runtimes = Arc::new(runtimes);
    let inst = running(&world, "web", MAIN, 100)?;
    Ok((world, deps, inst))
}

fn peers() -> BTreeMap<ServiceName, (u16, String)> {
    BTreeMap::from([(
        ServiceName("api".into()),
        (3000, "http://localhost:3000".into()),
    )])
}

#[track_caller]
fn launch(
    deps: &Deps,
    svc: &ServiceConfig,
    inst: &Instance,
) -> TestResult<(Vec<String>, Vec<String>)> {
    let cfg = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config for the checkout")?
        .config;
    let (l, _) = render_launch(deps, &cfg, svc, inst, &peers())?;
    let env = l.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    Ok((l.argv, env))
}

#[test]
fn argv_order_and_env_precedence_when_capability_off() -> TestResult {
    let (_world, deps, inst) = setup(web())?;

    let (argv, env) = launch(&deps, &web(), &inst)?;

    assert_eq!(
        argv,
        vec![
            "srv",
            "--port",
            "20000",
            "--api",
            "http://localhost:3000",
            "--x",
            "--no-pay"
        ]
    );
    assert_eq!(env, vec!["A=plan", "B=svc", "C=without"]);
    Ok(())
}

#[test]
fn the_plan_stdin_reaches_the_launch() -> TestResult {
    let (_world, deps, inst) = setup(web())?;
    let cfg = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config for the checkout")?
        .config;
    let (l, _) = render_launch(&deps, &cfg, &web(), &inst, &peers())?;
    assert_eq!(l.stdin, ChildStdin::Terminal);
    Ok(())
}

#[test]
fn granted_capability_skips_without() -> TestResult {
    let (_world, deps, mut inst) = setup(web())?;
    inst.capabilities.insert(
        pay(),
        Grant {
            on: true,
            granted_at: None,
        },
    );

    let (argv, env) = launch(&deps, &web(), &inst)?;

    assert_eq!(argv.last().map(String::as_str), Some("--x"));
    assert_eq!(env, vec!["A=plan", "B=svc", "C=svc"]);
    Ok(())
}

#[test]
fn a_state_dir_that_cannot_be_made_fails_the_launch() -> TestResult {
    let svc = web();
    let (_world, deps, mut inst) = setup(svc.clone())?;
    inst.key.project = ProjectId("../outside".into());
    let cfg = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config for the checkout")?
        .config;

    let result = render_launch(&deps, &cfg, &svc, &inst, &peers());

    assert!(
        matches!(&result, Err(AppError::Internal(m)) if m == "unsafe id '../outside'"),
        "{result:?}"
    );
    Ok(())
}

#[track_caller]
fn ready_with(o: ReadyOverride) -> TestResult<ReadySpec> {
    let mut svc = web();
    svc.ready = Some(o);
    let (_world, deps, inst) = setup(svc.clone())?;
    let cfg = deps
        .config
        .load(Path::new(MAIN), &deps.runtimes)?
        .ok_or("no config for the checkout")?
        .config;
    Ok(render_launch(&deps, &cfg, &svc, &inst, &peers())?.1.ready)
}

#[test]
fn ready_override_http_tcp_timeout_and_insecure() -> TestResult {
    let http = |path: &str, insecure_tls| ReadyCheck::Http {
        path: path.into(),
        insecure_tls,
    };
    let path = ready_with(ReadyOverride {
        http: Some("/ready".into()),
        ..Default::default()
    })?;
    assert_eq!(
        path.check,
        http("/ready", true),
        "keeps the adapter's insecure_tls"
    );
    assert_eq!(path.timeout, Duration::from_secs(5));

    let tcp = ready_with(ReadyOverride {
        tcp: true,
        timeout_s: Some(9),
        ..Default::default()
    })?;
    assert_eq!(tcp.check, ReadyCheck::Tcp);
    assert_eq!(tcp.timeout, Duration::from_secs(9));

    let insecure = ready_with(ReadyOverride {
        insecure_tls: Some(false),
        ..Default::default()
    })?;
    assert_eq!(
        insecure.check,
        http("/health", false),
        "applies to the default Http"
    );

    let both = ready_with(ReadyOverride {
        http: Some("/ready".into()),
        tcp: true,
        insecure_tls: Some(false),
        ..Default::default()
    })?;
    assert_eq!(both.check, http("/ready", false), "http wins over tcp");
    Ok(())
}
