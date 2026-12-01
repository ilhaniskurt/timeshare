//! Compares two directory trees.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Whether `a` and `b` hold the same files: the same names, bytes and execute bits. Links
/// are compared as links. `ignored` names entries at the top of `b` that do not count. A
/// tree that cannot be read is never the same.
pub(crate) fn same_tree(a: &Path, b: &Path, ignored: &[&str]) -> bool {
    let (Ok(left), Ok(mut right)) = (entries(a), entries(b)) else {
        return false;
    };
    right.retain(|rel, _| {
        !rel.iter()
            .next()
            .is_some_and(|top| ignored.iter().any(|name| top == *name))
    });
    left == right && left.iter().all(|(rel, kind)| same_bytes(a, b, rel, kind))
}

#[derive(PartialEq, Eq)]
enum Kind {
    Dir,
    File { len: u64, executable: bool },
    Link(PathBuf),
}

fn same_bytes(a: &Path, b: &Path, rel: &Path, kind: &Kind) -> bool {
    match kind {
        Kind::File { .. } => {
            matches!((fs::read(a.join(rel)), fs::read(b.join(rel))), (Ok(x), Ok(y)) if x == y)
        }
        Kind::Dir | Kind::Link(_) => true,
    }
}

/// Every entry under `root`, by its path relative to it.
fn entries(root: &Path) -> io::Result<BTreeMap<PathBuf, Kind>> {
    let mut found = BTreeMap::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let rel = dir.join(entry?.file_name());
            let kind = kind_of(&root.join(&rel))?;
            if kind == Kind::Dir {
                todo.push(rel.clone());
            }
            found.insert(rel, kind);
        }
    }
    Ok(found)
}

fn kind_of(path: &Path) -> io::Result<Kind> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_symlink() {
        return fs::read_link(path).map(Kind::Link);
    }
    if meta.is_dir() {
        return Ok(Kind::Dir);
    }
    if !meta.is_file() {
        return Err(io::Error::other("not a file, a directory or a link"));
    }
    Ok(Kind::File {
        len: meta.len(),
        executable: meta.permissions().mode() & 0o100 != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;
    use timeshare_app::testing::TestResult;

    #[track_caller]
    fn tree() -> TestResult<TempDir> {
        let dir = TempDir::new()?;
        fs::create_dir(dir.path().join("bin"))?;
        fs::write(dir.path().join("bin/run"), "#!/bin/sh")?;
        fs::write(dir.path().join("raw"), [0xff, 0x00])?;
        symlink("raw", dir.path().join("link"))?;
        Ok(dir)
    }

    #[test]
    fn equal_trees_are_the_same_with_ignored_names_at_the_top() -> TestResult {
        let (a, b) = (tree()?, tree()?);
        assert!(same_tree(a.path(), b.path(), &[]));
        fs::create_dir(b.path().join(".in_use"))?;
        fs::write(b.path().join(".in_use/1"), "")?;
        assert!(!same_tree(a.path(), b.path(), &[]));
        assert!(same_tree(a.path(), b.path(), &[".in_use"]));
        fs::write(b.path().join("bin/.in_use"), "")?;
        assert!(!same_tree(a.path(), b.path(), &[".in_use"]));
        Ok(())
    }

    #[test]
    fn any_difference_shows() -> TestResult {
        let changes: [fn(&Path) -> io::Result<()>; 6] = [
            |d| fs::write(d.join("bin/run"), "#!/bin/zz"),
            |d| fs::write(d.join("new"), ""),
            |d| fs::remove_file(d.join("raw")),
            |d| fs::create_dir(d.join("empty")),
            |d| fs::set_permissions(d.join("bin/run"), fs::Permissions::from_mode(0o755)),
            |d| {
                fs::remove_file(d.join("link"))?;
                symlink("bin", d.join("link"))
            },
        ];
        for (i, change) in changes.iter().enumerate() {
            let (a, b) = (tree()?, tree()?);
            change(b.path())?;
            assert!(!same_tree(a.path(), b.path(), &[]), "change {i}");
            assert!(!same_tree(b.path(), a.path(), &[]), "change {i}");
        }
        Ok(())
    }

    #[test]
    fn a_tree_that_is_gone_is_not_the_same() -> TestResult {
        let a = tree()?;
        assert!(!same_tree(a.path(), &a.path().join("gone"), &[]));
        Ok(())
    }
}
