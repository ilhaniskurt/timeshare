//! The cheap search for the project of a directory.

use std::path::Path;

/// Whether a `timeshare.toml` is in `cwd` or a dir above it, up to the git root (a dir
/// with a `.git` dir or file) or `/`. Cheap: no git, no parse.
pub(crate) fn has_config(cwd: &Path) -> bool {
    for dir in cwd.ancestors() {
        if dir.join(timeshare_infra::CONFIG_FILE).is_file() {
            return true;
        }
        if dir.join(".git").exists() {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use timeshare_app::testing::TestResult;

    #[test]
    fn config_is_found_up_to_the_git_root() -> TestResult {
        let tmp = tempfile::TempDir::new()?;
        let repo = tmp.path().join("repo");
        let deep = repo.join("a/b");
        fs::create_dir_all(&deep)?;
        fs::create_dir(repo.join(".git"))?;
        assert!(!has_config(&deep));
        fs::write(repo.join("timeshare.toml"), "")?;
        assert!(has_config(&deep));
        assert!(has_config(&repo));
        // A config above the git root is not this project's.
        fs::remove_file(repo.join("timeshare.toml"))?;
        fs::write(tmp.path().join("timeshare.toml"), "")?;
        assert!(!has_config(&deep));
        // A worktree has a `.git` file.
        fs::remove_dir(repo.join(".git"))?;
        fs::write(repo.join(".git"), "gitdir: /x\n")?;
        assert!(!has_config(&deep));
        Ok(())
    }
}
