//! Install detection: how the running binary was installed.

use crate::deps::InstallDeps;
use crate::error::AppError;
use crate::ports::git::CheckoutInfo;
use std::path::{Path, PathBuf};
use timeshare_domain::install::{BuildInfo, InstallSource, choose_source};

/// The manifest of the binary crate, relative to a checkout.
const CLI_MANIFEST: &str = "crates/timeshare-cli/Cargo.toml";

/// How the running binary was installed, and what was found on the way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedInstall {
    pub source: InstallSource,
    pub exe: PathBuf,
    /// The git state of the checkout, for a local-path install.
    pub checkout: Option<CheckoutInfo>,
    /// The primary checkout that the local-path checkout belongs to.
    pub main_checkout: Option<PathBuf>,
    /// How the running binary was built.
    pub build: BuildInfo,
    /// One line per probe that failed.
    pub warnings: Vec<String>,
}

/// Runs the install probes and picks the source of the running binary.
///
/// Only a failure to find the binary, or a local-path checkout that is gone, is an error.
/// A probe that fails becomes a warning.
pub fn detect_install(install: &InstallDeps) -> Result<DetectedInstall, AppError> {
    let exe = install.exe.path()?;
    let mut found = Vec::new();
    let mut warnings = Vec::new();
    for probe in &install.probes {
        match probe.probe(&exe, &install.paths) {
            Ok(Some(source)) => found.push(source),
            Ok(None) => {}
            Err(e) => warnings.push(format!("install probe {}: {e}", probe.name())),
        }
    }
    let source = choose_source(&install.build, &found, &exe);
    let (checkout, main_checkout) = match &source {
        InstallSource::LocalPath { checkout } => {
            let info = install.git.checkout(checkout).map_err(|e| {
                // A gone worktree: the nearest ancestor git can read names its main
                // checkout, when that holds the timeshare crate.
                let main = checkout
                    .ancestors()
                    .skip(1)
                    .find_map(|dir| install.git.checkout(dir).ok())
                    .and_then(|info| main_of(&info))
                    .filter(|main| install.files.is_file(&main.join(CLI_MANIFEST)))
                    .unwrap_or_else(|| checkout.clone());
                AppError::UnknownInstall(format!(
                    "the checkout {} that built this binary cannot be read ({e}); \
                     reinstall with `cargo install --path {}/crates/timeshare-cli`",
                    checkout.display(),
                    main.display()
                ))
            })?;
            let main = main_of(&info);
            (Some(info), main)
        }
        InstallSource::Release { .. }
        | InstallSource::CargoGit { .. }
        | InstallSource::CratesIo { .. }
        | InstallSource::Unknown { .. } => (None, None),
    };
    Ok(DetectedInstall {
        source,
        exe,
        checkout,
        main_checkout,
        build: install.build.clone(),
        warnings,
    })
}

impl DetectedInstall {
    /// Whether the binary is a build of its local checkout as it is now.
    pub fn is_current(&self) -> bool {
        self.checkout
            .as_ref()
            .is_some_and(|c| self.build.is_of(c.head.as_deref(), c.dirty))
    }

    /// The branch and the commit of the local checkout, and the commit of the binary when
    /// it is another: `develop a1b2c3d, dirty; installed 9f02ab1`.
    fn local_note(&self) -> Option<String> {
        let info = self.checkout.as_ref()?;
        let head: String = info.head.as_ref()?.chars().take(7).collect();
        let branch = info.branch.as_deref().unwrap_or("detached");
        let mut note = format!("{branch} {head}");
        if info.dirty {
            note.push_str(", dirty");
        }
        match self.build.commit() {
            Some(commit) if !self.is_current() => {
                note.push_str("; installed ");
                note.push_str(&commit);
            }
            _ => {}
        }
        Some(note)
    }
}

/// The primary checkout that `info` belongs to.
fn main_of(info: &CheckoutInfo) -> Option<PathBuf> {
    match (info.is_primary, &info.common_dir) {
        (false, Some(common)) => common.parent().map(Path::to_path_buf),
        _ => Some(info.root.clone()),
    }
}

/// One line that says how the binary was installed.
pub fn install_line(d: &DetectedInstall) -> String {
    match &d.source {
        InstallSource::LocalPath { checkout } => {
            let notes: Vec<String> = d.local_note().into_iter().collect();
            with_notes(format!("local checkout {}", checkout.display()), &notes)
        }
        InstallSource::Release { version, receipt } => {
            format!("release {version} (receipt {})", receipt.display())
        }
        InstallSource::CargoGit { url, rev } => {
            let notes: Vec<String> = rev.iter().map(|r| format!("rev {r}")).collect();
            with_notes(format!("cargo-git {url}"), &notes)
        }
        InstallSource::CratesIo { version } => format!("crates.io {version}"),
        InstallSource::Unknown { exe } => format!("unknown ({})", exe.display()),
    }
}

fn with_notes(line: String, notes: &[String]) -> String {
    if notes.is_empty() {
        line
    } else {
        format!("{line} ({})", notes.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::git::GitError;
    use crate::ports::install::InstallError;
    use crate::testing::{TestResult, install_world};

    fn checkout(root: &str, primary: bool, common: &str) -> CheckoutInfo {
        CheckoutInfo {
            root: root.into(),
            common_dir: Some(common.into()),
            is_primary: primary,
            branch: Some("main".into()),
            head: Some("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into()),
            dirty: false,
        }
    }

    fn local(path: &str) -> InstallSource {
        InstallSource::LocalPath {
            checkout: path.into(),
        }
    }

    #[test]
    fn detect_runs_probes_in_order_and_chooses() -> TestResult {
        let world = install_world();
        world.add_probe("dist", Ok(None));
        world.add_probe("cargo", Ok(Some(local("/src/ts"))));
        world
            .git()
            .set("/src/ts", checkout("/src/ts", true, "/src/ts/.git"));
        let found = detect_install(&world.deps())?;
        assert_eq!(found.source, local("/src/ts"));
        assert_eq!(found.exe, world.exe);
        assert_eq!(found.main_checkout, Some("/src/ts".into()));
        assert_eq!(
            found.checkout.ok_or("no checkout")?.root,
            PathBuf::from("/src/ts")
        );
        assert_eq!(found.warnings, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn probe_for_other_exe_does_not_match() -> TestResult {
        let world = install_world();
        world.add_probe("dist", Ok(None));
        world.add_probe("cargo", Ok(None));
        let found = detect_install(&world.deps())?;
        assert_eq!(found.source, InstallSource::Unknown { exe: world.exe });
        assert_eq!(found.checkout, None);
        assert_eq!(found.main_checkout, None);
        Ok(())
    }

    #[test]
    fn worktree_checkout_resolves_to_main() -> TestResult {
        let world = install_world();
        let wt = "/src/ts/.claude/worktrees/w";
        world.add_probe("cargo", Ok(Some(local(wt))));
        world.git().set(wt, checkout(wt, false, "/src/ts/.git"));
        let found = detect_install(&world.deps())?;
        assert_eq!(found.main_checkout, Some("/src/ts".into()));
        assert_eq!(found.checkout.ok_or("no checkout")?.root, PathBuf::from(wt));
        Ok(())
    }

    #[test]
    fn missing_checkout_is_unknown_install() -> TestResult {
        let world = install_world();
        let gone = "/nonexistent/timeshare-test/ts";
        world.add_probe("cargo", Ok(Some(local(gone))));
        // No checkout is set, so the fake git reports `NotARepo`.
        assert_eq!(
            world.deps().git.checkout(gone.as_ref()),
            Err(GitError::NotARepo)
        );
        let Err(AppError::UnknownInstall(msg)) = detect_install(&world.deps()) else {
            return Err("expected UnknownInstall".into());
        };
        assert!(msg.contains(gone), "{msg}");
        assert!(
            msg.contains(&format!("cargo install --path {gone}/crates/timeshare-cli")),
            "{msg}"
        );
        assert!(!msg.contains("<checkout>"), "{msg}");
        Ok(())
    }

    #[test]
    fn missing_worktree_names_the_command_for_its_main_checkout() -> TestResult {
        let world = install_world();
        let gone = "/src/ts/.claude/worktrees/gone";
        world.add_probe("cargo", Ok(Some(local(gone))));
        // The worktree is gone; the checkout it belonged to is still there.
        world
            .git()
            .set("/src/ts", checkout("/src/ts", true, "/src/ts/.git"));
        world
            .git()
            .set_error(gone, GitError::Failed("No such file or directory".into()));
        world.add_file("/src/ts/crates/timeshare-cli/Cargo.toml");
        let Err(AppError::UnknownInstall(msg)) = detect_install(&world.deps()) else {
            return Err("expected UnknownInstall".into());
        };
        assert!(msg.contains(gone), "{msg}");
        assert!(
            msg.contains("cargo install --path /src/ts/crates/timeshare-cli"),
            "{msg}"
        );
        Ok(())
    }

    #[test]
    fn missing_checkout_under_an_unrelated_repo_names_the_recorded_dir() -> TestResult {
        let world = install_world();
        let gone = "/home/u/src/ts";
        world.add_probe("cargo", Ok(Some(local(gone))));
        // `/home/u` is a git repo (dotfiles), but it holds no timeshare checkout.
        world
            .git()
            .set("/home/u", checkout("/home/u", true, "/home/u/.git"));
        world
            .git()
            .set_error(gone, GitError::Failed("No such file or directory".into()));
        let Err(AppError::UnknownInstall(msg)) = detect_install(&world.deps()) else {
            return Err("expected UnknownInstall".into());
        };
        assert!(
            msg.contains("cargo install --path /home/u/src/ts/crates/timeshare-cli"),
            "{msg}"
        );
        Ok(())
    }

    #[test]
    fn probe_error_becomes_a_warning_and_later_probes_still_run() -> TestResult {
        let world = install_world();
        world.add_probe("dist", Err(InstallError::Parse("bad receipt".into())));
        world.add_probe("cargo", Ok(Some(local("/src/ts"))));
        world
            .git()
            .set("/src/ts", checkout("/src/ts", true, "/src/ts/.git"));
        let found = detect_install(&world.deps())?;
        assert_eq!(found.source, local("/src/ts"));
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("dist"), "{:?}", found.warnings);
        assert!(
            found.warnings[0].contains("bad receipt"),
            "{:?}",
            found.warnings
        );
        Ok(())
    }

    fn detected(source: InstallSource, checkout: Option<CheckoutInfo>) -> DetectedInstall {
        DetectedInstall {
            source,
            exe: "/usr/bin/timeshare".into(),
            checkout,
            main_checkout: None,
            build: BuildInfo {
                sha: Some("a1b2c3d".into()),
                ..install_world().build
            },
            warnings: Vec::new(),
        }
    }

    #[test]
    fn install_line_per_source() {
        let mut info = checkout("/src/ts", true, "/src/ts/.git");
        assert_eq!(
            install_line(&detected(local("/src/ts"), Some(info.clone()))),
            "local checkout /src/ts (main a1b2c3d)"
        );
        info.dirty = true;
        assert_eq!(
            install_line(&detected(local("/src/ts"), Some(info.clone()))),
            "local checkout /src/ts (main a1b2c3d, dirty; installed a1b2c3d)"
        );
        let mut found = detected(local("/src/ts"), Some(info.clone()));
        found.build.sha = Some("9f02ab1".into());
        assert_eq!(
            install_line(&found),
            "local checkout /src/ts (main a1b2c3d, dirty; installed 9f02ab1)"
        );
        info.branch = None;
        info.dirty = false;
        let found = detected(local("/src/ts"), Some(info.clone()));
        assert!(found.is_current());
        assert_eq!(
            install_line(&found),
            "local checkout /src/ts (detached a1b2c3d)"
        );
        info.head = None;
        info.dirty = false;
        assert_eq!(
            install_line(&detected(local("/src/ts"), Some(info))),
            "local checkout /src/ts"
        );
        assert_eq!(
            install_line(&detected(
                InstallSource::Release {
                    version: "0.2.0".into(),
                    receipt: "/c/timeshare-receipt.json".into()
                },
                None
            )),
            "release 0.2.0 (receipt /c/timeshare-receipt.json)"
        );
        assert_eq!(
            install_line(&detected(
                InstallSource::CargoGit {
                    url: "https://example.test/ts.git".into(),
                    rev: Some("a1b2c3d".into())
                },
                None
            )),
            "cargo-git https://example.test/ts.git (rev a1b2c3d)"
        );
        assert_eq!(
            install_line(&detected(
                InstallSource::CargoGit {
                    url: "https://example.test/ts.git".into(),
                    rev: None
                },
                None
            )),
            "cargo-git https://example.test/ts.git"
        );
        assert_eq!(
            install_line(&detected(
                InstallSource::CratesIo {
                    version: "0.3.0".into()
                },
                None
            )),
            "crates.io 0.3.0"
        );
        assert_eq!(
            install_line(&detected(
                InstallSource::Unknown {
                    exe: "/usr/bin/timeshare".into()
                },
                None
            )),
            "unknown (/usr/bin/timeshare)"
        );
    }
}
