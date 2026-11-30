//! The `nix` pid of a process id that a test has as a `u32`.

use nix::unistd::Pid;
use timeshare_app::testing::TestResult;

#[track_caller]
pub(crate) fn nix_pid(raw: u32) -> TestResult<Pid> {
    Ok(Pid::from_raw(i32::try_from(raw)?))
}
