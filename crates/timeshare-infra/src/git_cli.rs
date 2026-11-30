//! `GitInfo` backed by the `git` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use timeshare_app::ports::git::{CheckoutInfo, GitError, GitInfo};

/// Reads checkout metadata by running `git`.
pub struct GitCli;

/// A `git` command for `dir`: no pager, no optional index locks (never contends with the
/// user's own git), stable English messages, and no repository set by an outer git.
pub(crate) fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-pager")
        .arg("-C")
        .arg(dir)
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    cmd
}

/// Runs `git -C dir args...` and returns its stdout.
pub(crate) fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let out = command(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| spawn_failed(dir, &e))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(failure(args, &out.stderr))
}

/// The error when `git` cannot be started in `dir`. A missing binary outside any checkout
/// is `NotARepo` (found without git), so the non-git fallbacks still work there.
pub(crate) fn spawn_failed(dir: &Path, e: &std::io::Error) -> GitError {
    if e.kind() == std::io::ErrorKind::NotFound {
        return find_root(dir).map_or(GitError::NotARepo, GitError::NotInstalled);
    }
    GitError::Failed(format!("cannot run git: {e}"))
}

/// The first directory from `dir` up that has a `.git` entry (a directory, or the file of
/// a worktree or submodule).
fn find_root(dir: &Path) -> Option<PathBuf> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The error for a failed git run, given its stderr.
pub(crate) fn failure(args: &[&str], stderr: &[u8]) -> GitError {
    let stderr = String::from_utf8_lossy(stderr);
    if stderr.contains("not a git repository") {
        return GitError::NotARepo;
    }
    GitError::Failed(format!(
        "git {}: {}",
        args.first().copied().unwrap_or_default(),
        stderr.trim()
    ))
}

fn text(bytes: Vec<u8>) -> Result<String, GitError> {
    String::from_utf8(bytes).map_err(|_| GitError::Failed("git printed non-UTF-8 text".into()))
}

fn canonical(path: &Path) -> Result<PathBuf, GitError> {
    std::fs::canonicalize(path)
        .map_err(|e| GitError::Failed(format!("cannot resolve {}: {e}", path.display())))
}

impl GitInfo for GitCli {
    fn checkout(&self, dir: &Path) -> Result<CheckoutInfo, GitError> {
        let paths = text(run(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
            ],
        )?)?;
        let mut lines = paths.lines();
        let (Some(top), Some(common)) = (lines.next(), lines.next()) else {
            return Err(GitError::Failed("git rev-parse printed too little".into()));
        };
        let root = canonical(Path::new(top))?;
        let common_dir = canonical(Path::new(common))?;

        // One process gives head, branch and dirtiness, and copes with an unborn branch. Only
        // the headers are decoded: a file name that is not UTF-8 still just means "dirty".
        let status = run(
            dir,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--untracked-files=normal",
            ],
        )?;
        let mut head = None;
        let mut branch = None;
        let mut dirty = false;
        for record in status.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            if let Some(oid) = record.strip_prefix(b"# branch.oid ") {
                head = (oid != b"(initial)").then(|| String::from_utf8_lossy(oid).into_owned());
            } else if let Some(name) = record.strip_prefix(b"# branch.head ") {
                branch =
                    (name != b"(detached)").then(|| String::from_utf8_lossy(name).into_owned());
            } else if !record.starts_with(b"#") {
                dirty = true;
            }
        }
        Ok(CheckoutInfo {
            is_primary: root.join(".git").is_dir(),
            root,
            common_dir: Some(common_dir),
            branch,
            head,
            dirty,
        })
    }

    /// A walk up from `dir` to the first directory with a `.git` entry (a directory, or the
    /// file of a worktree or submodule). It runs no `git`: the Bash guard calls it before
    /// every command. `command` drops `GIT_DIR` and `GIT_WORK_TREE`, so `checkout` finds the
    /// same root this way.
    fn root(&self, dir: &Path) -> Result<Option<PathBuf>, GitError> {
        Ok(find_root(&canonical(dir)?))
    }
}
