//! File facts from the local file system.

use std::path::Path;
use timeshare_app::ports::install::Files;

/// Answers from `std::fs`.
#[derive(Clone, Copy, Debug, Default)]
pub struct StdFiles;

impl Files for StdFiles {
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
}
