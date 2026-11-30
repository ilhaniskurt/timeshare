mod common;

use common::git;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tempfile::TempDir;
use timeshare_app::ports::fingerprint::{FingerprintError, Fingerprinter, InputSpec};
use timeshare_app::ports::git::{CheckoutInfo, GitError, GitInfo};
use timeshare_app::testing::TestResult;
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_infra::{GitCli, GitFingerprinter, SelectingFingerprinter, WalkFingerprinter};

#[track_caller]
fn write(dir: &Path, rel: &str, text: &str) -> TestResult {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().ok_or("the path has no parent")?)?;
    fs::write(path, text)?;
    Ok(())
}

/// A committed repository on branch `main` holding `files`.
#[track_caller]
fn repo(files: &[(&str, &str)]) -> TestResult<TempDir> {
    let dir = tempfile::tempdir()?;
    git(dir.path(), &["init", "-q", "-b", "main"])?;
    for (rel, text) in files {
        write(dir.path(), rel, text)?;
    }
    git(dir.path(), &["add", "-A"])?;
    git(dir.path(), &["commit", "-q", "-m", "init"])?;
    Ok(dir)
}

fn spec(inputs: &[&str]) -> InputSpec {
    InputSpec {
        service_dir_inputs: inputs.iter().map(ToString::to_string).collect(),
        respect_gitignore: true,
        groups: BTreeMap::new(),
    }
}

fn with_groups(mut spec: InputSpec, groups: &[(&str, &[&str])]) -> InputSpec {
    for (name, globs) in groups {
        spec.groups.insert(
            name.to_string(),
            globs.iter().map(ToString::to_string).collect(),
        );
    }
    spec
}

#[track_caller]
fn fp(dir: &Path, spec: &InputSpec) -> TestResult<Fingerprint> {
    Ok(GitFingerprinter.fingerprint(dir, spec)?)
}

fn sha_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    const HEX: &[u8; 16] = b"0123456789abcdef";
    Sha256::digest(text.as_bytes())
        .iter()
        .flat_map(|b| [HEX[usize::from(b >> 4)], HEX[usize::from(b & 0xf)]])
        .map(char::from)
        .collect()
}

const ALL: &[&str] = &["**"];

#[test]
fn stable_across_runs() -> TestResult {
    let dir = repo(&[("a.txt", "a"), ("src/b.txt", "b")])?;
    write(dir.path(), "src/new.txt", "n")?;
    let spec = with_groups(spec(ALL), &[("src", &["src/**"])]);
    assert_eq!(fp(dir.path(), &spec)?, fp(dir.path(), &spec)?);
    Ok(())
}

#[test]
fn full_is_sha256_over_sorted_path_nul_blob_lines() -> TestResult {
    let dir = repo(&[("b.txt", "bee"), ("a.txt", "ay")])?;
    let blob = |rel: &str| git(dir.path(), &["hash-object", rel]);
    let expected = sha_hex(&format!(
        "a.txt\0{}\nb.txt\0{}\n",
        blob("a.txt")?,
        blob("b.txt")?
    ));
    let print = fp(dir.path(), &spec(ALL))?;
    assert_eq!(print.full, expected);
    assert_eq!(print.groups["other"], expected);
    Ok(())
}

#[test]
fn other_group_is_always_present() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let print = fp(dir.path(), &spec(&["nothing/**"]))?;
    assert!(print.groups.contains_key("other"));
    assert_eq!(print.full, sha_hex(""));
    Ok(())
}

#[test]
fn modified_file_changes_full_and_its_group_only() -> TestResult {
    let dir = repo(&[("src/a/x.rs", "1"), ("src/b/y.rs", "2"), ("src/c.rs", "3")])?;
    let spec = with_groups(
        spec(&["src/**"]),
        &[("a", &["src/a/**"]), ("b", &["src/b/**"])],
    );
    let before = fp(dir.path(), &spec)?;
    write(dir.path(), "src/a/x.rs", "changed")?;
    let after = fp(dir.path(), &spec)?;
    assert_ne!(before.full, after.full);
    assert_ne!(before.groups["a"], after.groups["a"]);
    assert_eq!(before.groups["b"], after.groups["b"]);
    assert_eq!(before.groups["other"], after.groups["other"]);
    assert_eq!(
        before.groups.keys().collect::<Vec<_>>(),
        ["a", "b", "other"]
    );
    Ok(())
}

#[test]
fn files_outside_inputs_do_not_count() -> TestResult {
    let dir = repo(&[("src/a.rs", "1"), ("docs/readme.md", "r")])?;
    let spec = spec(&["src/**"]);
    let before = fp(dir.path(), &spec)?;
    write(dir.path(), "docs/readme.md", "edited")?;
    write(dir.path(), "docs/new.md", "new")?;
    assert_eq!(before, fp(dir.path(), &spec)?);
    Ok(())
}

#[test]
fn untracked_file_counts() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    write(dir.path(), "deep/dir/new.txt", "n")?;
    let after = fp(dir.path(), &spec(ALL))?;
    assert_ne!(before.full, after.full);
    git(dir.path(), &["add", "-A"])?;
    assert_eq!(after, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn gitignored_untracked_excluded_by_default_included_when_disabled() -> TestResult {
    let dir = repo(&[(".gitignore", "*.log\nbuild/\n"), ("a.txt", "a")])?;
    let base = fp(dir.path(), &spec(ALL))?;
    write(dir.path(), "x.log", "noise")?;
    write(dir.path(), "build/out/y.bin", "out")?;
    assert_eq!(base, fp(dir.path(), &spec(ALL))?);

    let all = InputSpec {
        respect_gitignore: false,
        ..spec(ALL)
    };
    let with_ignored = fp(dir.path(), &all)?;
    assert_ne!(base.full, with_ignored.full);
    write(dir.path(), "build/out/y.bin", "out2")?;
    assert_ne!(with_ignored.full, fp(dir.path(), &all)?.full);
    Ok(())
}

#[test]
fn ignored_files_still_respect_the_inputs_when_not_respecting_gitignore() -> TestResult {
    let dir = repo(&[(".gitignore", "*.log\n"), ("src/a.txt", "a")])?;
    let spec = InputSpec {
        respect_gitignore: false,
        ..spec(&["src/**"])
    };
    let before = fp(dir.path(), &spec)?;
    write(dir.path(), "other/x.log", "noise")?;
    assert_eq!(before, fp(dir.path(), &spec)?);
    write(dir.path(), "src/x.log", "noise")?;
    assert_ne!(before, fp(dir.path(), &spec)?);
    Ok(())
}

#[test]
fn negated_patterns_exclude_bin_obj() -> TestResult {
    let dir = repo(&[("src/a.cs", "a"), ("src/Lib/bin/old.dll", "d")])?;
    let spec = spec(&["src/**", "!**/bin/**", "!**/obj/**"]);
    let before = fp(dir.path(), &spec)?;
    write(dir.path(), "src/Lib/bin/old.dll", "changed")?;
    write(dir.path(), "src/Lib/obj/new.dll", "new")?;
    write(dir.path(), "src/bin/x.dll", "x")?;
    assert_eq!(before, fp(dir.path(), &spec)?);
    write(dir.path(), "src/b.cs", "b")?;
    assert_ne!(before, fp(dir.path(), &spec)?);
    Ok(())
}

#[test]
fn star_does_not_cross_directories() -> TestResult {
    let dir = repo(&[("a.txt", "a"), ("sub/b.txt", "b")])?;
    let spec = spec(&["*.txt"]);
    let before = fp(dir.path(), &spec)?;
    write(dir.path(), "sub/b.txt", "changed")?;
    assert_eq!(before, fp(dir.path(), &spec)?);
    Ok(())
}

#[test]
fn rename_changes_full_not_content_ids() -> TestResult {
    let dir = repo(&[("a.txt", "same content"), ("keep.txt", "k")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    git(dir.path(), &["mv", "a.txt", "b.txt"])?;
    let renamed = fp(dir.path(), &spec(ALL))?;
    assert_ne!(before.full, renamed.full);
    let blob = git(dir.path(), &["hash-object", "b.txt"])?;
    let keep = git(dir.path(), &["hash-object", "keep.txt"])?;
    assert_eq!(
        renamed.full,
        sha_hex(&format!("b.txt\0{blob}\nkeep.txt\0{keep}\n"))
    );
    git(dir.path(), &["mv", "b.txt", "a.txt"])?;
    assert_eq!(before, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn deleted_tracked_file_is_dropped() -> TestResult {
    let dir = repo(&[("a.txt", "a"), ("b.txt", "b")])?;
    fs::remove_file(dir.path().join("b.txt"))?;
    let deleted = fp(dir.path(), &spec(ALL))?;
    git(dir.path(), &["commit", "-q", "-am", "drop"])?;
    assert_eq!(deleted, fp(dir.path(), &spec(ALL))?);
    let only_a = repo(&[("a.txt", "a")])?;
    assert_eq!(deleted, fp(only_a.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn same_tree_in_two_worktrees_matches() -> TestResult {
    let main = repo(&[("src/a.txt", "a"), ("src/b.txt", "b")])?;
    let holder = tempfile::tempdir()?;
    let linked = holder.path().join("wt");
    git(
        main.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            linked.to_str().ok_or("the worktree path is not UTF-8")?,
        ],
    )?;
    let spec = with_groups(spec(&["src/**"]), &[("a", &["src/a.txt"])]);
    assert_eq!(fp(main.path(), &spec)?, fp(&linked, &spec)?);
    write(&linked, "src/a.txt", "edited")?;
    assert_ne!(fp(main.path(), &spec)?, fp(&linked, &spec)?);
    write(main.path(), "src/a.txt", "edited")?;
    assert_eq!(fp(main.path(), &spec)?, fp(&linked, &spec)?);
    Ok(())
}

#[test]
fn committed_vs_uncommitted_same_content_matches() -> TestResult {
    let dir = repo(&[("a.txt", "a"), ("b.txt", "b")])?;
    write(dir.path(), "a.txt", "edited")?;
    let uncommitted = fp(dir.path(), &spec(ALL))?;
    git(dir.path(), &["commit", "-q", "-am", "edit"])?;
    assert_eq!(uncommitted, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn unusual_file_names_are_hashed() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    write(dir.path(), "with space.txt", "1")?;
    write(dir.path(), "new\nline.txt", "2")?;
    write(dir.path(), "\"quoted\".txt", "3")?;
    write(dir.path(), "caf\u{e9}.txt", "4")?;
    let after = fp(dir.path(), &spec(ALL))?;
    assert_ne!(before, after);
    git(dir.path(), &["add", "-A"])?;
    assert_eq!(after, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn thousands_of_changed_files_do_not_stall_hashing() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    for i in 0..3000 {
        write(dir.path(), &format!("many/f{i}.txt"), &format!("{i}"))?;
    }
    let after = fp(dir.path(), &spec(ALL))?;
    assert_ne!(before, after);
    git(dir.path(), &["add", "-A"])?;
    assert_eq!(after, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn walk_fallback_for_non_git() -> TestResult {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "src/a.txt", "a")?;
    write(dir.path(), "src/b.txt", "b")?;
    write(dir.path(), ".gitignore", "*.log\n")?;
    write(dir.path(), "src/x.log", "noise")?;
    write(dir.path(), "src/bin/o.dll", "o")?;
    let spec = with_groups(spec(&["src/**", "!**/bin/**"]), &[("a", &["src/a.txt"])]);
    let selecting = SelectingFingerprinter::new(
        Arc::new(GitCli),
        Arc::new(GitFingerprinter),
        Arc::new(WalkFingerprinter),
    );
    let before = selecting.fingerprint(dir.path(), &spec)?;
    assert_eq!(before, WalkFingerprinter.fingerprint(dir.path(), &spec)?);
    assert_eq!(
        before.full,
        sha_hex(&format!(
            "src/a.txt\0{}\nsrc/b.txt\0{}\n",
            sha_hex("a"),
            sha_hex("b")
        ))
    );
    assert_eq!(before, selecting.fingerprint(dir.path(), &spec)?);

    write(dir.path(), "src/x.log", "more noise")?;
    write(dir.path(), "src/bin/o.dll", "changed")?;
    assert_eq!(before, selecting.fingerprint(dir.path(), &spec)?);

    write(dir.path(), "src/a.txt", "edited")?;
    let after = selecting.fingerprint(dir.path(), &spec)?;
    assert_ne!(before.full, after.full);
    assert_ne!(before.groups["a"], after.groups["a"]);
    assert_eq!(before.groups["other"], after.groups["other"]);

    let all = InputSpec {
        respect_gitignore: false,
        ..spec
    };
    let unfiltered = selecting.fingerprint(dir.path(), &all)?;
    assert_ne!(after.full, unfiltered.full);
    Ok(())
}

#[test]
fn walk_skips_dot_git() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let before = WalkFingerprinter.fingerprint(dir.path(), &spec(ALL))?;
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "again"],
    )?;
    assert_eq!(
        before,
        WalkFingerprinter.fingerprint(dir.path(), &spec(ALL))?
    );
    Ok(())
}

#[test]
fn committed_symlink_edited_then_committed_matches() -> TestResult {
    let dir = repo(&[("a.txt", "a"), ("b.txt", "b")])?;
    symlink("a.txt", dir.path().join("link"))?;
    git(dir.path(), &["add", "link"])?;
    git(dir.path(), &["commit", "-q", "-m", "link"])?;
    fs::remove_file(dir.path().join("link"))?;
    symlink("b.txt", dir.path().join("link"))?;
    let uncommitted = fp(dir.path(), &spec(ALL))?;
    git(dir.path(), &["commit", "-q", "-am", "retarget"])?;
    assert_eq!(uncommitted, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn untracked_dangling_symlink_does_not_fail() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    symlink("nowhere", dir.path().join("dangling"))?;
    let after = fp(dir.path(), &spec(ALL))?;
    assert_ne!(before, after);
    git(dir.path(), &["add", "-A"])?;
    assert_eq!(after, fp(dir.path(), &spec(ALL))?);
    Ok(())
}

#[test]
fn untracked_symlink_to_dir_does_not_fail() -> TestResult {
    let dir = repo(&[("src/a.txt", "a")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    symlink("src", dir.path().join("dirlink"))?;
    let after = fp(dir.path(), &spec(ALL))?;
    assert_ne!(before, after);
    // The id is the link text, so the target's content does not enter it.
    let link_only = fp(dir.path(), &spec(&["dirlink"]))?;
    write(dir.path(), "src/a.txt", "edited")?;
    assert_eq!(link_only, fp(dir.path(), &spec(&["dirlink"]))?);
    Ok(())
}

#[test]
fn symlink_id_equals_git_index_id() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    symlink("a.txt", dir.path().join("link"))?;
    let untracked = fp(dir.path(), &spec(&["link"]))?;
    git(dir.path(), &["add", "link"])?;
    let index = git(dir.path(), &["ls-files", "-s", "link"])?;
    assert!(index.starts_with("120000 "), "{index}");
    let id = index
        .split_whitespace()
        .nth(1)
        .ok_or("the index line has no object id")?;
    assert_eq!(untracked.full, sha_hex(&format!("link\0{id}\n")));
    assert_eq!(untracked, fp(dir.path(), &spec(&["link"]))?);
    Ok(())
}

#[test]
fn non_utf8_filename_is_ignored_and_checkout_still_works() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let before = fp(dir.path(), &spec(ALL))?;
    let odd = dir.path().join(OsStr::from_bytes(b"caf\xe9.txt"));
    fs::write(&odd, "odd")?;
    assert_eq!(before, fp(dir.path(), &spec(ALL))?);
    let info = GitCli.checkout(dir.path())?;
    assert!(info.dirty);
    assert_eq!(info.branch.as_deref(), Some("main"));

    git(dir.path(), &["add", "-A"])?;
    git(dir.path(), &["commit", "-q", "-m", "odd"])?;
    assert_eq!(before, fp(dir.path(), &spec(ALL))?);
    assert!(!GitCli.checkout(dir.path())?.dirty);
    fs::write(&odd, "changed")?;
    assert_eq!(before, fp(dir.path(), &spec(ALL))?);
    assert!(GitCli.checkout(dir.path())?.dirty);
    Ok(())
}

#[test]
fn walk_ignores_non_utf8_names() -> TestResult {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "a.txt", "a")?;
    let before = WalkFingerprinter.fingerprint(dir.path(), &spec(ALL))?;
    fs::write(dir.path().join(OsStr::from_bytes(b"caf\xe9.txt")), "odd")?;
    assert_eq!(
        before,
        WalkFingerprinter.fingerprint(dir.path(), &spec(ALL))?
    );
    Ok(())
}

#[test]
fn walk_skips_unreadable_directories() -> TestResult {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "a.txt", "a")?;
    let before = WalkFingerprinter.fingerprint(dir.path(), &spec(ALL))?;
    let locked = dir.path().join("locked");
    fs::create_dir(&locked)?;
    write(&locked, "secret.txt", "s")?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    let unreadable = fs::read_dir(&locked).is_err(); // false when running as root
    let result = WalkFingerprinter.fingerprint(dir.path(), &spec(ALL));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
    let with_locked = result?;
    if unreadable {
        assert_eq!(before, with_locked);
    }
    Ok(())
}

#[test]
fn walk_hashes_a_symlink_like_git() -> TestResult {
    let plain = tempfile::tempdir()?;
    write(plain.path(), "a.txt", "a")?;
    symlink("a.txt", plain.path().join("link"))?;
    let walked = WalkFingerprinter.fingerprint(plain.path(), &spec(&["link"]))?;
    let probe = repo(&[("a.txt", "a")])?;
    symlink("a.txt", probe.path().join("link"))?;
    assert_eq!(walked, fp(probe.path(), &spec(&["link"]))?);
    Ok(())
}

struct CountingGit(AtomicUsize);

impl GitInfo for CountingGit {
    fn checkout(&self, dir: &Path) -> Result<CheckoutInfo, GitError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        GitCli.checkout(dir)
    }
    fn root(&self, dir: &Path) -> Result<Option<PathBuf>, GitError> {
        GitCli.root(dir)
    }
}

#[test]
fn selecting_asks_git_once_per_checkout() -> TestResult {
    let counting = Arc::new(CountingGit(AtomicUsize::new(0)));
    let selecting = SelectingFingerprinter::new(
        Arc::<CountingGit>::clone(&counting),
        Arc::new(GitFingerprinter),
        Arc::new(WalkFingerprinter),
    );
    let repo = repo(&[("a.txt", "a")])?;
    let plain = tempfile::tempdir()?;
    for _ in 0..3 {
        selecting.fingerprint(repo.path(), &spec(ALL))?;
        selecting.fingerprint(plain.path(), &spec(ALL))?;
    }
    assert_eq!(counting.0.load(Ordering::SeqCst), 2);
    Ok(())
}

struct Tagged(&'static str, AtomicUsize);

impl Fingerprinter for Tagged {
    fn fingerprint(&self, _: &Path, _: &InputSpec) -> Result<Fingerprint, FingerprintError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(Fingerprint {
            full: self.0.into(),
            groups: BTreeMap::from([("other".to_owned(), self.0.to_owned())]),
        })
    }
}

#[test]
fn selecting_picks_git_inside_a_repo_and_walk_outside() -> TestResult {
    let git_side = Arc::new(Tagged("git", AtomicUsize::new(0)));
    let walk_side = Arc::new(Tagged("walk", AtomicUsize::new(0)));
    let selecting = SelectingFingerprinter::new(
        Arc::new(GitCli),
        Arc::<Tagged>::clone(&git_side),
        Arc::<Tagged>::clone(&walk_side),
    );
    let repo = repo(&[("a.txt", "a")])?;
    let plain = tempfile::tempdir()?;
    assert_eq!(selecting.fingerprint(repo.path(), &spec(ALL))?.full, "git");
    assert_eq!(
        selecting.fingerprint(plain.path(), &spec(ALL))?.full,
        "walk"
    );
    assert_eq!(git_side.1.load(Ordering::SeqCst), 1);
    assert_eq!(walk_side.1.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn selecting_reports_git_failures_other_than_not_a_repo() -> TestResult {
    let selecting = SelectingFingerprinter::new(
        Arc::new(GitCli),
        Arc::new(GitFingerprinter),
        Arc::new(WalkFingerprinter),
    );
    let gone = tempfile::tempdir()?.path().join("missing");
    assert!(selecting.fingerprint(&gone, &spec(ALL)).is_err());
    Ok(())
}

#[test]
fn checkout_root_is_canonical_through_symlink() -> TestResult {
    let dir = repo(&[("sub/a.txt", "a")])?;
    let canonical = fs::canonicalize(dir.path())?;
    let links = tempfile::tempdir()?;
    let link = links.path().join("link");
    symlink(&canonical, &link)?;
    for start in [link.clone(), link.join("sub")] {
        let info = GitCli.checkout(&start)?;
        assert_eq!(info.root, canonical);
        assert_eq!(info.common_dir, Some(canonical.join(".git")));
        assert!(info.is_primary);
    }
    Ok(())
}

#[test]
fn checkout_describes_branch_head_and_dirty() -> TestResult {
    let dir = repo(&[("a.txt", "a")])?;
    let head = git(dir.path(), &["rev-parse", "HEAD"])?;
    let clean = GitCli.checkout(dir.path())?;
    assert_eq!(clean.branch.as_deref(), Some("main"));
    assert_eq!(clean.head.as_deref(), Some(head.as_str()));
    assert!(!clean.dirty);

    write(dir.path(), "untracked.txt", "u")?;
    assert!(GitCli.checkout(dir.path())?.dirty);
    fs::remove_file(dir.path().join("untracked.txt"))?;
    assert!(!GitCli.checkout(dir.path())?.dirty);
    write(dir.path(), "a.txt", "edited")?;
    assert!(GitCli.checkout(dir.path())?.dirty);
    git(dir.path(), &["commit", "-q", "-am", "e"])?;

    git(dir.path(), &["checkout", "-q", "--detach"])?;
    let detached = GitCli.checkout(dir.path())?;
    assert_eq!(detached.branch, None);
    assert!(detached.head.is_some());
    Ok(())
}

#[test]
fn checkout_of_an_unborn_branch_has_no_head() -> TestResult {
    let dir = tempfile::tempdir()?;
    git(dir.path(), &["init", "-q", "-b", "trunk"])?;
    let info = GitCli.checkout(dir.path())?;
    assert_eq!(info.head, None);
    assert_eq!(info.branch.as_deref(), Some("trunk"));
    assert!(!info.dirty);
    Ok(())
}

#[test]
fn linked_worktree_is_not_primary_and_shares_the_common_dir() -> TestResult {
    let main = repo(&[("a.txt", "a")])?;
    let holder = tempfile::tempdir()?;
    let linked = holder.path().join("wt");
    git(
        main.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            linked.to_str().ok_or("the worktree path is not UTF-8")?,
        ],
    )?;
    let primary = GitCli.checkout(main.path())?;
    let other = GitCli.checkout(&linked)?;
    assert!(primary.is_primary);
    assert!(!other.is_primary);
    assert_eq!(other.root, fs::canonicalize(&linked)?);
    assert_eq!(other.common_dir, primary.common_dir);
    assert_eq!(other.branch.as_deref(), Some("feat"));
    Ok(())
}

#[test]
fn outside_a_repo_is_not_a_repo() -> TestResult {
    let dir = tempfile::tempdir()?;
    assert_eq!(GitCli.checkout(dir.path()), Err(GitError::NotARepo));
    Ok(())
}

#[test]
fn a_missing_directory_is_a_generic_failure() -> TestResult {
    let missing: PathBuf = tempfile::tempdir()?.path().join("missing");
    assert!(matches!(
        GitCli.checkout(&missing),
        Err(GitError::Failed(_))
    ));
    Ok(())
}

#[test]
#[ignore = "timing check; run by hand"]
fn perf_large_tree_sized() -> TestResult {
    let dir = tempfile::tempdir()?;
    for i in 0..5000 {
        write(
            dir.path(),
            &format!("src/d{}/f{i}.txt", i % 50),
            &format!("content {i}"),
        )?;
    }
    git(dir.path(), &["init", "-q", "-b", "main"])?;
    git(dir.path(), &["add", "-A"])?;
    git(dir.path(), &["commit", "-q", "-m", "init"])?;
    // Files written within the index's own timestamp are "racily clean": status would
    // re-read them on every run. A real repository's old files are not.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    git(dir.path(), &["status", "--short"])?;
    for i in 0..50 {
        write(dir.path(), &format!("src/d{i}/f{i}.txt"), "edited")?;
        write(dir.path(), &format!("src/d{i}/untracked{i}.txt"), "new")?;
    }
    let spec = with_groups(spec(&["src/**"]), &[("d1", &["src/d1/**"])]);
    // The repo decision is asked on the first call of a selector, so time a fresh one.
    let selecting = SelectingFingerprinter::new(
        Arc::new(GitCli),
        Arc::new(GitFingerprinter),
        Arc::new(WalkFingerprinter),
    );
    let started = Instant::now();
    selecting.fingerprint(dir.path(), &spec)?;
    let elapsed = started.elapsed();
    eprintln!("fingerprint took {elapsed:?}");
    assert!(elapsed.as_millis() < 150, "took {elapsed:?}");
    Ok(())
}
