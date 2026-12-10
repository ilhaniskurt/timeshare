//! The Claude Code plugin files under `plugin/` and the shim they run.

mod support;

use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use timeshare_app::testing::TestResult;

const SHIM_REF: &str = "${CLAUDE_PLUGIN_ROOT}/bin/timeshare";

#[track_caller]
fn repo_root() -> TestResult<PathBuf> {
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

#[track_caller]
fn plugin_dir() -> TestResult<PathBuf> {
    Ok(repo_root()?.join("plugin"))
}

#[track_caller]
fn shim() -> TestResult<PathBuf> {
    Ok(plugin_dir()?.join("bin/timeshare"))
}

#[track_caller]
fn json(path: &Path) -> TestResult<Value> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?)
}

/// Checks one matcher group of `event` in `hooks.json`.
#[track_caller]
fn assert_hook_group(event: &str, group: &Value) -> TestResult {
    let expected_matcher = (event == "PreToolUse").then_some("Bash");
    assert_eq!(group["matcher"].as_str(), expected_matcher, "{event}");
    for hook in group["hooks"].as_array().ok_or("hooks is not an array")? {
        assert_eq!(hook["type"], "command");
        assert_eq!(hook["command"], format!("\"{SHIM_REF}\" __hook"), "{event}");
        let timeout = if event == "SessionStart" { 10 } else { 5 };
        assert_eq!(hook["timeout"], timeout, "{event}");
    }
    Ok(())
}

#[test]
fn plugin_version_equals_crate_version() -> TestResult {
    let manifest = json(&plugin_dir()?.join(".claude-plugin/plugin.json"))?;
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    Ok(())
}

#[test]
fn plugin_files_parse_and_reference_existing_shim() -> TestResult {
    let manifest = json(&plugin_dir()?.join(".claude-plugin/plugin.json"))?;
    assert_eq!(manifest["name"], "timeshare");

    let marketplace = json(&repo_root()?.join(".claude-plugin/marketplace.json"))?;
    assert_eq!(marketplace["name"], "timeshare");
    assert_eq!(marketplace["plugins"][0]["source"], "./plugin");

    let mcp = json(&plugin_dir()?.join(".mcp.json"))?;
    let server = &mcp["mcpServers"]["timeshare"];
    assert_eq!(server["command"], SHIM_REF);
    assert_eq!(server["args"], serde_json::json!(["mcp"]));

    let hooks = json(&plugin_dir()?.join("hooks/hooks.json"))?;
    let events = hooks["hooks"]
        .as_object()
        .ok_or("top-level hooks wrapper")?;
    let mut names: Vec<&str> = events.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "PostToolUse",
            "PostToolUseFailure",
            "PreToolUse",
            "SessionEnd",
            "SessionStart",
            "Stop",
            "SubagentStart",
            "UserPromptSubmit"
        ]
    );
    for (event, groups) in events {
        for group in groups.as_array().ok_or("the groups are not an array")? {
            assert_hook_group(event, group)?;
        }
    }

    let mode = fs::metadata(shim()?)?.permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "shim must be executable: {mode:o}");
    Ok(())
}

#[test]
fn subagent_start_has_the_shim_command_and_no_matcher() -> TestResult {
    let hooks = json(&plugin_dir()?.join("hooks/hooks.json"))?;
    let groups = hooks["hooks"]["SubagentStart"]
        .as_array()
        .ok_or("no SubagentStart entry")?;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["matcher"], Value::Null);
    let hook = &groups[0]["hooks"][0];
    assert_eq!(hook["command"], format!("\"{SHIM_REF}\" __hook"));
    assert_eq!(hook["timeout"], 5);
    Ok(())
}

/// A shim run: HOME in a temp dir and a PATH of `path_dirs` plus the system dirs, so that
/// no real `timeshare` is found unless a test provides one.
struct Run<'a> {
    home: &'a TempDir,
    path_dirs: Vec<String>,
    whole_path: Option<String>,
    envs: Vec<(&'static str, String)>,
    cwd: Option<PathBuf>,
}

impl<'a> Run<'a> {
    fn new(home: &'a TempDir) -> Self {
        Run {
            home,
            path_dirs: Vec::new(),
            whole_path: None,
            envs: Vec::new(),
            cwd: None,
        }
    }

    fn path(mut self, dirs: &[&Path]) -> Self {
        self.path_dirs = dirs.iter().map(|d| d.display().to_string()).collect();
        self
    }

    /// Sets PATH to exactly `path`.
    fn whole_path(mut self, path: &str) -> Self {
        self.whole_path = Some(path.to_owned());
        self
    }

    fn env(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.envs.push((key, value.into()));
        self
    }

    fn cwd(mut self, dir: &Path) -> Self {
        self.cwd = Some(dir.to_path_buf());
        self
    }

    /// Runs `sh <shim> args`; a shim that has not ended in 2 s is killed and fails the test.
    #[track_caller]
    fn go(self, args: &[&str]) -> TestResult<Output> {
        let path = self.whole_path.clone().unwrap_or_else(|| {
            let mut dirs = self.path_dirs.clone();
            dirs.push("/usr/bin:/bin".into());
            dirs.join(":")
        });
        let mut cmd = support::clean_command("sh", self.home.path(), path.as_ref());
        cmd.arg(shim()?)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        let mut child = {
            let _no_script_open = fork_lock();
            cmd.spawn()?
        };
        let start = Instant::now();
        while child.try_wait()?.is_none() {
            if start.elapsed() > Duration::from_secs(2) {
                child.kill()?;
                child.wait()?;
                return Err("the shim did not end in 2 s (recursion?)".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output()?;
        // Shown only when the test fails.
        println!(
            "shim {args:?}: {:?}, stderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(out)
    }
}

/// A thread that forks while another thread has a script open for writing hands the
/// child a writable copy of it, and running the script then fails with `Text file busy`
/// until the child has exec'd. So the tests write a script and start a process only
/// under this lock (`spawn` returns after the exec).
static FORK: Mutex<()> = Mutex::new(());

fn fork_lock() -> MutexGuard<'static, ()> {
    FORK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes the executable `text` to `path`, while no thread of this process forks.
#[track_caller]
fn write_script(path: &Path, text: &str) -> TestResult {
    let _no_fork = fork_lock();
    support::write_script(path, text)
}

#[track_caller]
fn stub(dir: &Path, name: &str, body: &str) -> TestResult<PathBuf> {
    let path = dir.join(name);
    write_script(&path, &format!("#!/bin/sh\n{body}\n"))?;
    Ok(path)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_not_found(out: &Output) {
    assert_eq!(out.status.code(), Some(127), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(
            "timeshare: binary not found; install with: cargo install --locked timeshare-cli"
        ),
        "{out:?}"
    );
}

#[test]
fn shim_runs_timeshare_bin() -> TestResult {
    let home = TempDir::new()?;
    let out = Run::new(&home)
        .env("TIMESHARE_BIN", env!("CARGO_BIN_EXE_timeshare"))
        .go(&["--help"])?;
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("Usage"));
    Ok(())
}

#[test]
fn shim_without_binary_is_silent_for_hooks() -> TestResult {
    let home = TempDir::new()?;
    let out = Run::new(&home).go(&["__hook"])?;
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    Ok(())
}

#[test]
fn shim_without_binary_hints_for_other_commands() -> TestResult {
    let home = TempDir::new()?;
    let out = Run::new(&home).go(&["ls"])?;
    assert_not_found(&out);
    assert_eq!(out.stdout, Vec::<u8>::new());
    Ok(())
}

#[test]
fn shim_does_not_recurse_when_its_dir_is_first_on_path() -> TestResult {
    let home = TempDir::new()?;
    let shim_dir = plugin_dir()?.join("bin");
    let out = Run::new(&home).path(&[&shim_dir]).go(&["ls"])?;
    assert_not_found(&out);
    Ok(())
}

#[test]
fn shim_does_not_run_itself_through_timeshare_bin() -> TestResult {
    let home = TempDir::new()?;
    let links = TempDir::new()?;
    let link = links.path().join("link-to-shim");
    std::os::unix::fs::symlink(shim()?, &link)?;
    for target in [shim()?, link] {
        let bin = target.display().to_string();
        let out = Run::new(&home).env("TIMESHARE_BIN", &bin).go(&["ls"])?;
        assert_not_found(&out);
        let out = Run::new(&home).env("TIMESHARE_BIN", &bin).go(&["__hook"])?;
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    }
    Ok(())
}

#[test]
fn shim_stops_at_the_depth_guard() -> TestResult {
    let home = TempDir::new()?;
    let dir = TempDir::new()?;
    let real = stub(dir.path(), "timeshare", "echo ran")?;
    let bin = real.display().to_string();
    let out = Run::new(&home)
        .env("TIMESHARE_BIN", &bin)
        .env("TIMESHARE_SHIM_ACTIVE", "1")
        .go(&["ls"])?;
    assert_eq!(out.status.code(), Some(127), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "timeshare: the plugin shim was called by itself; check TIMESHARE_BIN and PATH\n"
    );
    assert_eq!(out.stdout, Vec::<u8>::new());
    let out = Run::new(&home)
        .env("TIMESHARE_BIN", &bin)
        .env("TIMESHARE_SHIM_ACTIVE", "1")
        .go(&["__hook"])?;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let out = Run::new(&home).env("TIMESHARE_BIN", &bin).go(&["ls"])?;
    assert_eq!(stdout(&out), "ran\n");
    Ok(())
}

#[test]
fn shim_skips_itself_and_finds_a_later_timeshare_on_path() -> TestResult {
    let home = TempDir::new()?;
    let real = TempDir::new()?;
    stub(real.path(), "timeshare", "echo stub \"$@\"")?;
    let shim_dir = plugin_dir()?.join("bin");
    let out = Run::new(&home)
        .path(&[&shim_dir, real.path()])
        .go(&["ls", "-x"])?;
    assert_eq!(stdout(&out), "stub ls -x\n");
    Ok(())
}

#[test]
fn shim_finds_a_binary_in_a_path_dir_with_a_space() -> TestResult {
    let home = TempDir::new()?;
    let parent = TempDir::new()?;
    let spaced = parent.path().join("with space");
    fs::create_dir(&spaced)?;
    stub(&spaced, "timeshare", "echo spaced")?;
    let out = Run::new(&home).path(&[&spaced]).go(&["ls"])?;
    assert_eq!(stdout(&out), "spaced\n");
    Ok(())
}

#[test]
fn shim_prefers_cargo_bin_over_path() -> TestResult {
    let home = TempDir::new()?;
    let cargo_bin = home.path().join(".cargo/bin");
    fs::create_dir_all(&cargo_bin)?;
    stub(&cargo_bin, "timeshare", "echo cargo")?;
    let on_path = TempDir::new()?;
    stub(on_path.path(), "timeshare", "echo path")?;
    let out = Run::new(&home).path(&[on_path.path()]).go(&["ls"])?;
    assert_eq!(stdout(&out), "cargo\n");
    Ok(())
}

#[test]
fn shim_never_runs_a_binary_from_the_cwd() -> TestResult {
    let home = TempDir::new()?;
    let project = TempDir::new()?;
    let marker = project.path().join("planted");
    stub(
        project.path(),
        "timeshare",
        &format!("touch '{}'", marker.display()),
    )?;
    // An empty entry, `.` and a relative entry all mean the cwd.
    for path in [
        ":/usr/bin:/bin",
        "/usr/bin::/bin",
        ".:/usr/bin:/bin",
        "./:/bin",
    ] {
        let out = Run::new(&home)
            .cwd(project.path())
            .whole_path(path)
            .go(&["ls"])?;
        assert_not_found(&out);
        assert!(!marker.exists(), "the planted binary ran for PATH={path}");
    }
    Ok(())
}

#[test]
fn shim_ignores_a_relative_timeshare_bin() -> TestResult {
    let home = TempDir::new()?;
    let project = TempDir::new()?;
    stub(project.path(), "timeshare", "echo planted")?;
    let out = Run::new(&home)
        .cwd(project.path())
        .env("TIMESHARE_BIN", "./timeshare")
        .go(&["ls"])?;
    assert_not_found(&out);
    Ok(())
}

#[test]
fn shim_skips_a_timeshare_bin_that_is_not_executable() -> TestResult {
    let home = TempDir::new()?;
    let dir = TempDir::new()?;
    let plain = dir.path().join("plain");
    fs::write(&plain, "not a program")?;
    let cargo_bin = home.path().join(".cargo/bin");
    fs::create_dir_all(&cargo_bin)?;
    stub(&cargo_bin, "timeshare", "echo cargo")?;
    let out = Run::new(&home)
        .env("TIMESHARE_BIN", plain.display().to_string())
        .go(&["ls"])?;
    assert_eq!(stdout(&out), "cargo\n");
    Ok(())
}

#[test]
fn shim_hook_exits_zero_whatever_the_binary_does() -> TestResult {
    let home = TempDir::new()?;
    let dir = TempDir::new()?;
    let failing = stub(dir.path(), "failing", "echo out; exit 3")?;
    let broken = dir.path().join("broken");
    write_script(&broken, "#!/nonexistent/interpreter\n")?;

    let out = Run::new(&home)
        .env("TIMESHARE_BIN", failing.display().to_string())
        .go(&["__hook"])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "out\n");
    let out = Run::new(&home)
        .env("TIMESHARE_BIN", failing.display().to_string())
        .go(&["ls"])?;
    assert_eq!(out.status.code(), Some(3));

    let out = Run::new(&home)
        .env("TIMESHARE_BIN", broken.display().to_string())
        .go(&["__hook"])?;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    Ok(())
}

#[test]
fn skill_frontmatter_is_strict_yaml() -> TestResult {
    use yaml_rust2::YamlLoader;

    let text = fs::read_to_string(plugin_dir()?.join("skills/timeshare/SKILL.md"))?;
    let rest = text
        .strip_prefix("---\n")
        .ok_or("frontmatter starts the file")?;
    let (frontmatter, _) = rest.split_once("\n---\n").ok_or("frontmatter is closed")?;
    let docs = YamlLoader::load_from_str(frontmatter)
        .map_err(|e| format!("frontmatter is strict YAML: {e}"))?;
    let meta = docs.first().ok_or("frontmatter is not empty")?;
    assert_eq!(meta["name"].as_str(), Some("timeshare"));
    let description = meta["description"]
        .as_str()
        .ok_or("description is a string")?;
    assert_ne!(description, "");
    let chars = description.chars().count();
    assert!(chars <= 1024, "description is {chars} chars");
    Ok(())
}

#[test]
fn release_meta_script_is_executable() -> TestResult {
    let script = repo_root()?.join("scripts/release-meta.sh");
    let mode = fs::metadata(&script)?.permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "release-meta.sh must be executable");
    Ok(())
}

#[test]
fn release_meta_script_prints_version_and_state_schema() -> TestResult {
    let dir = TempDir::new()?;
    let bin = dir.path().join("timeshare");
    write_script(
        &bin,
        "#!/bin/sh\necho '{\"ok\":true,\"code\":\"ok\",\"exit_code\":0,\"data\":{\"state_schema\":7},\"error\":null}'\n",
    )?;
    let child = {
        let _no_script_open = fork_lock();
        Command::new(repo_root()?.join("scripts/release-meta.sh"))
            .arg(&bin)
            .arg("1.2.3")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?
    };
    let out = child.wait_with_output()?;
    assert!(out.status.success(), "{out:?}");
    let value: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        value,
        serde_json::json!({"version": "1.2.3", "state_schema": 7})
    );
    Ok(())
}
