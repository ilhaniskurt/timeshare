//! Install sources, build identity and the update plan. Pure rules; probing and running happen in the cli.

use std::path::{Path, PathBuf};

/// How this binary was built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildKind {
    Local,
    CargoGit,
    CratesIo,
    Release,
}

impl BuildKind {
    /// The name in the `--version` line and in the build script's `KINDS`.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::CargoGit => "cargo-git",
            Self::CratesIo => "crates-io",
            Self::Release => "release",
        }
    }

    /// The kind with the name `s`.
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Local, Self::CargoGit, Self::CratesIo, Self::Release]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

/// Version and build identity of the running binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildInfo {
    pub version: String,
    pub kind: BuildKind,
    pub sha: Option<String>,
    pub dirty: bool,
}

impl BuildInfo {
    /// One line for `--version`, e.g. `0.1.0 (local a1b2c3d, dirty)`.
    pub fn version_line(&self) -> String {
        let mut line = format!("{} ({}", self.version, self.kind.as_str());
        match &self.sha {
            Some(sha) => {
                line.push(' ');
                line.push_str(sha);
            }
            None => line.push_str(", unknown sha"),
        }
        if self.dirty {
            line.push_str(", dirty");
        }
        line.push(')');
        line
    }

    /// The commit this binary was built from, and whether the tree had changes then:
    /// `a1b2c3d` or `a1b2c3d, dirty`. `None` when the commit is not known.
    pub fn commit(&self) -> Option<String> {
        let sha = self.sha.as_ref()?;
        Some(if self.dirty {
            format!("{sha}, dirty")
        } else {
            sha.clone()
        })
    }

    /// Whether a build of a checkout at commit `head` gives this binary again. Uncommitted
    /// changes, then or now, mean that the commit proves nothing.
    pub fn is_of(&self, head: Option<&str>, dirty: bool) -> bool {
        let (Some(sha), Some(head)) = (self.sha.as_deref(), head) else {
            return false;
        };
        !self.dirty && !dirty && !sha.is_empty() && head.starts_with(sha)
    }
}

/// Where the installed binary came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallSource {
    Release { version: String, receipt: PathBuf },
    LocalPath { checkout: PathBuf },
    CargoGit { url: String, rev: Option<String> },
    CratesIo { version: String },
    Unknown { exe: PathBuf },
}

/// Picks the source for the running binary from probe results.
///
/// Probes already checked that each entry holds `exe`, so paths are not compared here.
/// A release receipt only counts when the binary carries the release marker.
pub fn choose_source(build: &BuildInfo, found: &[InstallSource], exe: &Path) -> InstallSource {
    let is_release = |s: &&InstallSource| matches!(s, InstallSource::Release { .. });
    if build.kind == BuildKind::Release
        && let Some(source) = found.iter().find(is_release)
    {
        return source.clone();
    }
    found
        .iter()
        .find(|s| !is_release(s))
        .cloned()
        .unwrap_or_else(|| InstallSource::Unknown {
            exe: exe.to_path_buf(),
        })
}

/// Where the plugin marketplace is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarketplaceSource {
    Directory(PathBuf),
    GitHub {
        repo: String,
        git_ref: Option<String>,
    },
}

/// The marketplace that matches an install source.
pub fn marketplace_for(source: &InstallSource, github_repo: &str) -> MarketplaceSource {
    match source {
        InstallSource::LocalPath { checkout } => MarketplaceSource::Directory(checkout.clone()),
        InstallSource::Release { version, .. } | InstallSource::CratesIo { version } => {
            MarketplaceSource::GitHub {
                repo: github_repo.to_owned(),
                git_ref: Some(format!("v{version}")),
            }
        }
        InstallSource::CargoGit { .. } | InstallSource::Unknown { .. } => {
            MarketplaceSource::GitHub {
                repo: github_repo.to_owned(),
                git_ref: None,
            }
        }
    }
}

/// Plugin state in one harness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessStatus {
    NotInstalled,
    Installed {
        marketplace: MarketplaceSource,
        plugin_version: Option<String>,
    },
    /// The marketplace is added but the plugin is not installed: a half-finished setup.
    Partial {
        marketplace: MarketplaceSource,
    },
}

/// What `update` does to the binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BinaryStep {
    CargoPath {
        checkout: PathBuf,
    },
    CargoGit {
        url: String,
    },
    CratesIo,
    Release,
    /// The installed binary is a build of the checkout as it is.
    Current,
    Skip,
    Refuse(String),
}

/// What `update` does to the plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginStep {
    Reinstall,
    /// The installed plugin has the files of its source.
    Current,
    /// `git_ref: None` means the update use case sets the tag after the binary step.
    Update {
        git_ref: Option<String>,
    },
    NotSetUp,
    /// The marketplace is added but the plugin is not: `setup` has to finish first.
    Unfinished,
    Skip,
}

/// Compares the state schema version of two binaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaCheck {
    Same(u32),
    Differs { ours: u32, new: u32 },
    Unknown,
}

/// Which parts `update` replaces (`--binary-only` and `--plugin-only` narrow it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateScope {
    #[default]
    All,
    BinaryOnly,
    PluginOnly,
}

/// Ordered steps for one `update` run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePlan {
    pub source: InstallSource,
    pub binary: BinaryStep,
    pub plugin: PluginStep,
}

impl UpdatePlan {
    /// Takes the steps out that would install again what is there. Only the steps of local
    /// files can be known to: a build of a checkout, a plugin from a directory.
    pub fn leave_out(&mut self, binary_current: bool, plugin_current: bool) {
        if binary_current && matches!(self.binary, BinaryStep::CargoPath { .. }) {
            self.binary = BinaryStep::Current;
        }
        if plugin_current && self.plugin == PluginStep::Reinstall {
            self.plugin = PluginStep::Current;
        }
    }
}

/// Decides the binary and plugin steps from the source, the harness state and the scope.
pub fn plan_update(
    source: &InstallSource,
    harness: &HarnessStatus,
    scope: UpdateScope,
) -> UpdatePlan {
    let binary = if scope == UpdateScope::PluginOnly {
        BinaryStep::Skip
    } else {
        match source {
            InstallSource::LocalPath { checkout } => BinaryStep::CargoPath {
                checkout: checkout.clone(),
            },
            InstallSource::CargoGit { url, .. } => BinaryStep::CargoGit { url: url.clone() },
            InstallSource::CratesIo { .. } => BinaryStep::CratesIo,
            InstallSource::Release { .. } => BinaryStep::Release,
            InstallSource::Unknown { .. } => BinaryStep::Refuse(
                "cannot tell how this timeshare was installed; reinstall with the release \
                 installer (see the README), with cargo install timeshare-cli, or with \
                 cargo install --path <checkout>/crates/timeshare-cli"
                    .into(),
            ),
        }
    };
    let plugin = if scope == UpdateScope::BinaryOnly {
        PluginStep::Skip
    } else {
        match harness {
            HarnessStatus::NotInstalled => PluginStep::NotSetUp,
            HarnessStatus::Partial { .. } => PluginStep::Unfinished,
            HarnessStatus::Installed {
                marketplace: MarketplaceSource::Directory(_),
                ..
            } => PluginStep::Reinstall,
            HarnessStatus::Installed {
                marketplace: MarketplaceSource::GitHub { .. },
                ..
            } => PluginStep::Update { git_ref: None },
        }
    };
    UpdatePlan {
        source: source.clone(),
        binary,
        plugin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn local() -> BuildInfo {
        BuildInfo {
            version: "0.1.0".into(),
            kind: BuildKind::Local,
            sha: None,
            dirty: false,
        }
    }
    fn release_build() -> BuildInfo {
        BuildInfo {
            version: "0.2.0".into(),
            kind: BuildKind::Release,
            sha: None,
            dirty: false,
        }
    }
    fn release_src() -> InstallSource {
        InstallSource::Release {
            version: "0.2.0".into(),
            receipt: "/r".into(),
        }
    }
    fn local_src() -> InstallSource {
        InstallSource::LocalPath {
            checkout: "/src/ts".into(),
        }
    }
    fn installed(marketplace: MarketplaceSource) -> HarnessStatus {
        HarnessStatus::Installed {
            marketplace,
            plugin_version: None,
        }
    }

    #[test]
    fn build_kind_names_parse_back() {
        for kind in [
            BuildKind::Local,
            BuildKind::CargoGit,
            BuildKind::CratesIo,
            BuildKind::Release,
        ] {
            assert_eq!(BuildKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(BuildKind::parse("other"), None);
    }

    #[test]
    fn version_line_local_dirty() {
        let b = BuildInfo {
            version: "0.1.0".into(),
            kind: BuildKind::Local,
            sha: Some("a1b2c3d".into()),
            dirty: true,
        };
        assert_eq!(b.version_line(), "0.1.0 (local a1b2c3d, dirty)");
    }

    #[test]
    fn a_clean_build_of_the_commit_of_a_clean_checkout_is_current() {
        let built = |sha: Option<&str>, dirty| BuildInfo {
            sha: sha.map(str::to_owned),
            dirty,
            ..local()
        };
        let head = Some("a1b2c3d4e5f6");
        assert!(built(Some("a1b2c3d"), false).is_of(head, false));
        assert!(!built(Some("a1b2c3d"), false).is_of(head, true));
        assert!(!built(Some("a1b2c3d"), true).is_of(head, false));
        assert!(!built(Some("9999999"), false).is_of(head, false));
        assert!(!built(Some(""), false).is_of(head, false));
        assert!(!built(None, false).is_of(head, false));
        assert!(!built(Some("a1b2c3d"), false).is_of(None, false));
    }

    #[test]
    fn the_commit_of_a_build_says_when_it_was_dirty() {
        let mut b = local();
        assert_eq!(b.commit(), None);
        b.sha = Some("a1b2c3d".into());
        assert_eq!(b.commit().as_deref(), Some("a1b2c3d"));
        b.dirty = true;
        assert_eq!(b.commit().as_deref(), Some("a1b2c3d, dirty"));
    }

    #[test]
    fn only_local_steps_are_left_out() {
        let dir = HarnessStatus::Installed {
            marketplace: MarketplaceSource::Directory("/src/ts".into()),
            plugin_version: None,
        };
        let gh = HarnessStatus::Installed {
            marketplace: MarketplaceSource::GitHub {
                repo: "o/ts".into(),
                git_ref: None,
            },
            plugin_version: None,
        };
        let mut plan = plan_update(&local_src(), &dir, UpdateScope::All);
        plan.leave_out(true, false);
        assert_eq!(plan.binary, BinaryStep::Current);
        assert_eq!(plan.plugin, PluginStep::Reinstall);
        plan.leave_out(false, true);
        assert_eq!(plan.plugin, PluginStep::Current);
        for source in [
            release_src(),
            InstallSource::CratesIo {
                version: "0.1.0".into(),
            },
            InstallSource::CargoGit {
                url: "https://x.test/ts.git".into(),
                rev: None,
            },
        ] {
            let before = plan_update(&source, &gh, UpdateScope::All);
            let mut after = before.clone();
            after.leave_out(true, true);
            assert_eq!(after, before);
        }
    }

    #[test]
    fn version_line_release_and_unknown_sha() {
        assert_eq!(
            BuildInfo {
                version: "0.2.0".into(),
                kind: BuildKind::Release,
                sha: Some("a1b2c3d".into()),
                dirty: false
            }
            .version_line(),
            "0.2.0 (release a1b2c3d)"
        );
        assert_eq!(local().version_line(), "0.1.0 (local, unknown sha)");
        assert_eq!(
            BuildInfo {
                version: "0.1.0".into(),
                kind: BuildKind::CargoGit,
                sha: Some("a1b2c3d".into()),
                dirty: false
            }
            .version_line(),
            "0.1.0 (cargo-git a1b2c3d)"
        );
    }

    #[test]
    fn release_receipt_ignored_without_release_marker() {
        let found = [release_src(), local_src()];
        assert_eq!(
            choose_source(&local(), &found, Path::new("/h/.cargo/bin/timeshare")),
            local_src()
        );
    }

    #[test]
    fn release_marker_prefers_receipt() {
        let found = [local_src(), release_src()];
        assert_eq!(
            choose_source(
                &release_build(),
                &found,
                Path::new("/h/.cargo/bin/timeshare")
            ),
            release_src()
        );
    }

    #[test]
    fn release_marker_without_receipt_falls_back_to_first_other() {
        let found = [local_src()];
        assert_eq!(
            choose_source(&release_build(), &found, Path::new("/x")),
            local_src()
        );
    }

    #[test]
    fn nothing_found_is_unknown_with_exe() {
        let exe = Path::new("/h/.cargo/bin/timeshare");
        assert_eq!(
            choose_source(&local(), &[], exe),
            InstallSource::Unknown { exe: exe.into() }
        );
        // A release receipt alone does not count for a non-release build.
        assert_eq!(
            choose_source(&local(), &[release_src()], exe),
            InstallSource::Unknown { exe: exe.into() }
        );
    }

    #[test]
    fn marketplace_for_local_is_directory_else_github() {
        assert_eq!(
            marketplace_for(&local_src(), "o/r"),
            MarketplaceSource::Directory("/src/ts".into())
        );
        assert_eq!(
            marketplace_for(&release_src(), "o/r"),
            MarketplaceSource::GitHub {
                repo: "o/r".into(),
                git_ref: Some("v0.2.0".into())
            }
        );
        assert_eq!(
            marketplace_for(
                &InstallSource::CargoGit {
                    url: "u".into(),
                    rev: None
                },
                "o/r"
            ),
            MarketplaceSource::GitHub {
                repo: "o/r".into(),
                git_ref: None
            }
        );
        assert_eq!(
            marketplace_for(&InstallSource::Unknown { exe: "/x".into() }, "o/r"),
            MarketplaceSource::GitHub {
                repo: "o/r".into(),
                git_ref: None
            }
        );
    }

    #[test]
    fn plan_local_rebuilds_and_reinstalls_plugin() {
        let plan = plan_update(
            &local_src(),
            &installed(MarketplaceSource::Directory("/src/ts".into())),
            UpdateScope::All,
        );
        assert_eq!(plan.source, local_src());
        assert_eq!(
            plan.binary,
            BinaryStep::CargoPath {
                checkout: "/src/ts".into()
            }
        );
        assert_eq!(plan.plugin, PluginStep::Reinstall);
    }

    #[test]
    fn plan_release_updates_plugin_to_tag() {
        let plan = plan_update(
            &release_src(),
            &installed(MarketplaceSource::GitHub {
                repo: "o/r".into(),
                git_ref: None,
            }),
            UpdateScope::All,
        );
        assert_eq!(plan.binary, BinaryStep::Release);
        assert_eq!(plan.plugin, PluginStep::Update { git_ref: None });
    }

    #[test]
    fn plan_plugin_step_follows_installed_marketplace() {
        let dir = installed(MarketplaceSource::Directory("/src/ts".into()));
        let gh = installed(MarketplaceSource::GitHub {
            repo: "o/r".into(),
            git_ref: None,
        });
        assert_eq!(
            plan_update(&release_src(), &dir, UpdateScope::All).plugin,
            PluginStep::Reinstall
        );
        assert_eq!(
            plan_update(&local_src(), &gh, UpdateScope::All).plugin,
            PluginStep::Update { git_ref: None }
        );
    }

    #[test]
    fn plan_cargo_git_uses_url() {
        let src = InstallSource::CargoGit {
            url: "https://h/o/r".into(),
            rev: None,
        };
        let plan = plan_update(
            &src,
            &installed(MarketplaceSource::GitHub {
                repo: "o/r".into(),
                git_ref: None,
            }),
            UpdateScope::All,
        );
        assert_eq!(
            plan.binary,
            BinaryStep::CargoGit {
                url: "https://h/o/r".into()
            }
        );
    }

    #[test]
    fn crates_io_pins_marketplace_to_its_tag() {
        let src = InstallSource::CratesIo {
            version: "0.3.0".into(),
        };
        assert_eq!(
            marketplace_for(&src, "o/r"),
            MarketplaceSource::GitHub {
                repo: "o/r".into(),
                git_ref: Some("v0.3.0".into())
            }
        );
    }

    #[test]
    fn plan_crates_io_reinstalls_from_crates_io() {
        let src = InstallSource::CratesIo {
            version: "0.3.0".into(),
        };
        let plan = plan_update(&src, &HarnessStatus::NotInstalled, UpdateScope::All);
        assert_eq!(plan.binary, BinaryStep::CratesIo);
    }

    #[test]
    fn plan_unknown_refuses_binary() {
        let src = InstallSource::Unknown {
            exe: "/x/timeshare".into(),
        };
        let plan = plan_update(&src, &HarnessStatus::NotInstalled, UpdateScope::All);
        assert_eq!(
            plan.binary,
            BinaryStep::Refuse(
                "cannot tell how this timeshare was installed; reinstall with the release \
                 installer (see the README), with cargo install timeshare-cli, or with \
                 cargo install --path <checkout>/crates/timeshare-cli"
                    .into()
            )
        );
    }

    #[test]
    fn plan_flags_skip_parts() {
        let h = installed(MarketplaceSource::Directory("/src/ts".into()));
        let only_binary = plan_update(&local_src(), &h, UpdateScope::BinaryOnly);
        assert_eq!(only_binary.plugin, PluginStep::Skip);
        assert_eq!(
            only_binary.binary,
            BinaryStep::CargoPath {
                checkout: "/src/ts".into()
            }
        );

        let only_plugin = plan_update(&local_src(), &h, UpdateScope::PluginOnly);
        assert_eq!(only_plugin.binary, BinaryStep::Skip);
        assert_eq!(only_plugin.plugin, PluginStep::Reinstall);

        let not_installed =
            plan_update(&local_src(), &HarnessStatus::NotInstalled, UpdateScope::All);
        assert_eq!(not_installed.plugin, PluginStep::NotSetUp);
    }

    #[test]
    fn plan_partial_plugin_is_unfinished() {
        let partial = HarnessStatus::Partial {
            marketplace: MarketplaceSource::Directory("/src/ts".into()),
        };
        assert_eq!(
            plan_update(&local_src(), &partial, UpdateScope::All).plugin,
            PluginStep::Unfinished
        );
    }
}
