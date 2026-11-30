//! Runs an external tool for the install adapters.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use timeshare_app::ports::install::InstallError;

const STDERR_LINES: usize = 20;

/// Runs `program args...` with no stdin and returns its stdout. A failure carries the last
/// stderr lines, or `"{label} exited with {status}"` when stderr is empty.
pub(crate) fn run_tool<S: AsRef<OsStr>>(
    tool: &str,
    program: &Path,
    args: &[S],
    label: &str,
    spawn_error: impl FnOnce(&io::Error) -> String,
) -> Result<Vec<u8>, InstallError> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| InstallError::tool(tool, spawn_error(&e)))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr.lines().collect();
    let tail = &lines[lines.len().saturating_sub(STDERR_LINES)..];
    let message = if tail.is_empty() {
        format!("{label} exited with {}", out.status)
    } else {
        tail.join("\n")
    };
    Err(InstallError::tool(tool, message))
}
