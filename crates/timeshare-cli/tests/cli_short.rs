//! The short commands, run as the real binary with a clean environment.

mod support;

use assert_cmd::Command;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::Duration;
use tempfile::TempDir;
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::fingerprint::{Fingerprint, ReloadMode};
use timeshare_domain::ids::{InstanceKey, ProjectId, ServiceName};
use timeshare_domain::instance::{Instance, InstanceState, StopReason};
use timeshare_domain::time::Timestamp;
use timeshare_infra::JsonStateStore;

const CONFIG: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sleep", "600"]
"#;

/// A state dir and a git repo with a `command`-runtime `timeshare.toml`.
struct World {
    state: TempDir,
    repo: TempDir,
    home: TempDir,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        Ok(Self {
            state: TempDir::new()?,
            repo: support::git_repo(|repo| Ok(fs::write(repo.join("timeshare.toml"), CONFIG)?))?,
            home: TempDir::new()?,
        })
    }

    #[track_caller]
    fn root(&self) -> TestResult<PathBuf> {
        Ok(fs::canonicalize(self.repo.path())?)
    }

    /// The binary in `dir`, with only PATH, the state dir and a temp HOME and
    /// `XDG_CONFIG_HOME` set, so no real user config is read.
    fn std_cmd_in(&self, dir: &Path) -> StdCommand {
        support::timeshare(
            self.home.path(),
            self.state.path(),
            dir,
            &support::host_path(),
        )
    }

    fn config_home(&self) -> PathBuf {
        self.home.path().join(".config")
    }

    fn cmd_in(&self, dir: &Path) -> Command {
        Command::from_std(self.std_cmd_in(dir))
    }

    fn cmd(&self) -> Command {
        self.cmd_in(self.repo.path())
    }

    /// Writes an instance of `web` (ordinal 0, this checkout) into the state dir.
    #[track_caller]
    fn put_web(&self, state: InstanceState, child_pgid: Option<u32>) -> TestResult<Instance> {
        let root = self.root()?;
        let project = ProjectId::derive("demo", &fs::canonicalize(root.join(".git"))?);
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
            child_pgid,
            ..testing::instance(key, Timestamp(1))
        };
        JsonStateStore::new(self.state.path().to_path_buf()).put_instance(&inst)?;
        Ok(inst)
    }
}

#[track_caller]
fn json_of(out: &[u8]) -> TestResult<Value> {
    Ok(serde_json::from_slice(out)
        .map_err(|e| format!("not JSON ({e}): {}", String::from_utf8_lossy(out)))?)
}

#[track_caller]
fn stdout_of(cmd: &mut Command) -> TestResult<String> {
    Ok(String::from_utf8(cmd.output()?.stdout)?)
}

#[test]
fn help_lists_phase1_commands() -> TestResult {
    let world = World::new()?;
    let help = stdout_of(world.cmd().arg("--help"))?;
    for name in [
        "ls", "leave", "hold", "note", "logs", "stop", "sweep", "doctor", "events", "init",
        "schema",
    ] {
        assert!(
            help.lines()
                .any(|l| l.trim_start().starts_with(&format!("{name} "))),
            "{name} missing from:\n{help}"
        );
    }
    Ok(())
}

#[test]
fn json_envelope_shape() -> TestResult {
    let world = World::new()?;
    let ok = world.cmd().args(["ls", "--json"]).assert().success();
    let ok = json_of(&ok.get_output().stdout)?;
    let mut keys: Vec<&str> = ok
        .as_object()
        .ok_or("the envelope is not an object")?
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["code", "data", "error", "exit_code", "ok"]);
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["code"], "ok");
    assert_eq!(ok["exit_code"], 0);
    assert!(ok["error"].is_null());

    let err = world
        .cmd()
        .args(["--json", "stop", "nosuch"])
        .assert()
        .code(17);
    let err = json_of(&err.get_output().stdout)?;
    assert_eq!(err["ok"], false);
    assert_eq!(err["code"], "not_found");
    assert_eq!(err["exit_code"], 17);
    assert!(err["data"].is_null());
    assert!(err["error"]["message"].is_string());
    assert!(err["error"]["hint_commands"].is_array());
    Ok(())
}

#[test]
fn ls_empty_project_json() -> TestResult {
    let world = World::new()?;
    let out = world.cmd().args(["ls", "--json"]).assert().success();
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["data"]["instances"], Value::Array(Vec::new()));
    Ok(())
}

#[test]
fn sweep_of_an_empty_state_reports_zeros() -> TestResult {
    let world = World::new()?;
    assert_eq!(
        stdout_of(world.cmd().arg("sweep"))?,
        "released 0 sessions, reaped 0 instances, killed 0 orphans, deleted 0 files\n"
    );
    assert_eq!(stdout_of(world.cmd().args(["sweep", "--quiet"]))?, "");

    let out = world.cmd().args(["sweep", "--json"]).assert().success();
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["data"]["released_sessions"], 0);
    assert_eq!(v["data"]["reaped"], Value::Array(Vec::new()));
    assert_eq!(v["data"]["killed_orphans"], Value::Array(Vec::new()));
    assert_eq!(v["data"]["deleted_files"], 0);
    Ok(())
}

#[test]
fn sweep_reaps_an_instance_with_no_supervisor() -> TestResult {
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    let out = world.cmd().args(["sweep", "--json"]).assert().success();
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["data"]["reaped"], serde_json::json!([inst.id.0]));
    Ok(())
}

#[test]
fn leave_with_no_claim_says_so() -> TestResult {
    let world = World::new()?;
    assert_eq!(
        stdout_of(world.cmd().args(["leave", "--all"]))?,
        "nothing to leave\n"
    );
    Ok(())
}

#[test]
fn doctor_outside_project_reports_config_missing() -> TestResult {
    let world = World::new()?;
    let outside = TempDir::new()?;
    let out = world
        .cmd_in(outside.path())
        .args(["doctor"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(text.contains("no timeshare.toml covers"), "{text}");
    assert!(text.contains("platform: linux"), "{text}");
    assert!(text.contains("max_instances: none"), "{text}");
    let dir = world.state.path().join("telemetry").display().to_string();
    assert!(text.contains(&format!("telemetry: on ({dir})")), "{text}");
    Ok(())
}

#[test]
fn doctor_reads_limit_and_telemetry_from_user_config() -> TestResult {
    let world = World::new()?;
    let cfg = world.config_home().join("timeshare");
    fs::create_dir_all(&cfg)?;
    fs::write(
        cfg.join("config.toml"),
        "[telemetry]\nenabled = false\n[limits]\nmax_instances = 3\n[limits.typo]\n",
    )?;
    let out = world.cmd().arg("doctor").assert().success();
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(text.contains("max_instances: 3"), "{text}");
    assert!(text.contains("telemetry: off"), "{text}");
    let err = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(
        err.contains("timeshare: ignoring part of ")
            && err.contains("config.toml: unknown key limits.typo"),
        "{err}"
    );

    let out = world
        .cmd()
        .args(["doctor", "--json"])
        .env("TIMESHARE_TELEMETRY", "on")
        .env("TIMESHARE_MAX_INSTANCES", "-1")
        .assert()
        .success();
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["data"]["max_instances"], Value::Null);
    assert_eq!(v["data"]["telemetry"]["enabled"], true);
    Ok(())
}

#[test]
fn doctor_with_invalid_config_prints_report_and_exits_3() -> TestResult {
    let world = World::new()?;
    let dir = TempDir::new()?;
    fs::write(dir.path().join("timeshare.toml"), "name = 5\n")?;

    let out = world.cmd_in(dir.path()).arg("doctor").assert().code(3);
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(text.contains("config: "), "{text}");
    assert!(text.contains("timeshare.toml"), "{text}");
    assert!(text.contains("platform: linux"), "{text}");

    let out = world
        .cmd_in(dir.path())
        .args(["doctor", "--json"])
        .assert()
        .code(3);
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["ok"], false);
    assert_eq!(v["code"], "config_error");
    assert_eq!(v["exit_code"], 3);
    assert!(v["data"]["config_error"].is_string(), "{v}");
    assert_eq!(v["data"]["platform"], "linux");
    assert!(v["error"]["message"].is_string(), "{v}");
    Ok(())
}

#[test]
fn doctor_renders_identity_source() -> TestResult {
    let world = World::new()?;
    let flag = stdout_of(world.cmd().args(["--session", "s-1", "doctor"]))?;
    assert!(flag.contains("identity: s-1 (source: flag)"), "{flag}");

    let env = stdout_of(world.cmd().env("TIMESHARE_SESSION", "s-2").arg("doctor"))?;
    assert!(
        env.contains("identity: s-2 (source: env TIMESHARE_SESSION)"),
        "{env}"
    );
    Ok(())
}

#[test]
fn init_creates_then_refuses() -> TestResult {
    let world = World::new()?;
    let dir = TempDir::new()?;
    world.cmd_in(dir.path()).arg("init").assert().success();
    let text = fs::read_to_string(dir.path().join("timeshare.toml"))?;
    assert!(text.contains("# "), "the template has comments");
    let parsed: toml::Table = text.parse()?;
    assert!(parsed.contains_key("services"));

    world.cmd_in(dir.path()).arg("init").assert().code(2);
    assert_eq!(fs::read_to_string(dir.path().join("timeshare.toml"))?, text);
    Ok(())
}

#[test]
fn schema_prints_valid_json() -> TestResult {
    let world = World::new()?;
    let out = world.cmd().arg("schema").assert().success();
    let v = json_of(&out.get_output().stdout)?;
    assert!(v["$schema"].is_string(), "{v}");
    assert!(v["properties"]["services"].is_object(), "{v}");
    Ok(())
}

#[test]
fn note_too_long_exit_2() -> TestResult {
    let world = World::new()?;
    world
        .cmd()
        .args(["note", &"x".repeat(121)])
        .assert()
        .code(2);
    Ok(())
}

#[test]
fn hold_61m_exit_2() -> TestResult {
    let world = World::new()?;
    let out = world.cmd().args(["hold", "--for", "61m"]).assert().code(2);
    let err = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(err.starts_with("timeshare: "), "{err}");
    Ok(())
}

#[test]
fn an_instance_id_that_is_not_a_file_name_is_a_usage_error() -> TestResult {
    let world = World::new()?;
    for args in [
        ["--json", "up", "web", "--from", "../evil"],
        ["--json", "restart", "web", "--from", "a/b"],
        ["--json", "__supervise", "a..b", "", ""],
    ] {
        let args: Vec<&str> = args.into_iter().filter(|a| !a.is_empty()).collect();
        let out = world.cmd().args(&args).assert().code(2);
        let v = json_of(&out.get_output().stdout)?;
        assert_eq!(v["code"], "usage", "{args:?}");
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(message.ends_with("is not a valid instance id"), "{v}");
    }
    Ok(())
}

#[test]
fn stop_flag_combinations_are_usage_errors() -> TestResult {
    let world = World::new()?;
    let cases: [&[&str]; 8] = [
        &["stop"],
        &["stop", "api", "--linger"],
        &["stop", "api", "--owned"],
        &["stop", "api", "--yes"],
        &["stop", "--linger", "--every"],
        &["stop", "--owned"],
        &["stop", "--linger", "--yes"],
        &["stop", "--linger", "--force"],
    ];
    for args in cases {
        let out = world.cmd().arg("--json").args(args).assert().code(2);
        let v = json_of(&out.get_output().stdout)?;
        assert_eq!(v["code"], "usage", "{args:?}");
    }
    Ok(())
}

#[test]
fn dev_run_with_unknown_id_exits_17() -> TestResult {
    let world = World::new()?;
    let out = world
        .cmd()
        .args(["--json", "__dev-up", "demo-0123abcd", "run-9"])
        .assert()
        .code(17);
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["code"], "not_found");
    Ok(())
}

#[test]
fn a_dev_run_or_project_id_that_is_not_a_file_name_is_a_usage_error() -> TestResult {
    let world = World::new()?;
    for (project, id, noun) in [
        ("demo-0123abcd", "../evil", "dev run id"),
        ("demo-0123abcd", "a..b", "dev run id"),
        ("demo-0123abcd", ".hidden", "dev run id"),
        ("a/b", "run-1", "project id"),
        ("", "run-1", "project id"),
    ] {
        let out = world
            .cmd()
            .args(["--json", "__dev-up", project, id])
            .assert()
            .code(2);
        let v = json_of(&out.get_output().stdout)?;
        assert_eq!(v["code"], "usage", "{project:?} {id:?}");
        let message = v["error"]["message"].as_str().unwrap_or_default();
        assert!(message.ends_with(&format!("is not a valid {noun}")), "{v}");
    }
    Ok(())
}

#[test]
fn unknown_service_exit_17() -> TestResult {
    let world = World::new()?;
    world.cmd().args(["stop", "nosuch"]).assert().code(17);
    Ok(())
}

#[test]
fn logs_strips_ansi_unless_raw() -> TestResult {
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    fs::create_dir_all(inst.log_path.parent().ok_or("the log path has no parent")?)?;
    fs::write(&inst.log_path, "plain\n\x1b[31mred\x1b[0m\n")?;

    let stripped = stdout_of(world.cmd().args(["logs", "web"]))?;
    assert_eq!(stripped, "plain\nred\n");
    let raw = stdout_of(world.cmd().args(["logs", "web", "--raw", "-n", "1"]))?;
    assert_eq!(raw, "\x1b[31mred\x1b[0m\n");
    Ok(())
}

#[test]
fn logs_follow_prints_appended_lines() -> TestResult {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::sync::mpsc;
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    fs::create_dir_all(inst.log_path.parent().ok_or("the log path has no parent")?)?;
    fs::write(&inst.log_path, "old\n")?;

    let mut child = world
        .std_cmd_in(world.repo.path())
        .args(["logs", "web", "-f"])
        .stdout(Stdio::piped())
        .spawn()?;
    let (tx, rx) = mpsc::channel();
    let stdout = child.stdout.take().ok_or("the child has no stdout pipe")?;
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let next = || -> TestResult<String> { Ok(rx.recv_timeout(Duration::from_secs(10))??) };
    assert_eq!(next()?, "old");
    let mut log = fs::OpenOptions::new().append(true).open(&inst.log_path)?;
    log.write_all(b"\x1b[32mne")?;
    log.flush()?;
    std::thread::sleep(Duration::from_millis(300));
    log.write_all(b"w\x1b[0m\n")?;
    let got = next()?;
    child.kill()?;
    child.wait()?;
    assert_eq!(got, "new");
    Ok(())
}

#[test]
fn logs_follow_ends_when_stdout_fails() -> TestResult {
    use std::process::Stdio;
    use std::time::Instant;
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    fs::create_dir_all(inst.log_path.parent().ok_or("the log path has no parent")?)?;
    fs::write(&inst.log_path, "old\n")?;

    // Every write to /dev/full fails with ENOSPC, which is not a closed pipe.
    let mut child = world
        .std_cmd_in(world.repo.path())
        .args(["logs", "web", "-f"])
        .stdout(fs::OpenOptions::new().write(true).open("/dev/full")?)
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            child.kill()?;
            child.wait()?;
            return Err("logs -f kept following after its stdout failed".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(1));
    Ok(())
}

#[test]
fn busy_exit_code_is_18() -> TestResult {
    use std::os::unix::process::CommandExt;
    let world = World::new()?;
    // A live process group with no proven member: the reap must wait for it.
    let mut group = StdCommand::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()?;
    let reason = StopReason::Requested;
    world.put_web(InstanceState::Stopping { reason }, Some(group.id()))?;

    let out = world.cmd().args(["stop", "web"]).assert();
    group.kill()?;
    group.wait()?;
    let out = out.code(18);
    let err = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(err.contains("timeshare: web"), "{err}");
    Ok(())
}

#[test]
fn closed_stdout_pipe_exits_cleanly() -> TestResult {
    use std::fmt::Write;
    use std::process::Stdio;
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    fs::create_dir_all(inst.log_path.parent().ok_or("the log path has no parent")?)?;
    let mut big = String::new();
    for i in 0..100_000 {
        writeln!(big, "line {i}")?;
    }
    fs::write(&inst.log_path, big)?;

    let mut child = world
        .std_cmd_in(world.repo.path())
        .args(["logs", "web", "-n", "100000"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Close the read end before anything is read.
    drop(child.stdout.take());
    let out = child.wait_with_output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    Ok(())
}

#[test]
fn full_stdout_is_reported_and_fails() -> TestResult {
    let world = World::new()?;
    let full = fs::OpenOptions::new().write(true).open("/dev/full")?;
    let out = world
        .std_cmd_in(world.repo.path())
        .arg("schema")
        .stdout(full)
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("timeshare: cannot write"), "{stderr}");
    Ok(())
}

#[test]
fn init_template_sets_no_linger_and_shows_the_key_with_both_defaults() -> TestResult {
    let world = World::new()?;
    let dir = TempDir::new()?;
    world.cmd_in(dir.path()).arg("init").assert().success();
    let text = fs::read_to_string(dir.path().join("timeshare.toml"))?;
    let parsed: toml::Table = text.parse()?;
    let services = parsed
        .get("services")
        .and_then(toml::Value::as_table)
        .ok_or("no services table")?;
    for (name, service) in services {
        assert!(
            service.get("linger").is_none(),
            "service {name} sets a linger, which cancels the agent default"
        );
    }
    let lines: Vec<&str> = text.lines().collect();
    let key = lines
        .iter()
        .position(|l| l.starts_with("# linger = "))
        .ok_or("no commented linger key")?;
    let comment: Vec<&str> = lines[..key]
        .iter()
        .rev()
        .take_while(|l| l.starts_with('#'))
        .copied()
        .collect();
    let comment = comment.join("\n");
    assert!(
        comment.contains("10m") && comment.contains("2m"),
        "{comment}"
    );
    Ok(())
}

#[test]
fn init_then_doctor_loads_template() -> TestResult {
    let world = World::new()?;
    let dir = TempDir::new()?;
    world.cmd_in(dir.path()).arg("init").assert().success();
    let text = stdout_of(world.cmd_in(dir.path()).arg("doctor"))?;
    assert!(text.contains("config: my-app (3 services)"), "{text}");
    Ok(())
}

#[test]
fn as_label_is_used() -> TestResult {
    let world = World::new()?;
    world
        .cmd()
        .args(["--session", "s-1", "--as", "alice", "hold", "--for", "5m"])
        .assert()
        .success();
    let sessions = JsonStateStore::new(world.state.path().to_path_buf()).sessions()?;
    let s = sessions
        .iter()
        .find(|s| s.session_id.0 == "s-1")
        .ok_or("the session is stored")?;
    assert_eq!(s.label, "alice");
    Ok(())
}

#[test]
fn invalid_port_range_env_warns() -> TestResult {
    let world = World::new()?;
    let out = world
        .cmd()
        .env("TIMESHARE_PORT_RANGE", "9-1")
        .arg("ls")
        .assert()
        .success();
    let err = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(
        err.contains("timeshare: ignoring invalid TIMESHARE_PORT_RANGE \"9-1\""),
        "{err}"
    );
    Ok(())
}

#[test]
fn unreadable_user_config_warns() -> TestResult {
    let world = World::new()?;
    let dir = world.config_home().join("timeshare");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("config.toml"), "port_range = 20000\n")?;
    let out = world.cmd().arg("ls").assert().success();
    let err = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(err.contains("timeshare: ignoring "), "{err}");
    assert!(
        err.contains("config.toml: port_range must be a string"),
        "{err}"
    );
    Ok(())
}

#[test]
fn ls_outside_project_is_config_error_or_empty() -> TestResult {
    // Outside a project the use case returns an empty report (exit 0).
    let world = World::new()?;
    let outside = TempDir::new()?;
    let out = world
        .cmd_in(outside.path())
        .args(["ls", "--json"])
        .assert()
        .code(0);
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["data"]["instances"], Value::Array(Vec::new()));
    Ok(())
}

#[test]
fn json_usage_error_is_an_envelope() -> TestResult {
    let world = World::new()?;
    let out = world
        .cmd()
        .args(["--json", "hold", "--for", "soon"])
        .assert()
        .code(2);
    let v = json_of(&out.get_output().stdout)?;
    assert_eq!(v["ok"], false);
    assert_eq!(v["code"], "usage");
    assert_eq!(v["exit_code"], 2);
    assert!(v["error"]["message"].is_string());

    let text = world.cmd().args(["hold", "--for", "soon"]).assert().code(2);
    assert_eq!(text.get_output().stdout, Vec::<u8>::new());
    assert_ne!(text.get_output().stderr, Vec::<u8>::new());
    Ok(())
}

#[test]
fn version_shows_build_kind() -> TestResult {
    let out = Command::cargo_bin("timeshare")?.arg("--version").output()?;
    let text = String::from_utf8(out.stdout)?;
    let prefix = concat!("timeshare ", env!("CARGO_PKG_VERSION"), " (local ");
    assert!(text.starts_with(prefix), "{text}");
    Ok(())
}

#[test]
fn doctor_json_has_install_and_binary() -> TestResult {
    let world = World::new()?;
    let out = world.cmd().args(["doctor", "--json"]).assert().success();
    let v = json_of(&out.get_output().stdout)?;
    let data = &v["data"];
    assert!(
        data["install"].is_string() || data["install_error"].is_string(),
        "{v}"
    );
    assert!(
        data["binary"]
            .as_str()
            .ok_or("binary is not a string")?
            .ends_with("timeshare"),
        "{v}"
    );
    assert_eq!(data["state_schema"], 2);

    let text = stdout_of(world.cmd().arg("doctor"))?;
    assert!(text.contains("install: "), "{text}");
    assert!(text.contains("binary: "), "{text}");
    Ok(())
}

#[test]
fn a_dead_instance_of_schema_1_is_listed_and_the_sweep_removes_it() -> TestResult {
    let world = World::new()?;
    let inst = world.put_web(InstanceState::Ready, None)?;
    let path = world
        .state
        .path()
        .join(format!("instances/{}.json", inst.id.0));
    let raw: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let older = serde_json::json!({"schema": 1, "value": raw["value"]}).to_string();
    fs::write(&path, &older)?;

    let out = stdout_of(world.cmd().args(["--json", "ls"]))?;
    assert!(out.contains(&inst.id.0), "{out}");

    // Nothing runs it: a delete is allowed, though a rewrite is not.
    world.cmd().arg("sweep").assert().success();
    assert!(!path.exists());
    Ok(())
}

#[test]
fn another_state_schema_refuses_commands_but_not_doctor() -> TestResult {
    let world = World::new()?;
    let dir = world.state.path().join("instances");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("future.json"), r#"{"schema":3,"value":{}}"#)?;

    let out = world.cmd().arg("ls").assert().code(19);
    let err = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(
        err.contains(
            "state files have schema 3, written by a newer timeshare; this one uses schema 2; \
             run timeshare update, or restart the session that runs this older binary"
        ),
        "{err}"
    );
    let out = world.cmd().args(["ls", "--json"]).assert().code(19);
    assert_eq!(json_of(&out.get_output().stdout)?["code"], "state_schema");

    let text = stdout_of(world.cmd().arg("doctor"))?;
    assert!(text.contains("future.json"), "{text}");
    // One warning per mismatched file, and no second one about the instance list.
    let mentions: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("schema version 3"))
        .collect();
    assert_eq!(mentions.len(), 1, "{text}");
    assert!(
        mentions[0].starts_with("warning: unreadable state file "),
        "{text}"
    );
    let out = world.cmd().args(["doctor", "--json"]).assert().success();
    let v = json_of(&out.get_output().stdout)?;
    let warnings = v["data"]["warnings"].to_string();
    assert!(warnings.contains("unknown schema version 3"), "{v}");
    Ok(())
}
