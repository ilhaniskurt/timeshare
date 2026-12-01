//! The Claude Code harness, against a fake `claude` shell script.

mod common;

use common::write_script;

use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use tempfile::TempDir;
use timeshare_app::ports::harness::Harness;
use timeshare_app::ports::install::{InstallError, InstallPhase, InstallProgress, Unobserved};
use timeshare_app::testing::{RecordingObserver, TestResult, expect_err};
use timeshare_domain::install::{HarnessStatus, MarketplaceSource, PluginStep};
use timeshare_infra::ClaudeCodeHarness;

/// The JSON `claude plugin marketplace list --json` printed for a directory source (2.1.332).
const DIR_MARKETPLACE: &str = r#"[
  {"name": "other", "source": "github", "repo": "x/y", "installLocation": "/o"},
  {"name": "timeshare", "source": "directory", "path": "/src/ts", "installLocation": "/src/ts"}
]"#;
const GITHUB_MARKETPLACE: &str = r#"[
  {"name": "timeshare", "source": "github", "repo": "o/timeshare", "installLocation": "/m"}
]"#;
const PINNED_MARKETPLACE: &str = r#"[
  {"name": "timeshare", "source": "github", "repo": "o/timeshare", "ref": "v0.1.0", "installLocation": "/m"}
]"#;
const PLUGINS: &str = r#"[
  {"id": "other@timeshare", "version": "9.9.9", "scope": "user", "enabled": true},
  {"id": "timeshare@timeshare", "version": "0.1.0", "scope": "user", "enabled": true,
   "installPath": "/p"}
]"#;

/// Plugins of another marketplace: `timeshare@timeshare` is not installed.
const OTHER_PLUGINS: &str = r#"[
  {"id": "timeshare@other", "version": "9.9.9", "scope": "user", "enabled": true}
]"#;

/// Tests that run scripts go one at a time. A thread that forks while another thread has
/// a script open for writing hands the child a writable copy of it, and running the script
/// then fails with `Text file busy` until the child has exec'd.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Fake {
    dir: TempDir,
    _serial: MutexGuard<'static, ()>,
}

impl Fake {
    /// A fake `claude` that logs each argv line to `log` and prints the canned JSON.
    #[track_caller]
    fn new(marketplaces: &str, plugins: &str) -> TestResult<Self> {
        let serial = serial();
        let dir = TempDir::new()?;
        let d = dir.path();
        fs::write(d.join("marketplaces.json"), marketplaces)?;
        fs::write(d.join("plugins.json"), plugins)?;
        let script = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/log"
case "$*" in
  "plugin marketplace list --json") cat "$D/marketplaces.json" ;;
  "plugin list --json") cat "$D/plugins.json" ;;
  *)
    if [ -f "$D/fail" ]; then cat "$D/fail" >&2; exit 1; fi
    ;;
esac
"#,
            d.display()
        );
        write_script(&d.join("claude"), &script)?;
        Ok(Self {
            dir,
            _serial: serial,
        })
    }

    fn harness(&self) -> ClaudeCodeHarness {
        ClaudeCodeHarness {
            claude: self.dir.path().join("claude"),
            marketplace: "timeshare".into(),
            plugin: "timeshare".into(),
        }
    }

    /// The argv lines run so far, without the read-only list calls.
    fn mutations(&self) -> Vec<String> {
        let text = fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        text.lines()
            .filter(|l| !l.ends_with("list --json"))
            .map(str::to_owned)
            .collect()
    }
}

fn dir_source() -> MarketplaceSource {
    MarketplaceSource::Directory("/src/ts".into())
}

fn github(git_ref: Option<&str>) -> MarketplaceSource {
    MarketplaceSource::GitHub {
        repo: "o/timeshare".into(),
        git_ref: git_ref.map(str::to_owned),
    }
}

#[test]
fn name_is_cc() -> TestResult {
    assert_eq!(Fake::new("[]", "[]")?.harness().name(), "cc");
    Ok(())
}

#[test]
fn status_not_installed() -> TestResult {
    let fake = Fake::new(
        r#"[{"name": "other", "source": "github", "repo": "x/y"}]"#,
        "[]",
    )?;
    assert_eq!(fake.harness().status()?, HarnessStatus::NotInstalled);
    Ok(())
}

#[test]
fn status_directory_marketplace() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, PLUGINS)?;
    assert_eq!(
        fake.harness().status()?,
        HarnessStatus::Installed {
            marketplace: dir_source(),
            plugin_version: Some("0.1.0".into()),
        }
    );
    Ok(())
}

#[test]
fn status_marketplace_without_plugin_is_partial() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, OTHER_PLUGINS)?;
    assert_eq!(
        fake.harness().status()?,
        HarnessStatus::Partial {
            marketplace: dir_source(),
        }
    );
    Ok(())
}

#[test]
fn status_plugin_without_version_is_installed() -> TestResult {
    let fake = Fake::new(
        DIR_MARKETPLACE,
        r#"[{"id": "timeshare@timeshare", "scope": "user"}]"#,
    )?;
    assert_eq!(
        fake.harness().status()?,
        HarnessStatus::Installed {
            marketplace: dir_source(),
            plugin_version: None,
        }
    );
    Ok(())
}

#[test]
fn finish_installs_only_the_plugin() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, OTHER_PLUGINS)?;
    let h = fake.harness();
    assert_eq!(
        h.finish_commands(),
        vec![vec!["claude", "plugin", "install", "timeshare@timeshare"]]
    );
    h.finish(&Unobserved)?;
    assert_eq!(fake.mutations(), ["plugin install timeshare@timeshare"]);
    Ok(())
}

#[test]
fn status_github_marketplace_with_version() -> TestResult {
    let fake = Fake::new(GITHUB_MARKETPLACE, PLUGINS)?;
    assert_eq!(
        fake.harness().status()?,
        HarnessStatus::Installed {
            marketplace: github(None),
            plugin_version: Some("0.1.0".into()),
        }
    );
    Ok(())
}

#[test]
fn status_reads_the_pinned_ref() -> TestResult {
    let fake = Fake::new(PINNED_MARKETPLACE, PLUGINS)?;
    assert_eq!(
        fake.harness().status()?,
        HarnessStatus::Installed {
            marketplace: github(Some("v0.1.0")),
            plugin_version: Some("0.1.0".into()),
        }
    );
    Ok(())
}

#[test]
fn install_commands_for_each_source() -> TestResult {
    let h = Fake::new("[]", "[]")?.harness();
    let cmds = |m| h.install_commands(&m);
    assert_eq!(
        cmds(dir_source()),
        vec![
            vec!["claude", "plugin", "marketplace", "add", "/src/ts"],
            vec!["claude", "plugin", "install", "timeshare@timeshare"],
        ]
    );
    assert_eq!(
        cmds(github(Some("v0.1.0")))[0],
        vec![
            "claude",
            "plugin",
            "marketplace",
            "add",
            "o/timeshare#v0.1.0"
        ]
    );
    assert_eq!(
        cmds(github(None))[0],
        vec!["claude", "plugin", "marketplace", "add", "o/timeshare"]
    );
    Ok(())
}

#[test]
fn install_runs_add_then_install() -> TestResult {
    let fake = Fake::new("[]", "[]")?;
    fake.harness().install(&dir_source(), &Unobserved)?;
    assert_eq!(
        fake.mutations(),
        [
            "plugin marketplace add /src/ts",
            "plugin install timeshare@timeshare"
        ]
    );
    Ok(())
}

/// A marketplace directory with the plugin in `plugin/`, and Claude Code's copy of it.
#[track_caller]
fn plugin_copy(fake: &Fake) -> TestResult<(PathBuf, PathBuf)> {
    let (source, copy) = (fake.dir.path().join("src"), fake.dir.path().join("copy"));
    fs::create_dir_all(source.join(".claude-plugin"))?;
    fs::write(
        source.join(".claude-plugin/marketplace.json"),
        r#"{"plugins": [{"name": "other", "source": "./x"}, {"name": "timeshare", "source": "./plugin"}]}"#,
    )?;
    for dir in [source.join("plugin"), copy.clone()] {
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("SKILL.md"), "text")?;
    }
    fs::write(
        fake.dir.path().join("plugins.json"),
        format!(
            r#"[{{"id": "timeshare@timeshare", "version": "0.1.0", "installPath": "{}"}}]"#,
            copy.display()
        ),
    )?;
    Ok((source, copy))
}

#[test]
fn a_plugin_with_the_files_of_its_directory_is_current() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, "[]")?;
    let (source, copy) = plugin_copy(&fake)?;
    let m = MarketplaceSource::Directory(source.clone());
    assert!(fake.harness().is_current(&m));
    fs::create_dir(copy.join(".in_use"))?;
    assert!(fake.harness().is_current(&m));
    fs::write(source.join("plugin/SKILL.md"), "other")?;
    assert!(!fake.harness().is_current(&m));
    assert_eq!(fake.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn a_plugin_that_cannot_be_compared_is_not_current() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, "[]")?;
    let (source, _) = plugin_copy(&fake)?;
    // No entry, no path, no marketplace file.
    for plugins in ["[]", PLUGINS, r#"[{"id": "timeshare@timeshare"}]"#] {
        fs::write(fake.dir.path().join("plugins.json"), plugins)?;
        let m = MarketplaceSource::Directory(source.clone());
        assert!(!fake.harness().is_current(&m), "{plugins}");
    }
    plugin_copy(&fake)?;
    fs::remove_file(source.join(".claude-plugin/marketplace.json"))?;
    assert!(
        !fake
            .harness()
            .is_current(&MarketplaceSource::Directory(source))
    );
    Ok(())
}

#[test]
fn a_github_plugin_is_never_compared() -> TestResult {
    let fake = Fake::new(GITHUB_MARKETPLACE, PLUGINS)?;
    assert!(!fake.harness().is_current(&github(None)));
    assert!(!fake.dir.path().join("log").exists());
    Ok(())
}

#[test]
fn local_update_reinstalls() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, PLUGINS)?;
    fake.harness()
        .update(&dir_source(), &PluginStep::Reinstall, &Unobserved)?;
    assert_eq!(
        fake.mutations(),
        [
            "plugin marketplace update timeshare",
            "plugin uninstall timeshare@timeshare",
            "plugin install timeshare@timeshare"
        ]
    );
    Ok(())
}

#[test]
fn github_update_runs_plugin_update() -> TestResult {
    let fake = Fake::new(GITHUB_MARKETPLACE, PLUGINS)?;
    fake.harness().update(
        &github(None),
        &PluginStep::Update { git_ref: None },
        &Unobserved,
    )?;
    assert_eq!(
        fake.mutations(),
        [
            "plugin marketplace update timeshare",
            "plugin update timeshare@timeshare"
        ]
    );
    Ok(())
}

#[test]
fn github_update_to_the_pinned_ref_only_updates() -> TestResult {
    let fake = Fake::new(PINNED_MARKETPLACE, PLUGINS)?;
    let step = PluginStep::Update {
        git_ref: Some("v0.1.0".into()),
    };
    fake.harness().update(&github(None), &step, &Unobserved)?;
    assert_eq!(
        fake.mutations(),
        [
            "plugin marketplace update timeshare",
            "plugin update timeshare@timeshare"
        ]
    );
    Ok(())
}

#[test]
fn github_update_to_a_new_ref_moves_the_pin() -> TestResult {
    let fake = Fake::new(PINNED_MARKETPLACE, PLUGINS)?;
    let step = PluginStep::Update {
        git_ref: Some("v0.2.0".into()),
    };
    fake.harness().update(&github(None), &step, &Unobserved)?;
    assert_eq!(
        fake.mutations(),
        [
            "plugin uninstall timeshare@timeshare",
            "plugin marketplace remove timeshare",
            "plugin marketplace add o/timeshare#v0.2.0",
            "plugin install timeshare@timeshare"
        ]
    );
    Ok(())
}

#[test]
fn update_with_a_step_that_changes_nothing_runs_nothing() -> TestResult {
    let fake = Fake::new(GITHUB_MARKETPLACE, PLUGINS)?;
    for step in [PluginStep::Skip, PluginStep::NotSetUp] {
        fake.harness().update(&github(None), &step, &Unobserved)?;
    }
    assert_eq!(fake.mutations(), Vec::<String>::new());
    Ok(())
}

#[test]
fn remove_uninstalls_then_removes_marketplace() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, PLUGINS)?;
    fake.harness().remove(&Unobserved)?;
    assert_eq!(
        fake.mutations(),
        [
            "plugin uninstall timeshare@timeshare",
            "plugin marketplace remove timeshare"
        ]
    );
    Ok(())
}

#[test]
fn remove_without_plugin_only_removes_marketplace() -> TestResult {
    let fake = Fake::new(DIR_MARKETPLACE, OTHER_PLUGINS)?;
    fake.harness().remove(&Unobserved)?;
    assert_eq!(fake.mutations(), ["plugin marketplace remove timeshare"]);
    Ok(())
}

#[test]
fn missing_claude_is_external_error() -> TestResult {
    let h = ClaudeCodeHarness {
        claude: PathBuf::from("/nonexistent/claude"),
        marketplace: "timeshare".into(),
        plugin: "timeshare".into(),
    };
    let expected = InstallError::Tool {
        tool: "claude".into(),
        message: "claude is not on PATH; install Claude Code first".into(),
    };
    assert_eq!(expect_err(h.status())?, expected);
    assert_eq!(expect_err(h.install(&dir_source(), &Unobserved))?, expected);
    assert_eq!(expect_err(h.remove(&Unobserved))?, expected);
    Ok(())
}

#[test]
fn unexpected_json_is_a_parse_error() -> TestResult {
    for (marketplaces, plugins) in [
        ("not json", "[]"),
        (r#"{"name": "timeshare"}"#, "[]"),
        (r#"[{"name": "timeshare", "source": "github"}]"#, "[]"),
        (r#"[{"name": "timeshare", "source": "directory"}]"#, "[]"),
        (
            r#"[{"name": "timeshare", "source": "git", "url": "u"}]"#,
            "[]",
        ),
        (GITHUB_MARKETPLACE, "not json"),
        (GITHUB_MARKETPLACE, r#"{"id": "timeshare@timeshare"}"#),
    ] {
        let err = expect_err(Fake::new(marketplaces, plugins)?.harness().status())?;
        assert!(
            matches!(err, InstallError::Parse(_)),
            "{marketplaces} {plugins}: {err:?}"
        );
    }
    Ok(())
}

#[test]
fn a_foreign_marketplace_source_is_named_with_the_remove_command() -> TestResult {
    let remove = "claude plugin marketplace remove timeshare";
    for (marketplaces, found) in [
        (
            r#"[{"name": "timeshare", "source": "git", "url": "u"}]"#,
            r#"source "git""#,
        ),
        (r#"[{"name": "timeshare"}]"#, "no source field"),
    ] {
        let err = expect_err(Fake::new(marketplaces, "[]")?.harness().status())?;
        let InstallError::Parse(message) = err else {
            return Err(format!("{marketplaces}: not a Parse error: {err:?}").into());
        };
        assert!(message.contains(found), "{message}");
        assert!(message.contains(remove), "{message}");
        assert!(!message.contains("Some("), "{message}");
    }
    Ok(())
}

#[test]
fn a_failing_command_carries_its_stderr() -> TestResult {
    let fake = Fake::new("[]", "[]")?;
    fs::write(
        fake.dir.path().join("fail"),
        "first\nFailed to add marketplace\n",
    )?;
    let err = expect_err(fake.harness().install(&dir_source(), &Unobserved))?;
    assert_eq!(
        err,
        InstallError::Tool {
            tool: "claude".into(),
            message: "first\nFailed to add marketplace".into(),
        }
    );
    // The install stops at the first failure.
    assert_eq!(fake.mutations(), ["plugin marketplace add /src/ts"]);
    Ok(())
}

#[test]
fn each_mutating_command_is_reported_with_its_command_line() -> TestResult {
    let fake = Fake::new(PINNED_MARKETPLACE, PLUGINS)?;
    let seen = RecordingObserver::new();
    let step = PluginStep::Update {
        git_ref: Some("v0.2.0".into()),
    };
    fake.harness().update(&github(None), &step, &seen)?;
    let want: Vec<InstallProgress> = [
        "claude plugin uninstall timeshare@timeshare",
        "claude plugin marketplace remove timeshare",
        "claude plugin marketplace add o/timeshare#v0.2.0",
        "claude plugin install timeshare@timeshare",
    ]
    .map(|line| InstallProgress::new(InstallPhase::Plugin).detail(line))
    .to_vec();
    // The read-only `list --json` calls that decide the repin are not reported.
    assert_eq!(seen.seen(), want);
    Ok(())
}

#[test]
fn remove_reports_the_uninstall_and_the_marketplace_removal_but_not_the_status_reads() -> TestResult
{
    // `remove` reads `plugin list --json` first: that read is not reported.
    let fake = Fake::new(DIR_MARKETPLACE, PLUGINS)?;
    let seen = RecordingObserver::new();
    fake.harness().remove(&seen)?;
    let all = seen.seen();
    let details: Vec<Option<&str>> = all.iter().map(|p| p.detail.as_deref()).collect();
    assert_eq!(
        details,
        [
            Some("claude plugin uninstall timeshare@timeshare"),
            Some("claude plugin marketplace remove timeshare")
        ]
    );
    assert!(all.iter().all(|p| p.phase == InstallPhase::Plugin));
    Ok(())
}
