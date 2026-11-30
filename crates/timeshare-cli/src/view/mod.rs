//! The fullscreen viewer (`timeshare view`): log history and the escape filter, the model
//! with its tabs, keys and log pane, the rendering, and the process edge (terminal, worker
//! threads and the event loop) that runs them.

pub(crate) mod actions;
pub(crate) mod ansi;
mod edge;
#[cfg(test)]
mod fixtures;
pub(crate) mod history;
pub(crate) mod keys;
pub(crate) mod log_pane;
pub(crate) mod model;
mod screen;
pub(crate) mod tabs;
pub(crate) mod ui;
mod worker;

use crate::output::{print_line, say};
use std::path::PathBuf;
use std::process::ExitCode;
use timeshare_app::deps::Deps;

/// Opens the viewer on the project of `cwd` and returns its exit code: 0 for a quit, 1
/// when the terminal or the screen failed. The first frame is drawn before anything is read.
pub(crate) fn run(deps: Deps, cwd: PathBuf) -> ExitCode {
    match edge::run(deps, cwd) {
        Ok(farewell) => {
            for line in farewell.iter().flat_map(|text| text.lines()) {
                if print_line(line).is_err() {
                    break;
                }
            }
            ExitCode::SUCCESS
        }
        Err(reason) => {
            say(&format!("timeshare: {reason}\n"));
            ExitCode::from(1)
        }
    }
}
