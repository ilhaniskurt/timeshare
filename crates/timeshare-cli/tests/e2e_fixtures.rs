//! End to end with the real `dotnet` and `npm` runtimes on the apps in `fixtures/`.
//!
//! Gated: run `npm ci --prefix fixtures/vite-min` once, then
//! `TIMESHARE_E2E=1 cargo nextest run -p timeshare-cli -E 'binary(e2e_fixtures)'`.

mod support;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use support::{Project, Session, alive, enabled, link_node_modules, try_wait_for};
use timeshare_app::testing::TestResult;
use timeshare_domain::event::{Event, EventKind};
use timeshare_domain::instance::InstanceState;
use timeshare_domain::session::SessionKey;

/// Long enough for a rebuild by `dotnet watch` on a loaded machine.
const RELOAD_WAIT: Duration = Duration::from_secs(120);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// A repo with a copy of `fixtures/`.
#[track_caller]
fn project() -> TestResult<Project> {
    let mut p = Project::git_from(&fixtures())?;
    let home = std::env::var("HOME")?;
    p.env.extend(
        [
            // Kestrel finds the HTTPS dev cert under the real home. The real home also
            // gives timeshare's git calls the user's ~/.gitconfig.
            ("HOME", home.as_str()),
            ("DOTNET_NOLOGO", "1"),
            ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
            // Each dotnet watch takes 50 inotify instances, and a user has 128 by
            // default. The tests here run at the same time, and the third dotnet watch
            // (of these tests or of the user's own work) would end with an IOException.
            ("DOTNET_USE_POLLING_FILE_WATCHER", "1"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned())),
    );
    Ok(p)
}

/// `GET url` without TLS verification: the status and the body (status 0 when nothing
/// answers).
#[track_caller]
fn get(url: &str) -> TestResult<(u16, String)> {
    let out = Command::new("curl")
        .args(["-sk", "--max-time", "5", "-w", "\n%{http_code}", url])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", &text));
    Ok((code.trim().parse().unwrap_or(0), body.to_owned()))
}

/// The last `n` lines of the log at `path`, for an assertion message.
fn log_tail(path: &Path, n: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The service `name` of an `up` result.
#[track_caller]
fn service<'a>(data: &'a Value, name: &str) -> TestResult<&'a Value> {
    Ok(data["services"]
        .as_array()
        .ok_or("services is not an array")?
        .iter()
        .find(|s| s["service"] == name)
        .ok_or_else(|| format!("no {name} in {data}"))?)
}

#[track_caller]
fn url(svc: &Value) -> TestResult<String> {
    Ok(svc["url"].as_str().ok_or("url is not a string")?.to_owned())
}

#[test]
fn dotnet_api_ready_over_https() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let a = Session::new("sess-a1")?;
    let data = p.json_in(&a, &p.root(), &["up", "api"])?;
    let api = service(&data, "api")?;
    assert_eq!(api["action"], "started");
    assert_eq!(api["readiness"], "ready");
    let url = url(api)?;
    assert!(url.starts_with("https://localhost:"), "{url}");

    assert_eq!(get(&format!("{url}/health"))?, (200, "ok".into()));
    assert_eq!(get(&url)?, (200, "hello from aspnet-min".into()));
    assert_eq!(get(&format!("{url}/env/TIMESHARE_E2E_UNSET"))?.0, 404);
    Ok(())
}

#[test]
fn dotnet_stop_is_well_under_the_grace() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let mut p = project()?;
    // The default grace: a stop that needed SIGKILL would take 10 s.
    p.env
        .push(("TIMESHARE_STOP_GRACE_MS".into(), "10000".into()));
    let a = Session::new("sess-a1")?;
    p.ok(&a, &["up", "api"])?;
    // In its first seconds dotnet watch still exits on SIGTERM; later it waits for a
    // file change instead. Stop it in that later state.
    std::thread::sleep(Duration::from_secs(8));

    let started = Instant::now();
    p.ok(&a, &["stop", "api"])?;
    assert!(try_wait_for(Duration::from_secs(20), || Ok(p
        .instances()?
        .is_empty()
        && p.processes().is_empty()))?);
    let took = started.elapsed();
    eprintln!("stop took {took:?}");
    assert!(took < Duration::from_secs(5), "stop took {took:?}");
    Ok(())
}

#[test]
fn dotnet_hot_reload_keeps_instance() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let a = Session::new("sess-a1")?;
    let data = p.json_in(&a, &p.root(), &["up", "api"])?;
    let url = url(service(&data, "api")?)?;
    let before = p.only()?;
    let supervisor = before
        .supervisor
        .as_ref()
        .ok_or("no supervisor is recorded")?
        .pid;
    let child = before.child.as_ref().ok_or("no child is recorded")?.pid;

    let program = p.root().join("aspnet-min/Program.cs");
    let text = fs::read_to_string(&program)?;
    assert!(
        text.contains(r#"Message = "aspnet-min""#),
        "the fixture has the const"
    );
    // dotnet watch misses an edit made in the first seconds after the app answers, and it
    // takes that text as its baseline. So each try writes a new text until one lands.
    let mut tries = 0;
    let landed = try_wait_for(RELOAD_WAIT, || {
        tries += 1;
        let edited = format!(r#"Message = "edit {tries}""#);
        fs::write(&program, text.replace(r#"Message = "aspnet-min""#, &edited))?;
        try_wait_for(Duration::from_secs(5), || {
            std::thread::sleep(Duration::from_millis(450));
            Ok(get(&url)?.1.starts_with("hello from edit "))
        })
    })?;
    assert!(
        landed,
        "dotnet watch applies the edit: {:?} after {tries} edits; log:\n{}",
        get(&url)?,
        log_tail(&before.log_path, 40)
    );

    // A const change is a rude edit: dotnet watch relaunches the app below itself
    // (DOTNET_WATCH_RESTART_ON_RUDE_EDIT). The timeshare child is dotnet watch, so it stays.
    let after = p.only()?;
    assert_eq!(after.id, before.id);
    assert_eq!(after.state, InstanceState::Ready);
    assert_eq!(
        after.supervisor.ok_or("no supervisor is recorded")?.pid,
        supervisor,
        "same supervisor"
    );
    assert_eq!(
        after.child.ok_or("no child is recorded")?.pid,
        child,
        "same child"
    );
    assert!(alive(supervisor) && alive(child));
    let events: Vec<Event> =
        serde_json::from_value(p.json_in(&a, &p.root(), &["events"])?["events"].clone())?;
    assert_ne!(events, Vec::<Event>::new());
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.kind, EventKind::Restarted { .. })),
        "{events:?}"
    );
    Ok(())
}

#[test]
fn vite_ready_and_proxies_to_api() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let a = Session::new("sess-a1")?;
    let data = p.json_in(&a, &p.root(), &["up", "web"])?;
    assert_eq!(service(&data, "api")?["action"], "started");
    let web = service(&data, "web")?;
    assert_eq!(web["action"], "started");
    assert_eq!(web["readiness"], "ready");
    let url = url(web)?;
    assert!(url.starts_with("http://localhost:"), "{url}");

    let (code, page) = get(&url)?;
    assert_eq!(code, 200);
    assert!(page.contains("hello from vite-min"), "{page}");
    assert_eq!(get(&format!("{url}/api/health"))?, (200, "ok".into()));
    assert_eq!(
        get(&format!("{url}/api/"))?,
        (200, "hello from aspnet-min".into())
    );
    Ok(())
}

#[test]
fn colors_preserved_in_raw_log() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let a = Session::new("sess-a1")?;
    p.ok(&a, &["up", "api"])?;
    let raw = p.ok(&a, &["logs", "api", "--raw", "-n", "1000"])?;
    assert!(raw.contains("\x1b["), "{raw}");
    assert!(raw.contains("Now listening on"), "{raw}");
    let plain = p.ok(&a, &["logs", "api", "-n", "1000"])?;
    assert!(!plain.contains('\x1b'), "{plain}");
    Ok(())
}

#[test]
fn web_here_in_worktree_joins_api() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    let primary = p.json_in(&a, &p.root(), &["up", "api"])?;
    let api_id = service(&primary, "api")?["instance"].clone();

    let wt = p.worktree("wt1")?;
    link_node_modules(&fixtures(), &wt)?;
    let data = p.json_in(&b, &wt, &["up", "web", "--here"])?;
    let api = service(&data, "api")?;
    assert_eq!(api["action"], "joined");
    assert_eq!(
        api["instance"], api_id,
        "the worktree joins the primary api"
    );
    let web = service(&data, "web")?;
    assert_eq!(web["action"], "started");

    let all = p.instances()?;
    assert_eq!(all.len(), 2, "{all:?}");
    let web_inst = all
        .iter()
        .find(|i| i.key.service.0 == "web")
        .ok_or("no web instance")?;
    assert_eq!(web_inst.key.checkout, wt);
    let api_inst = all
        .iter()
        .find(|i| i.key.service.0 == "api")
        .ok_or("no api instance")?;
    assert_eq!(api_inst.holders.len(), 2);
    assert_eq!(
        get(&format!("{}/api/health", url(web)?))?,
        (200, "ok".into())
    );
    Ok(())
}

#[test]
fn capability_off_env_reaches_dotnet() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let (a, b) = (Session::new("sess-a1")?, Session::new("sess-b2")?);
    let primary = p.json_in(&a, &p.root(), &["up", "api"])?;
    let primary = service(&primary, "api")?;
    assert_eq!(primary["capabilities"]["demo"], true);
    assert_eq!(get(&format!("{}/env/Demo__Enabled", url(primary)?))?.0, 404);

    let wt = p.worktree("wt1")?;
    let data = p.json_in(&b, &wt, &["up", "api", "--here"])?;
    let here = service(&data, "api")?;
    assert_eq!(here["action"], "started");
    assert_eq!(here["capabilities"]["demo"], false);
    assert_ne!(here["instance"], primary["instance"]);
    assert_eq!(
        get(&format!("{}/env/Demo__Enabled", url(here)?))?,
        (200, "false".into())
    );
    Ok(())
}

/// One service of one checkout runs twice: the default instance and the instance in the
/// variant `testdb`. Both answer on their own ports, and only the variant has its env.
#[test]
fn a_variant_instance_runs_beside_the_default_one_with_other_env() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let a = Session::new("sess-a1")?;
    let default = p.json_in(&a, &p.root(), &["up", "api"])?;
    let default = service(&default, "api")?;
    assert_eq!(default["action"], "started");
    assert!(default["variant"].is_null(), "{default}");

    let in_testdb = p.json_in(&a, &p.root(), &["up", "api", "--variant", "testdb"])?;
    let in_testdb = service(&in_testdb, "api")?;
    assert_eq!(
        in_testdb["action"], "started",
        "it does not join the default one"
    );
    assert_eq!(in_testdb["readiness"], "ready");
    assert_eq!(in_testdb["variant"], "testdb");
    assert_ne!(in_testdb["instance"], default["instance"]);
    assert_ne!(in_testdb["port"], default["port"]);

    let (plain_url, variant_url) = (url(default)?, url(in_testdb)?);
    assert_ne!(plain_url, variant_url);
    assert_eq!(get(&format!("{plain_url}/env/Demo__Database"))?.0, 404);
    assert_eq!(
        get(&format!("{variant_url}/env/Demo__Database"))?,
        (200, "testdb".into())
    );
    // The default instance still answers and keeps its own env.
    assert_eq!(get(&plain_url)?, (200, "hello from aspnet-min".into()));

    let rows = p.ls(&a)?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().any(|r| r["variant"].is_null()), "{rows:?}");
    assert!(rows.iter().any(|r| r["variant"] == "testdb"), "{rows:?}");

    // The variant lingers out; `Project` stops the default one.
    p.ok_in(&a, &p.root(), &["leave", "api"])?;
    assert!(
        try_wait_for(RELOAD_WAIT, || Ok(p.ls(&a)?.len() <= 1))?,
        "the variant instance stops after its linger"
    );
    Ok(())
}

/// The starter of `dev up` owns the run: the caller can go away.
#[test]
fn dev_up_starts_a_dependent_after_its_parent_exits() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    let (mut up, _output) = p.spawn_human(&["dev", "up"])?;
    let api_starting = try_wait_for(RELOAD_WAIT, || {
        Ok(p.instances()?.iter().any(|i| i.key.service.0 == "api"))
    })?;
    assert!(api_starting, "api never started");
    // web waits for api: it is not there yet when the caller goes away.
    assert!(
        !p.instances()?.iter().any(|i| i.key.service.0 == "web"),
        "web started before api was ready"
    );

    up.kill();

    let both_ready = try_wait_for(RELOAD_WAIT, || {
        let all = p.instances()?;
        let ready = |name: &str| {
            all.iter()
                .any(|i| i.key.service.0 == name && i.state == InstanceState::Ready)
        };
        Ok(ready("api") && ready("web"))
    })?;
    assert!(both_ready, "{:?}", p.instances()?);
    for inst in p.instances()? {
        assert!(
            inst.holders
                .iter()
                .any(|c| matches!(c.session, SessionKey::Human { .. })),
            "{} has no human claim: {:?}",
            inst.key.service.0,
            inst.holders
        );
    }
    Ok(())
}

/// The fixture config with `web` in the layer of `api`: the `depends_on` would put it in a
/// later layer, and only `--start-order` can hold a service of the same layer.
#[track_caller]
fn same_layer_config() -> TestResult<String> {
    let text = fs::read_to_string(fixtures().join("timeshare.toml"))?;
    let same_layer = text.replace(
        "depends_on = [\"api\"]\nenv = { API_URL = \"{services.api.url}\" }",
        "env = { API_URL = \"http://localhost:1\" }",
    );
    assert_ne!(
        same_layer, text,
        "the fixture has the web service as expected"
    );
    Ok(same_layer)
}

#[test]
fn a_start_order_holds_web_until_api_is_ready() -> TestResult {
    if !enabled() {
        return Ok(());
    }
    let p = project()?;
    p.write_config(&same_layer_config()?)?;
    let (_up, _output) = p.spawn_human(&[
        "up",
        "api",
        "web",
        "--start-order",
        "api=1",
        "--start-order",
        "web=2",
    ])?;

    // `web` is committed with the hold and has no child until api is ready: the child is
    // what a launch records.
    let (mut held, mut api_ready_at_launch) = (false, false);
    let launched = try_wait_for(RELOAD_WAIT, || {
        let find = |all: Vec<_>, name: &str| -> Option<_> {
            all.into_iter()
                .find(|i: &timeshare_domain::instance::Instance| i.key.service.0 == name)
        };
        let Some(web) = find(p.instances()?, "web") else {
            return Ok(false);
        };
        held |= web.child.is_none() && web.hold.is_some();
        if web.child.is_none() {
            return Ok(false);
        }
        // Read after `web`: api was ready before the launch that `web` shows.
        let api = find(p.instances()?, "api").ok_or("api is gone")?;
        api_ready_at_launch = api.state == InstanceState::Ready;
        Ok(true)
    })?;

    assert!(launched, "web never launched: {:?}", p.instances()?);
    assert!(held, "web was never seen held");
    assert!(api_ready_at_launch, "web launched before api was ready");
    let both_ready = try_wait_for(RELOAD_WAIT, || {
        let all = p.instances()?;
        Ok(all.len() == 2 && all.iter().all(|i| i.state == InstanceState::Ready))
    })?;
    assert!(both_ready, "{:?}", p.instances()?);
    Ok(())
}
