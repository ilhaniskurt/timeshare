//! The release install source: a `dist` install receipt and self-update through axoupdater.
//!
//! This is the fourth tokio edge: axoupdater is async, so each call builds a
//! current-thread runtime of its own. Nothing on the hook path reaches this module.

use axoupdater::{AxoUpdater, AxoupdateError};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::ports::install::{
    InstallError, InstallObserver, InstallPhase, InstallProbe, InstallProgress, SourceUpdater,
    UpdatedBinary, UserPaths,
};
use timeshare_domain::install::{BinaryStep, InstallSource};

mod watch;
#[doc(hidden)]
pub use watch::{Stop, StopOnDrop, download_of, watch_downloads};

const APP: &str = "timeshare";
const TOKEN_VAR: &str = "AXOUPDATER_GITHUB_TOKEN";
const META_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TIMEOUT: Duration = Duration::from_secs(300);

/// Finds a `dist` install receipt that names the running binary.
pub struct DistReceiptProbe;

impl InstallProbe for DistReceiptProbe {
    fn name(&self) -> &'static str {
        "dist"
    }

    /// axoupdater compares the receipt with `current_exe()`, not with `exe`; the
    /// composition root passes the running binary, so the two agree.
    fn probe(&self, _exe: &Path, paths: &UserPaths) -> Result<Option<InstallSource>, InstallError> {
        let mut updater = AxoUpdater::new_for(APP);
        match updater.load_receipt() {
            Ok(_) => {}
            Err(AxoupdateError::NoReceipt { .. } | AxoupdateError::NoHome {}) => return Ok(None),
            Err(e) => return Err(InstallError::Parse(format!("dist receipt: {e}"))),
        }
        let ours = updater
            .check_receipt_is_for_this_executable()
            .map_err(|e| InstallError::Io(format!("dist receipt: {e}")))?;
        if !ours {
            return Ok(None);
        }
        let Some(receipt) = receipt_path(paths) else {
            return Ok(None);
        };
        let version = receipt_version(&receipt)?;
        Ok(Some(InstallSource::Release { version, receipt }))
    }
}

/// The receipt file axoupdater 0.10.3 loads (`receipt.rs`, `get_config_paths`):
/// `AXOUPDATER_CONFIG_WORKING_DIR` (the current dir), else `AXOUPDATER_CONFIG_PATH`, else
/// `$XDG_CONFIG_HOME/timeshare` when that dir exists, then `~/.config/timeshare`.
fn receipt_path(paths: &UserPaths) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = if std::env::var_os("AXOUPDATER_CONFIG_WORKING_DIR").is_some() {
        vec![std::env::current_dir().ok()?]
    } else if let Some(dir) = std::env::var_os("AXOUPDATER_CONFIG_PATH") {
        vec![dir.into()]
    } else {
        let xdg = paths.config_dir.join(APP);
        let mut dirs = Vec::new();
        if xdg.is_dir() {
            dirs.push(xdg);
        }
        dirs.push(paths.home.join(".config").join(APP));
        dirs
    };
    dirs.into_iter()
        .map(|d| d.join(format!("{APP}-receipt.json")))
        .find(|f| f.exists())
}

fn receipt_version(receipt: &Path) -> Result<String, InstallError> {
    let text = std::fs::read_to_string(receipt)
        .map_err(|e| InstallError::Io(format!("cannot read {}: {e}", receipt.display())))?;
    let doc: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| InstallError::Parse(format!("{}: {e}", receipt.display())))?;
    doc.get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| InstallError::Parse(format!("{}: no `version`", receipt.display())))
}

/// Replaces a release install with the newest GitHub release, through its `dist` installer.
pub struct ReleaseUpdater {
    /// `owner/repo`; empty when this build names no repository.
    github_repo: String,
    /// Where `<repo>/releases/download/<tag>/release-meta.json` lives.
    meta_base: String,
    connect_timeout: Duration,
    timeout: Duration,
}

impl ReleaseUpdater {
    /// An updater for `github_repo` (`owner/repo`, may be empty) with the default timeouts.
    pub fn new(github_repo: &str, meta_base: &str) -> Self {
        Self {
            github_repo: github_repo.to_owned(),
            meta_base: meta_base.to_owned(),
            connect_timeout: CONNECT_TIMEOUT,
            timeout: TIMEOUT,
        }
    }

    /// Shorter timeouts, for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, total: Duration) -> Self {
        self.connect_timeout = connect;
        self.timeout = total;
        self
    }

    fn repo(&self) -> Result<&str, InstallError> {
        if self.github_repo.is_empty() {
            return Err(tool_error(
                "this build has no GitHub repository configured".into(),
            ));
        }
        Ok(&self.github_repo)
    }

    /// The HTTP client axoupdater uses; its default client has no timeout.
    fn client(&self) -> Result<reqwest::Client, String> {
        reqwest::Client::builder()
            .connect_timeout(self.connect_timeout)
            .timeout(self.timeout)
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))
    }

    fn release_meta_schema(&self, repo: &str, version: &str) -> Option<u32> {
        let url = format!(
            "{}/{repo}/releases/download/v{version}/release-meta.json",
            self.meta_base.trim_end_matches('/')
        );
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(self.connect_timeout))
            .timeout_global(Some(self.timeout.min(META_TIMEOUT)))
            .build()
            .new_agent();
        let text = agent
            .get(&url)
            .call()
            .ok()?
            .body_mut()
            .read_to_string()
            .ok()?;
        let doc: serde_json::Value = serde_json::from_str(&text).ok()?;
        u32::try_from(doc.get("state_schema")?.as_u64()?).ok()
    }
}

impl SourceUpdater for ReleaseUpdater {
    fn handles(&self, step: &BinaryStep) -> bool {
        matches!(step, BinaryStep::Release)
    }

    fn new_state_schema(
        &self,
        _step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<Option<u32>, InstallError> {
        let Ok(repo) = self.repo() else {
            return Ok(None);
        };
        observer.progress(InstallProgress::new(InstallPhase::Checking));
        let version = block_on(async {
            let mut updater = updater(self.client()?)?;
            let version = updater.query_new_version().await.map_err(|e| text(&e))?;
            Ok::<_, String>(version.map(ToString::to_string))
        });
        let Some(Ok(Some(version))) = version else {
            return Ok(None);
        };
        Ok(self.release_meta_schema(repo, &version))
    }

    fn update(
        &self,
        _step: &BinaryStep,
        observer: &dyn InstallObserver,
    ) -> Result<UpdatedBinary, InstallError> {
        self.repo()?;
        observer.progress(InstallProgress::new(InstallPhase::Checking));
        let stop = Stop::new();
        // The installer runs inside `run()`, which blocks this thread: the watcher is another.
        // It is only an aid: no thread, or a watcher that panics, leaves the update as it is.
        let ran = std::thread::scope(|scope| {
            let guard = StopOnDrop(&stop);
            let watcher = if observer.watching() {
                std::thread::Builder::new()
                    .spawn_scoped(scope, || watch_downloads(observer, &stop, &self.meta_base))
                    .ok()
            } else {
                None
            };
            let ran = block_on(async {
                let mut updater = updater(self.client()?)?;
                let result = updater.run().await.map_err(|e| text(&e))?;
                Ok::<_, String>(result.map(|r| r.new_version.to_string()))
            });
            drop(guard);
            if let Some(watcher) = watcher {
                watcher.join().ok();
            }
            ran
        })
        .ok_or_else(|| tool_error("cannot start the async runtime".into()))?;
        match ran {
            Ok(ran) => Ok(updated_binary(ran)),
            Err(e) => Err(tool_error(format!(
                "{e}; set {TOKEN_VAR} if GitHub rate-limits you"
            ))),
        }
    }
}

/// What an update run did: `None` means no newer release, so this binary stays.
fn updated_binary(new_version: Option<String>) -> UpdatedBinary {
    match new_version {
        Some(version) => UpdatedBinary {
            version,
            changed: true,
        },
        None => UpdatedBinary {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            changed: false,
        },
    }
}

/// An updater loaded from this binary's receipt, quiet, on `client`, with the GitHub token
/// when set.
fn updater(client: reqwest::Client) -> Result<AxoUpdater, String> {
    let mut updater = AxoUpdater::new_for(APP);
    updater.set_client(client);
    updater.load_receipt().map_err(|e| text(&e))?;
    if let Ok(token) = std::env::var(TOKEN_VAR) {
        updater.set_github_token(&token);
    }
    updater.disable_installer_output();
    Ok(updater)
}

/// Runs `f` on a current-thread runtime; `None` when the runtime cannot start.
fn block_on<F: Future>(f: F) -> Option<F::Output> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    Some(runtime.block_on(f))
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "`AxoupdateError` is a foreign enum; only a timeout gets its own text, every other variant prints as it is"
)]
fn text(e: &AxoupdateError) -> String {
    match e {
        AxoupdateError::Reqwest(r) if r.is_timeout() => format!("the release host timed out: {e}"),
        _ => e.to_string(),
    }
}

fn tool_error(message: String) -> InstallError {
    InstallError::tool("release", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_newer_release_is_unchanged() {
        assert_eq!(
            updated_binary(None),
            UpdatedBinary {
                version: env!("CARGO_PKG_VERSION").into(),
                changed: false,
            }
        );
        assert_eq!(
            updated_binary(Some("9.9.9".into())),
            UpdatedBinary {
                version: "9.9.9".into(),
                changed: true,
            }
        );
    }
}
