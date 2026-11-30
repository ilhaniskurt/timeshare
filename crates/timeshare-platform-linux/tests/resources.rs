//! The resource probe and the `wait4` usage, with real processes.

#[path = "common/pid.rs"]
mod pid;

use nix::sys::signal::{Signal, killpg};
use pid::nix_pid;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use timeshare_app::ports::process::{ProcessSpawner, ResolvedLaunch};
use timeshare_app::ports::telemetry::ResourceProbe;
use timeshare_app::runtime::ChildStdin;
use timeshare_app::testing::TestResult;
use timeshare_platform_linux::resources::LinuxResourceProbe;
use timeshare_platform_linux::spawn::LinuxSpawner;

#[test]
fn sample_group_sums_a_real_group() -> TestResult {
    let mut leader = Command::new("sh")
        .args(["-c", "sleep 5 & sleep 5"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pgid = leader.id();
    let probe = LinuxResourceProbe::new();

    let usage = probe.sample_group(pgid).ok_or("a live group is sampled")?;
    assert!(usage.rss_bytes > 0, "{usage:?}");

    killpg(nix_pid(pgid)?, Signal::SIGKILL)?;
    leader.wait()?;
    // The two sleeps are orphans now; wait until init or a subreaper has reaped them.
    let deadline = Instant::now() + Duration::from_secs(10);
    while probe.sample_group(pgid).is_some() {
        assert!(Instant::now() < deadline, "the group never emptied");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(probe.sample_group(pgid), None);
    Ok(())
}

#[test]
fn wait_child_reports_usage() -> TestResult {
    let dir = TempDir::new()?;
    let launch = ResolvedLaunch {
        argv: vec![
            "sh".into(),
            "-c".into(),
            "i=0; while [ $i -lt 200000 ]; do i=$((i+1)); done".into(),
        ],
        cwd: dir.path().to_path_buf(),
        env: BTreeMap::new(),
        stdin: ChildStdin::Null,
    };
    let sp = LinuxSpawner::new();
    let child = sp.spawn_child(&launch, &dir.path().join("busy.log"))?;

    let exit = sp.wait_child(&child)?;

    assert_eq!(exit.code, Some(0));
    let usage = exit.usage.ok_or("wait4 reports usage")?;
    assert!(usage.cpu_ms > 0, "{usage:?}");
    assert!(usage.max_rss_bytes > 0, "{usage:?}");
    Ok(())
}
