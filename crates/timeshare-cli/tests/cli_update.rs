//! `timeshare update`, run as the real binary against a fake `cargo` and a fake `claude`.
//!
//! SAFETY: the real binary runs `cargo` and `claude` from PATH. Every test clears the
//! environment, puts the fakes first on PATH and uses temp HOME, `CARGO_HOME`, config and
//! state dirs, so the real `cargo install --force` and the real Claude Code config are
//! never reached. Never run `timeshare update` by hand outside such a test.
//!
//! The binary is registered as a local-path install in the temp `CARGO_HOME`: its
//! `bin/timeshare` is a symlink to the test binary, and `.crates2.json` points at a temp
//! git checkout.

mod support;

use assert_cmd::Command;
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use support::install::{FAKE_CARGO, FAKE_CLAUDE, InstallWorld};
use tempfile::TempDir;
use timeshare_app::testing::TestResult;

const FAKES: &[(&str, &str)] = &[("cargo", FAKE_CARGO), ("claude", FAKE_CLAUDE)];

/// `timeshare update <args>` with the fakes first on PATH.
fn update(world: &InstallWorld, args: &[&str]) -> Command {
    update_with_path(world, &world.fakes_first(), args)
}

/// [`update`] with an explicit PATH.
fn update_with_path(world: &InstallWorld, path: &OsStr, args: &[&str]) -> Command {
    world.command(path, &[&["update"], args].concat())
}

/// The argv lines the fake `cargo` logged, probes included.
fn cargo_log(world: &InstallWorld) -> Vec<String> {
    world
        .log()
        .into_iter()
        .filter(|l| l.starts_with("cargo "))
        .collect()
}

fn cargo_install_line(world: &InstallWorld) -> String {
    format!(
        "cargo install --path {}/crates/timeshare-cli --locked --force",
        world.checkout().display()
    )
}

/// The binary row of a rebuild: the fake cargo reinstalls this same binary, so the version
/// stays, and the commits tell the builds apart.
#[track_caller]
fn assert_rebuilt(text: &str, prefix: &str) {
    let v = env!("CARGO_PKG_VERSION");
    let row = text
        .lines()
        .find(|l| l.contains(&format!("{prefix}{v} (")))
        .unwrap_or_default();
    assert!(row.contains(&format!(" → {v} (")), "{text}");
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn update_check_changes_nothing() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &["--check"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), Vec::<String>::new());
    // `--check` never builds: cargo is not run at all.
    assert_eq!(cargo_log(&world), Vec::<String>::new());
    let text = stdout_of(&out);
    for row in ["binary", "plugin", "state", "running"] {
        assert!(text.contains(row), "{row}: {text}");
    }
    assert!(text.contains("local checkout"), "{text}");
    assert!(text.contains("state    checked during update"), "{text}");
    assert!(text.contains("0.1.0"), "{text}");
    Ok(())
}

#[test]
fn update_check_with_other_schema_reports_and_does_not_exit_19() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let dir = world.state.path().join("instances");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("future.json"), r#"{"schema":2,"value":{}}"#)?;

    let out = update(&world, &["--check"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let text = stdout_of(&out);
    assert!(
        text.contains("state    found schema 2 files; this timeshare uses schema 1"),
        "{text}"
    );
    assert!(text.contains("running  1 unreadable, schema 2"), "{text}");

    let out = update(&world, &["--check", "--json"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let env: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        env["data"]["other_schema_files"],
        serde_json::json!({"2": 1})
    );

    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    Ok(())
}

#[test]
fn update_reads_the_new_schema_after_the_progress_line() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.new_schema(2)?;
    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("schema 1 → 2"),
        "{}",
        stdout_of(&out)
    );
    // The schema probe builds into a temp root before the install itself.
    let cargo = cargo_log(&world);
    assert_eq!(cargo.len(), 2, "{cargo:?}");
    assert!(cargo[0].contains(" --root "), "{cargo:?}");
    assert_eq!(cargo[1], cargo_install_line(&world));
    Ok(())
}

#[test]
fn update_plugin_only_never_builds() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.new_schema(2)?;
    let out = update(&world, &["--yes", "--plugin-only"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(cargo_log(&world), Vec::<String>::new());
    Ok(())
}

#[test]
fn update_check_json_envelope() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &["--check", "--json"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let env: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["result"], "checked");
    assert_eq!(env["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(env["data"]["running"], serde_json::json!([]));
    Ok(())
}

#[test]
fn update_without_tty_or_yes_exits_22() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &[]).output()?;
    assert_eq!(out.status.code(), Some(22), "{}", stderr_of(&out));
    assert!(stderr_of(&out).contains("--yes"), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn update_yes_local_runs_cargo_then_reinstall() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            cargo_install_line(&world),
            "plugin marketplace update timeshare".to_owned(),
            "plugin uninstall timeshare@timeshare".to_owned(),
            "plugin install timeshare@timeshare".to_owned(),
        ]
    );
    let text = stdout_of(&out);
    assert_rebuilt(&text, "");
    assert!(text.contains("restart Claude Code"), "{text}");
    assert!(
        stderr_of(&out).contains("building timeshare with cargo; this can take a minute"),
        "{}",
        stderr_of(&out)
    );
    Ok(())
}

#[test]
fn update_binary_only_runs_no_claude_mutation() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &["--yes", "--binary-only"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), [cargo_install_line(&world)]);
    Ok(())
}

#[test]
fn update_plugin_only_runs_no_cargo_install() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &["--yes", "--plugin-only"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(
        world.mutations(),
        [
            "plugin marketplace update timeshare",
            "plugin uninstall timeshare@timeshare",
            "plugin install timeshare@timeshare",
        ]
    );
    assert!(!stderr_of(&out).contains("building"), "{}", stderr_of(&out));
    Ok(())
}

/// The plugin is installed from the checkout, and Claude Code's copy has the same files.
#[track_caller]
fn with_current_plugin(world: &InstallWorld) -> TestResult {
    let checkout = world.checkout();
    world.installed_from(&checkout)?;
    let copy = world.fake.path().join("copy");
    fs::create_dir_all(checkout.join(".claude-plugin"))?;
    fs::write(
        checkout.join(".claude-plugin/marketplace.json"),
        r#"{"plugins": [{"name": "timeshare", "source": "./plugin"}]}"#,
    )?;
    for dir in [checkout.join("plugin"), copy.clone()] {
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("SKILL.md"), "text")?;
    }
    world.plugins(&format!(
        r#"[{{"id": "timeshare@timeshare", "version": "0.1.0", "installPath": "{}"}}]"#,
        copy.display()
    ))
}

#[test]
fn update_leaves_a_current_plugin_alone_unless_forced() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    with_current_plugin(&world)?;
    let out = update(&world, &["--yes", "--plugin-only"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let text = stdout_of(&out);
    assert!(text.contains("update: up to date"), "{text}");
    assert!(text.contains("nothing to update"), "{text}");
    assert_eq!(world.mutations(), Vec::<String>::new());

    let out = update(&world, &["--yes", "--plugin-only", "--force"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert!(stdout_of(&out).contains("plugin: reinstalled"));

    fs::write(world.checkout().join("plugin/SKILL.md"), "new")?;
    let out = update(&world, &["--check"]).output()?;
    let text = stdout_of(&out);
    assert!(
        text.contains("marketplace update, then reinstall"),
        "{text}"
    );
    Ok(())
}

#[test]
fn update_binary_only_and_plugin_only_conflict() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = update(&world, &["--binary-only", "--plugin-only"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

#[test]
fn update_without_a_set_up_plugin_updates_only_the_binary() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), [cargo_install_line(&world)]);
    assert!(
        stdout_of(&out).contains("not set up"),
        "{}",
        stdout_of(&out)
    );
    Ok(())
}

#[test]
fn update_unknown_install_exits_21() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    fs::remove_file(world.cargo_home.path().join(".crates2.json"))?;
    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(21), "{}", stderr_of(&out));
    assert!(stderr_of(&out).contains("cargo install --path"));
    assert_eq!(world.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn update_unknown_install_exits_21_before_asking() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    fs::remove_file(world.cargo_home.path().join(".crates2.json"))?;
    let out = update(&world, &[]).output()?;
    assert_eq!(out.status.code(), Some(21), "{}", stderr_of(&out));
    Ok(())
}

#[test]
fn update_runs_in_agent_session_with_yes() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    let out = update(&world, &["--yes"])
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_SESSION_ID", "s1")
        .output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations().len(), 4);
    Ok(())
}

#[test]
fn update_cargo_failure_exits_20_and_leaves_the_plugin() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.flag("cargo_fail")?;
    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(20), "{}", stderr_of(&out));
    assert!(
        stderr_of(&out).contains("could not compile"),
        "{}",
        stderr_of(&out)
    );
    assert_eq!(world.mutations(), [cargo_install_line(&world)]);
    Ok(())
}

#[test]
fn update_plugin_failure_after_binary_exits_20_with_the_rerun_command() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.flag("claude_fail")?;
    let out = update(&world, &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(20), "{}", stderr_of(&out));
    let text = stdout_of(&out);
    assert_rebuilt(&text, "");
    assert!(text.contains("no network"), "{text}");
    assert!(text.contains("timeshare update --plugin-only"), "{text}");
    Ok(())
}

#[test]
fn update_plugin_failure_json_has_data_and_error() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.flag("claude_fail")?;
    let out = update(&world, &["--yes", "--json"]).output()?;
    assert_eq!(out.status.code(), Some(20), "{}", stderr_of(&out));
    let env: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(env["ok"], false);
    assert_eq!(env["code"], "external_failed");
    assert_eq!(env["data"]["result"], "partial");
    assert!(
        env["error"]["message"]
            .as_str()
            .ok_or("the error message is not a string")?
            .contains("timeshare update --plugin-only")
    );
    Ok(())
}

/// The sum of the global telemetry counter `name` over every day file.
#[track_caller]
fn counter(world: &InstallWorld, name: &str) -> TestResult<u64> {
    let Ok(days) = fs::read_dir(world.state.path().join("telemetry").join("days")) else {
        return Ok(0);
    };
    let mut sum = 0;
    for entry in days {
        let text = fs::read_to_string(entry?.path())?;
        let file: Value = serde_json::from_str(&text)?;
        sum += file["value"]["global"]["counters"][name]
            .as_u64()
            .unwrap_or(0);
    }
    Ok(sum)
}

#[test]
fn update_plugin_failure_records_the_printed_error_code() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    world.installed_from(&world.checkout())?;
    world.flag("claude_fail")?;
    let out = update(&world, &["--yes", "--json"]).output()?;
    assert_eq!(out.status.code(), Some(20), "{}", stderr_of(&out));
    assert_eq!(counter(&world, "cmd.human.cli.update")?, 1);
    assert_eq!(counter(&world, "err.external_failed")?, 1);
    assert_eq!(counter(&world, "err.internal")?, 0);
    Ok(())
}

#[test]
fn update_without_claude_still_updates_binary() -> TestResult {
    let world = InstallWorld::new(FAKES)?;
    // No `claude` anywhere on PATH: the fake dir has only `cargo`, and the tools dir only
    // what the fake cargo and the binary run. The real `claude` is never reachable.
    fs::remove_file(world.fake.path().join("claude"))?;
    let tools = TempDir::new()?;
    for tool in ["sh", "cat", "mkdir", "chmod", "git"] {
        let found = ["/usr/bin", "/bin"]
            .iter()
            .map(|d| Path::new(d).join(tool))
            .find(|p| p.exists())
            .ok_or_else(|| format!("no {tool}"))?;
        symlink(found, tools.path().join(tool))?;
    }
    let path = format!("{}:{}", world.fake.path().display(), tools.path().display());
    let out = update_with_path(&world, path.as_ref(), &["--yes"]).output()?;
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(world.mutations(), [cargo_install_line(&world)]);
    let text = stdout_of(&out);
    assert!(text.contains("plugin: skipped ("), "{text}");
    assert_rebuilt(&text, "binary: ");
    Ok(())
}
