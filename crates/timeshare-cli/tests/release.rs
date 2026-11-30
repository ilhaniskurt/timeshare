//! The `dist` receipt probe and the release updater.
//!
//! axoupdater reads the receipt location and the GitHub API base from the process
//! environment, and compares the receipt with `current_exe()`. So each case re-runs this
//! test binary (or a copy of it) as a child with its own environment, and the child runs
//! one ignored `child_*` test. No case reaches a real host: every child gets
//! `TIMESHARE_INSTALLER_GHE_BASE_URL` set to a dead local port and no proxy.

mod support;

use std::io::{self, Read};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use timeshare_app::ports::install::{InstallError, InstallProbe, SourceUpdater, UserPaths};
use timeshare_app::testing::TestResult;
use timeshare_cli::release::{DistReceiptProbe, ReleaseUpdater};
use timeshare_domain::install::{BinaryStep, InstallSource};

const CHILD: &str = "TIMESHARE_RELEASE_TEST_CHILD";
const EXPECT: &str = "TIMESHARE_RELEASE_TEST_EXPECT";
const DEAD: &str = "TIMESHARE_RELEASE_TEST_DEAD_HOST";
const SHORT_TIMEOUTS: &str = "TIMESHARE_RELEASE_TEST_SHORT_TIMEOUTS";
/// A child that runs longer than this has hung; the parent kills it.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);

/// A local URL that refuses connections: a port that was just bound and freed. Port 9
/// would do on most hosts, but some WSL setups drop low ports instead of refusing them,
/// and each request then waits for a timeout.
#[track_caller]
fn dead_host() -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(format!("http://{}", listener.local_addr()?))
}

struct Env {
    dir: TempDir,
}

/// One child run: the ignored test `test` of the test binary `exe`, and what it must find.
struct ChildRun<'a> {
    exe: &'a Path,
    test: &'a str,
    expect: &'a str,
}

impl Env {
    #[track_caller]
    fn new() -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("home"))?;
        std::fs::create_dir_all(dir.path().join("xdg"))?;
        Ok(Self { dir })
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn xdg(&self) -> PathBuf {
        self.dir.path().join("xdg")
    }

    /// Writes a dist receipt in `config/timeshare/` that says `prefix` holds the binary.
    #[track_caller]
    fn receipt(config: &Path, prefix: &Path) -> TestResult<PathBuf> {
        let dir = config.join("timeshare");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("timeshare-receipt.json");
        let body = serde_json::json!({
            "install_prefix": prefix,
            "binaries": ["timeshare"],
            "cdylibs": [],
            "source": {
                "release_type": "github",
                "owner": "owner",
                "name": "timeshare",
                "app_name": "timeshare"
            },
            "version": "0.4.2",
            "provider": { "source": "cargo-dist", "version": "0.30.0" },
            "modify_path": false
        });
        std::fs::write(&path, body.to_string())?;
        Ok(path)
    }

    /// Runs `exe` as a child that runs only the ignored test `test`, with the GitHub API
    /// at a dead local port.
    #[track_caller]
    fn run_child(&self, exe: &Path, test: &str, expect: &str) -> TestResult {
        self.run_child_at(&ChildRun { exe, test, expect }, &dead_host()?, &[])
    }

    /// [`Env::run_child`] with the GitHub API and the release host at `host`.
    #[track_caller]
    fn run_child_at(&self, run: &ChildRun<'_>, host: &str, env: &[(&str, &str)]) -> TestResult {
        let test = run.test;
        let mut command = support::clean_command(run.exe, &self.home(), &support::host_path());
        command
            .args([
                test,
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("XDG_CONFIG_HOME", self.xdg())
            .env("TIMESHARE_INSTALLER_GHE_BASE_URL", host)
            .env(DEAD, host)
            .env("NO_PROXY", "*")
            .env(CHILD, "1")
            .env(EXPECT, run.expect)
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // The guard kills a child that hangs, on every way out of this function.
        let mut child = support::KillOnDrop(command.spawn()?);
        // Read the pipes on threads, so a child that writes a lot never blocks on them.
        let stdout = drain(child.0.stdout.take());
        let stderr = drain(child.0.stderr.take());
        // The `Child` stays here: only its own handle signals it, and only before it is reaped.
        let deadline = Instant::now() + CHILD_DEADLINE;
        let status = loop {
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "child {test} still runs after {CHILD_DEADLINE:?}: it hung"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout.join().map_err(|_| "reader thread panicked")??),
            String::from_utf8_lossy(&stderr.join().map_err(|_| "reader thread panicked")??)
        );
        assert!(status.success(), "child {test} failed:\n{said}");
        assert!(
            said.contains("1 passed"),
            "child {test} ran no test:\n{said}"
        );
        Ok(())
    }
}

/// Reads `pipe` to its end on a thread.
fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut pipe) = pipe {
            pipe.read_to_end(&mut text)?;
        }
        Ok(text)
    })
}

#[track_caller]
fn this_exe() -> TestResult<PathBuf> {
    Ok(std::env::current_exe()?.canonicalize()?)
}

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

#[track_caller]
fn child_paths() -> TestResult<UserPaths> {
    let home = PathBuf::from(std::env::var("HOME")?);
    Ok(UserPaths {
        cargo_home: home.join(".cargo"),
        config_dir: PathBuf::from(std::env::var("XDG_CONFIG_HOME")?),
        state_home: home.join(".local/state"),
        home,
    })
}

#[test]
#[ignore = "run by its parent test in a child process"]
fn child_probe() -> TestResult {
    if !is_child() {
        return Ok(());
    }
    let expect = std::env::var(EXPECT)?;
    let found = DistReceiptProbe.probe(&this_exe()?, &child_paths()?)?;
    match expect.split_once('=') {
        None => assert_eq!(expect, "none", "bad expectation"),
        Some((version, receipt)) => {
            assert_eq!(
                found,
                Some(InstallSource::Release {
                    version: version.to_owned(),
                    receipt: receipt.into(),
                })
            );
            return Ok(());
        }
    }
    assert_eq!(found, None);
    Ok(())
}

#[test]
#[ignore = "run by its parent test in a child process"]
fn child_update() -> TestResult {
    if !is_child() {
        return Ok(());
    }
    let mut updater = ReleaseUpdater::new("owner/timeshare", &std::env::var(DEAD)?);
    let short = std::env::var_os(SHORT_TIMEOUTS).is_some();
    if short {
        updater = updater.with_timeouts(Duration::from_secs(1), Duration::from_secs(1));
    }
    assert_eq!(updater.new_state_schema(&BinaryStep::Release), Ok(None));
    match updater.update(&BinaryStep::Release) {
        Err(InstallError::Tool { tool, message }) => {
            assert_eq!(tool, "release");
            assert!(message.contains("AXOUPDATER_GITHUB_TOKEN"), "{message}");
            if short {
                assert!(message.contains("timed out"), "{message}");
            }
        }
        other => return Err(format!("expected a release tool error, got {other:?}").into()),
    }
    Ok(())
}

/// A local host that accepts connections and never answers.
#[track_caller]
fn hung_host() -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    std::thread::spawn(move || {
        // Never ends: each accepted connection stays open.
        let _held: Vec<TcpStream> = listener.incoming().flatten().collect();
    });
    Ok(url)
}

#[test]
fn no_receipt_is_none() -> TestResult {
    let env = Env::new()?;
    env.run_child(&this_exe()?, "child_probe", "none")?;
    Ok(())
}

#[test]
fn receipt_for_other_exe_is_none() -> TestResult {
    let env = Env::new()?;
    let elsewhere = env.dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere)?;
    // XDG_CONFIG_HOME/timeshare is absent, so axoupdater falls back to ~/.config.
    Env::receipt(&env.home().join(".config"), &elsewhere)?;
    env.run_child(&this_exe()?, "child_probe", "none")?;
    Ok(())
}

#[test]
fn receipt_for_this_exe_is_release() -> TestResult {
    let env = Env::new()?;
    let exe = this_exe()?;
    let receipt = Env::receipt(
        &env.xdg(),
        exe.parent().ok_or("the test binary has no parent dir")?,
    )?;
    env.run_child(&exe, "child_probe", &format!("0.4.2={}", receipt.display()))?;
    Ok(())
}

#[test]
fn unreachable_release_host_leaves_binary() -> TestResult {
    let env = Env::new()?;
    let app = env.dir.path().join("app");
    std::fs::create_dir_all(&app)?;
    let copy = app.join("timeshare");
    std::fs::copy(this_exe()?, &copy)?;
    let before = std::fs::read(&copy)?;
    Env::receipt(&env.xdg(), &app.canonicalize()?)?;
    env.run_child(&copy, "child_update", "")?;
    assert!(std::fs::read(&copy)? == before, "the binary changed");
    Ok(())
}

#[test]
fn hung_release_host_times_out_and_leaves_binary() -> TestResult {
    let env = Env::new()?;
    let app = env.dir.path().join("app");
    std::fs::create_dir_all(&app)?;
    let copy = app.join("timeshare");
    std::fs::copy(this_exe()?, &copy)?;
    let before = std::fs::read(&copy)?;
    Env::receipt(&env.xdg(), &app.canonicalize()?)?;
    let host = hung_host()?;
    let run = ChildRun {
        exe: &copy,
        test: "child_update",
        expect: "",
    };
    env.run_child_at(&run, &host, &[(SHORT_TIMEOUTS, "1")])?;
    assert!(std::fs::read(&copy)? == before, "the binary changed");
    Ok(())
}

#[test]
fn empty_repository_fails_without_network() -> TestResult {
    let updater = ReleaseUpdater::new("", &dead_host()?);
    assert_eq!(
        updater.update(&BinaryStep::Release),
        Err(InstallError::Tool {
            tool: "release".into(),
            message: "this build has no GitHub repository configured".into(),
        })
    );
    assert_eq!(updater.new_state_schema(&BinaryStep::Release), Ok(None));
    Ok(())
}

#[test]
fn handles_only_release_steps() -> TestResult {
    let updater = ReleaseUpdater::new("owner/timeshare", &dead_host()?);
    assert!(updater.handles(&BinaryStep::Release));
    assert!(!updater.handles(&BinaryStep::CargoGit {
        url: "https://example.invalid/x".into()
    }));
    assert!(!updater.handles(&BinaryStep::Skip));
    Ok(())
}
