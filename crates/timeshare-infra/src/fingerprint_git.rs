//! Fingerprints a git checkout from index blob ids, hashing only files that differ from it.

use crate::fingerprint_match::{Inputs, symlink_blob_id};
use crate::git_cli::{command, failure, run, spawn_failed};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::Stdio;
use timeshare_app::ports::fingerprint::{FingerprintError, Fingerprinter, InputSpec};
use timeshare_domain::fingerprint::Fingerprint;

/// Uses `git ls-files` for tracked files and `git hash-object` for the changed ones.
pub struct GitFingerprinter;

fn io(e: impl std::fmt::Display) -> FingerprintError {
    FingerprintError::Io(e.to_string())
}

fn git(checkout: &Path, args: &[&str]) -> Result<Vec<u8>, FingerprintError> {
    run(checkout, args).map_err(io)
}

fn utf8(bytes: &[u8]) -> Result<&str, FingerprintError> {
    std::str::from_utf8(bytes).map_err(|_| io("git printed non-UTF-8 text"))
}

impl Fingerprinter for GitFingerprinter {
    fn fingerprint(
        &self,
        checkout: &Path,
        spec: &InputSpec,
    ) -> Result<Fingerprint, FingerprintError> {
        debug_assert!(
            checkout.join(".git").exists(),
            "{} is not a checkout root",
            checkout.display()
        );
        let inputs = Inputs::new(spec)?;
        let (mut files, mut changed) = index_blobs(checkout, &inputs)?;
        changed.extend(changed_paths(checkout, &inputs, spec.respect_gitignore)?);

        let mut to_hash = Vec::new();
        for path in changed {
            match checkout.join(&path).symlink_metadata() {
                Ok(meta) if meta.is_dir() => {} // a submodule keeps its index id
                // `hash-object` would follow the link; git stores the link text.
                Ok(meta) if meta.is_symlink() => {
                    files.insert(path.clone(), symlink_blob_id(&checkout.join(&path))?);
                }
                Ok(_) => to_hash.push(path),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    files.remove(&path);
                }
                Err(e) => return Err(io(format!("{path}: {e}"))),
            }
        }
        let ids = hash_objects(checkout, &to_hash)?;
        files.extend(to_hash.into_iter().zip(ids));
        Ok(inputs.fingerprint(&files))
    }
}

/// The index blob id of each tracked input, and the inputs that have a conflict.
fn index_blobs(
    checkout: &Path,
    inputs: &Inputs,
) -> Result<(BTreeMap<String, String>, BTreeSet<String>), FingerprintError> {
    let mut files = BTreeMap::new();
    let mut conflicted = BTreeSet::new();
    // `<mode> <blob> <stage>\t<path>`; a path with a conflict has stages above 0.
    for record in git(checkout, &["ls-files", "-s", "-z"])?.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let Ok(record) = std::str::from_utf8(record) else {
            continue;
        };
        let (meta, path) = record
            .split_once('\t')
            .ok_or_else(|| io("bad ls-files line"))?;
        if !inputs.is_input(path) {
            continue;
        }
        let mut meta = meta.split(' ');
        let (_mode, blob, stage) = (meta.next(), meta.next(), meta.next());
        match (blob, stage) {
            (Some(blob), Some("0")) => {
                files.insert(path.to_owned(), blob.to_owned());
            }
            _ => {
                conflicted.insert(path.to_owned());
            }
        }
    }
    Ok((files, conflicted))
}

/// The inputs that `git status` lists: changed, untracked and, when they count, ignored.
fn changed_paths(
    checkout: &Path,
    inputs: &Inputs,
    respect_gitignore: bool,
) -> Result<BTreeSet<String>, FingerprintError> {
    // Ignored files only matter when they are inputs. `traditional` lists the files
    // inside ignored directories, which `matching` would collapse to one entry.
    let ignored = if respect_gitignore {
        "--ignored=no"
    } else {
        "--ignored=traditional"
    };
    let status = git(
        checkout,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            ignored,
        ],
    )?;
    Ok(status
        .split(|b| *b == 0)
        .filter_map(|record| std::str::from_utf8(record).ok())
        .filter_map(status_path)
        .filter(|path| inputs.is_input(path))
        .map(str::to_owned)
        .collect())
}

/// The path of one record of `git status --porcelain=v2 -z`; `None` for a header or an
/// unknown record.
fn status_path(record: &str) -> Option<&str> {
    match record.as_bytes().first() {
        // `1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>`
        Some(b'1') => record.splitn(9, ' ').nth(8),
        // `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`
        Some(b'u') => record.splitn(11, ' ').nth(10),
        // `? <path>` and `! <path>`
        Some(b'?' | b'!') => record.get(2..),
        _ => None,
    }
}

/// The blob id of each path, from one `git hash-object --stdin-paths` process.
fn hash_objects(checkout: &Path, paths: &[String]) -> Result<Vec<String>, FingerprintError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = command(checkout)
        .args(["hash-object", "--stdin-paths"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| io(spawn_failed(checkout, &e)))?;
    let mut stdin = child.stdin.take().ok_or_else(|| io("git has no stdin"))?;
    let input: String = paths.iter().map(|p| quote(p) + "\n").collect();
    // Writing on its own thread keeps a full output pipe from stalling git.
    let out = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input.as_bytes()));
        child.wait_with_output()
    })
    .map_err(io)?;
    if !out.status.success() {
        return Err(io(failure(&["hash-object"], &out.stderr)));
    }
    let ids: Vec<String> = utf8(&out.stdout)?.lines().map(str::to_owned).collect();
    if ids.len() != paths.len() {
        return Err(io("git hash-object printed the wrong number of ids"));
    }
    Ok(ids)
}

/// `--stdin-paths` reads one path per line; a path that holds a line break or a quote must be
/// C-quoted.
fn quote(path: &str) -> String {
    if !path.contains(['\n', '\r', '"']) {
        return path.to_owned();
    }
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::status_path;
    use proptest::prelude::*;

    #[test]
    fn status_path_reads_each_record_kind() {
        assert_eq!(
            status_path("1 .M N... 100644 100644 100644 aaaa bbbb src/a b.rs"),
            Some("src/a b.rs")
        );
        assert_eq!(
            status_path("u UU N... 100644 100644 100644 100644 aaaa bbbb cccc both.rs"),
            Some("both.rs")
        );
        assert_eq!(status_path("? new file.rs"), Some("new file.rs"));
        assert_eq!(status_path("! target/x"), Some("target/x"));
        assert_eq!(status_path("# branch.head main"), None);
        assert_eq!(status_path("1 .M N... 100644"), None);
        assert_eq!(status_path(""), None);
    }

    proptest! {
        #[test]
        fn status_path_is_none_or_the_tail_of_the_record(record in any::<String>()) {
            if let Some(path) = status_path(&record) {
                prop_assert!(record.ends_with(path));
            }
        }

        #[test]
        fn status_path_keeps_a_path_whole(
            path in "[^\\x00]{1,40}",
            field in "[A-Za-z0-9.]{1,8}",
        ) {
            let changed = format!("1 {field} {field} {field} {field} {field} {field} {field} {path}");
            prop_assert_eq!(status_path(&changed), Some(path.as_str()));
            let unmerged = format!(
                "u {field} {field} {field} {field} {field} {field} {field} {field} {field} {path}"
            );
            prop_assert_eq!(status_path(&unmerged), Some(path.as_str()));
            for mark in ['?', '!'] {
                let record = format!("{mark} {path}");
                prop_assert_eq!(status_path(&record), Some(path.as_str()));
            }
        }
    }
}
