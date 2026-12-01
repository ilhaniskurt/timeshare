//! Exposes how this binary was built: `TIMESHARE_BUILD_KIND`, `TIMESHARE_BUILD_SHA` and
//! `TIMESHARE_BUILD_DIRTY`, read with `env!` in `lib.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What a build of the workspace reads, relative to this crate.
const SOURCES: [&str; 3] = ["../../crates", "../../Cargo.toml", "../../Cargo.lock"];

// The names of `timeshare_domain::install::BuildKind`; a build script cannot use the crate.
const KINDS: [&str; 4] = ["local", "cargo-git", "crates-io", "release"];

fn main() {
    println!("cargo:rerun-if-env-changed=TIMESHARE_BUILD_KIND");
    println!("cargo:rerun-if-env-changed=CARGO_HOME");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());

    let kind = kind(&manifest);
    println!("cargo:rustc-env=TIMESHARE_BUILD_KIND={kind}");
    // A packaged crate is no checkout: git would answer for a repository around `$CARGO_HOME`.
    let packaged = kind == "crates-io";
    let sha = if packaged {
        packaged_sha(&manifest)
    } else {
        git(&manifest, &["rev-parse", "--short=7", "HEAD"])
    }
    .unwrap_or_default();
    // Only what goes into the build counts, as in `watch_sources`: another change would stay
    // in the binary after it is gone from the tree. `update` trusts a clean local build to be
    // the commit, so an untracked source counts there. Cargo writes `.cargo-ok` into its
    // own checkouts. A release or crates.io build is never dirty.
    let untracked = if kind == "local" { "normal" } else { "no" };
    let changes = || {
        let untracked = format!("--untracked-files={untracked}");
        let mut args = vec!["status", "--porcelain", untracked.as_str(), "--"];
        args.extend(SOURCES);
        git(&manifest, &args).is_some_and(|s| !s.is_empty())
    };
    let dirty = kind != "release" && !packaged && changes();
    println!("cargo:rustc-env=TIMESHARE_BUILD_SHA={sha}");
    println!("cargo:rustc-env=TIMESHARE_BUILD_DIRTY={}", u8::from(dirty));
    watch_head(&manifest);
    watch_sources(&manifest);
}

/// The env value when set; else `cargo-git` under `$CARGO_HOME/git/checkouts`, `crates-io`
/// under `$CARGO_HOME/registry/src`; else `local`.
fn kind(manifest: &Path) -> String {
    if let Some(kind) = std::env::var("TIMESHARE_BUILD_KIND")
        .ok()
        .filter(|k| !k.is_empty())
    {
        assert!(
            KINDS.contains(&kind.as_str()),
            "TIMESHARE_BUILD_KIND must be one of {KINDS:?}, not {kind:?}"
        );
        return kind;
    }
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
    let under = |dir: &str| {
        cargo_home
            .as_ref()
            .is_some_and(|home| manifest.starts_with(home.join(dir)))
    };
    if under("git/checkouts") {
        "cargo-git"
    } else if under("registry/src") {
        "crates-io"
    } else {
        "local"
    }
    .to_owned()
}

/// The short commit sha that `cargo publish` wrote into `.cargo_vcs_info.json` of a packaged
/// crate: `{"git": {"sha1": "<40 hex>"}, ...}`. A build script has no JSON parser.
fn packaged_sha(manifest: &Path) -> Option<String> {
    let text = std::fs::read_to_string(manifest.join(".cargo_vcs_info.json")).ok()?;
    let after_key = text.split_once("\"sha1\"")?.1;
    let value = after_key.split('"').nth(1)?;
    let sha: String = value.chars().take(7).collect();
    (sha.len() == 7 && sha.chars().all(|c| c.is_ascii_hexdigit())).then_some(sha)
}

/// Trimmed stdout of `git args` in `dir`; `None` when git is missing or fails.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Rebuild when the checked-out commit changes. Only paths that exist are named, because
/// cargo reruns on every build for a path that is missing.
fn watch_head(manifest: &Path) {
    let mut watch = vec!["HEAD".to_owned()];
    watch.extend(git(manifest, &["symbolic-ref", "-q", "HEAD"]));
    watch.push("packed-refs".to_owned());
    for name in watch {
        let Some(path) = git(manifest, &["rev-parse", "--git-path", &name]) else {
            continue;
        };
        let path = manifest.join(path);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// Rebuild when a workspace source changes, so `dirty` follows uncommitted edits. Cargo
/// scans a directory recursively. A path that is missing (a packaged crate) is skipped.
fn watch_sources(manifest: &Path) {
    for rel in SOURCES {
        let path = manifest.join(rel);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}
