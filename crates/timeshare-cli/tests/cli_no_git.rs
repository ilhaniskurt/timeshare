//! The binary with no `git` on PATH: outside a checkout it works, inside one it says to
//! install git.

mod support;

use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};
use tempfile::TempDir;
use timeshare_app::testing::TestResult;

const CONFIG: &str = r#"name = "demo"

[services.web]
runtime = "command"
cmd = ["sleep", "600"]
"#;

const INSTALL_GIT: &str = "is a git checkout, but the `git` command was not found on PATH";

struct World {
    state: TempDir,
    home: TempDir,
    /// An empty directory: PATH has no programs at all, so certainly no git.
    empty_path: TempDir,
    plain: TempDir,
    repo: TempDir,
}

impl World {
    #[track_caller]
    fn new() -> TestResult<Self> {
        let world = Self {
            state: TempDir::new()?,
            home: TempDir::new()?,
            empty_path: TempDir::new()?,
            plain: TempDir::new()?,
            repo: TempDir::new()?,
        };
        fs::write(world.plain.path().join("timeshare.toml"), CONFIG)?;
        fs::write(world.repo.path().join("timeshare.toml"), CONFIG)?;
        // The repo is made while git is still on the test's own PATH.
        support::git(world.repo.path(), &["init", "-q"])?;
        Ok(world)
    }

    #[track_caller]
    fn run(&self, dir: &Path, args: &[&str], stdin: Option<&str>) -> TestResult<Output> {
        let path = self.empty_path.path().as_os_str();
        let mut cmd = support::timeshare(self.home.path(), self.state.path(), dir, path);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let input = stdin.unwrap_or_default().to_owned();
        let mut pipe = child.stdin.take().ok_or("the child has no stdin pipe")?;
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            pipe.write_all(input.as_bytes())
        });
        let out = child.wait_with_output()?;
        support::written_or_closed(writer.join().map_err(|_| "stdin writer panicked")?)?;
        Ok(out)
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn outside_a_checkout_commands_work_without_git() -> TestResult {
    let w = World::new()?;
    let dir = w.plain.path();

    let doctor = w.run(dir, &["doctor"], None)?;
    assert!(doctor.status.success(), "{}", text(&doctor));
    assert!(
        text(&doctor).contains("config: demo (1 services)"),
        "{}",
        text(&doctor)
    );

    let ls = w.run(dir, &["ls", "--session", "s1"], None)?;
    assert!(ls.status.success(), "{}", text(&ls));
    assert!(!text(&ls).contains("git"), "{}", text(&ls));
    Ok(())
}

#[test]
fn inside_a_checkout_commands_say_to_install_git() -> TestResult {
    let w = World::new()?;
    let dir = w.repo.path();

    for args in [
        &["doctor"][..],
        &["ls", "--session", "s1"],
        &["up", "--session", "s1"],
    ] {
        let out = w.run(dir, args, None)?;
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        let said = text(&out);
        assert!(said.contains(INSTALL_GIT), "{args:?}: {said}");
        assert!(!said.contains("os error"), "{args:?}: {said}");
    }
    Ok(())
}

#[test]
fn listing_every_project_needs_no_git() -> TestResult {
    let w = World::new()?;

    let out = w.run(w.repo.path(), &["ls", "--all-projects"], None)?;

    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains(INSTALL_GIT), "warns: {}", text(&out));
    Ok(())
}

#[test]
fn session_start_tells_the_agent_to_install_git() -> TestResult {
    let w = World::new()?;
    let dir = fs::canonicalize(w.repo.path())?;
    let input = serde_json::json!({
        "session_id": "s1",
        "cwd": dir,
        "hook_event_name": "SessionStart",
        "source": "startup",
    })
    .to_string();

    let out = w.run(&dir, &["__hook"], Some(&input))?;

    assert!(out.status.success(), "{}", text(&out));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|_| text(&out))?;
    let context = json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .ok_or("additionalContext is not a string")?;
    assert!(context.starts_with("[timeshare] "), "{context}");
    assert!(context.contains(INSTALL_GIT), "{context}");
    Ok(())
}
