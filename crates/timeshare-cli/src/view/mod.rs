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

use crate::output::{Done, print_line, say};
use std::io;
use std::path::PathBuf;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;

/// Opens the viewer on the project of `cwd`: exit 0 for a quit, 1 (an internal error, for
/// telemetry too) when the terminal or the screen failed. The first frame is drawn before
/// anything is read.
pub(crate) fn run(deps: Deps, cwd: PathBuf) -> Done {
    finish(edge::run(deps, cwd), print_line, say)
}

/// What the end of the viewer says and returns: the farewell lines on stdout after the
/// screen is restored, or the reason on stderr.
fn finish(
    ended: edge::Ended,
    mut print: impl FnMut(&str) -> io::Result<()>,
    say: impl FnOnce(&str),
) -> Done {
    match ended {
        Ok(farewell) => {
            for line in farewell.iter().flat_map(|text| text.lines()) {
                if print(line).is_err() {
                    break;
                }
            }
            Done::OK
        }
        Err(reason) => {
            say(&format!("timeshare: {reason}\n"));
            Done::failed(&AppError::Internal(reason))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_failed_screen_says_why_on_stderr_and_is_an_internal_error() {
        let said = RefCell::new(String::new());

        let done = finish(
            Err("cannot draw the screen: gone".into()),
            |_| Ok(()),
            |text| said.borrow_mut().push_str(text),
        );

        assert_eq!(said.take(), "timeshare: cannot draw the screen: gone\n");
        assert_eq!(done.error, Some("internal"));
        assert_eq!(done, Done::failed(&AppError::Internal(String::new())));
    }

    #[test]
    fn a_quit_prints_the_farewell_lines_and_succeeds() {
        let lines = RefCell::new(Vec::new());

        let done = finish(
            Ok(Some("left web\nleft api".into())),
            |line| {
                lines.borrow_mut().push(line.to_owned());
                Ok(())
            },
            |_| {},
        );

        assert_eq!(done, Done::OK);
        assert_eq!(lines.take(), ["left web", "left api"]);
    }
}
