//! The Claude Code harness: the plugin is managed through the `claude plugin` commands.

use crate::tool::{Tool, run_tool};
use crate::tree::same_tree;
use serde_json::Value;
use std::path::{Path, PathBuf};
use timeshare_app::ports::harness::Harness;
use timeshare_app::ports::install::{
    InstallError, InstallObserver, InstallPhase, InstallProgress, Unobserved,
};
use timeshare_domain::install::{HarnessStatus, MarketplaceSource, PluginStep};

const TOOL: &str = "claude";
/// What Claude Code adds to its copy of a plugin.
const MARKERS: [&str; 2] = [".in_use", ".orphaned_at"];

/// Installs the plugin into Claude Code with `claude plugin ...`.
pub struct ClaudeCodeHarness {
    /// The claude program.
    pub claude: PathBuf,
    /// The marketplace name the plugin is installed from.
    pub marketplace: String,
    /// The plugin name inside that marketplace.
    pub plugin: String,
}

/// The plugin as `claude plugin list` shows it.
struct InstalledPlugin {
    version: Option<String>,
    /// Where Claude Code keeps its copy of the files.
    path: Option<PathBuf>,
}

impl ClaudeCodeHarness {
    fn plugin_id(&self) -> String {
        format!("{}@{}", self.plugin, self.marketplace)
    }

    /// Runs `claude args...` and returns its stdout. A failure carries the last stderr lines.
    /// The command line goes to `observer` first.
    fn run(&self, args: &[&str], observer: &dyn InstallObserver) -> Result<Vec<u8>, InstallError> {
        let label = format!("{TOOL} {}", args.join(" "));
        observer.progress(InstallProgress::new(InstallPhase::Plugin).detail(label.clone()));
        run_tool(&Tool::quiet(TOOL, &self.claude, &label), args, |e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "claude is not on PATH; install Claude Code first".to_owned()
            } else {
                format!("cannot run {}: {e}", self.claude.display())
            }
        })
    }

    fn run_json(&self, args: &[&str]) -> Result<Vec<Value>, InstallError> {
        let out = self.run(args, &Unobserved)?;
        let doc: Value = serde_json::from_slice(&out)
            .map_err(|e| InstallError::Parse(format!("claude {}: {e}", args.join(" "))))?;
        let Value::Array(items) = doc else {
            return Err(InstallError::Parse(format!(
                "claude {} did not print a JSON array",
                args.join(" ")
            )));
        };
        Ok(items)
    }

    fn marketplace_entry(&self) -> Result<Option<MarketplaceSource>, InstallError> {
        let entries = self.run_json(&["plugin", "marketplace", "list", "--json"])?;
        let Some(entry) = entries
            .iter()
            .find(|e| e.get("name").and_then(Value::as_str) == Some(&self.marketplace))
        else {
            return Ok(None);
        };
        let field = |key: &str| entry.get(key).and_then(Value::as_str);
        let missing = |key: &str| {
            InstallError::Parse(format!(
                "marketplace {} has no `{key}` in `claude plugin marketplace list --json`",
                self.marketplace
            ))
        };
        match field("source") {
            Some("directory") => Ok(Some(MarketplaceSource::Directory(
                field("path").ok_or_else(|| missing("path"))?.into(),
            ))),
            Some("github") => Ok(Some(MarketplaceSource::GitHub {
                repo: field("repo").ok_or_else(|| missing("repo"))?.to_owned(),
                git_ref: field("ref").map(str::to_owned),
            })),
            other => {
                let found = match other {
                    Some(kind) => format!("source \"{kind}\""),
                    None => "no source field".to_owned(),
                };
                Err(InstallError::Parse(format!(
                    "marketplace {name} has {found}, which setup cannot manage; \
                     run `claude plugin marketplace remove {name}`, then set up again",
                    name = self.marketplace
                )))
            }
        }
    }

    /// `None` when the plugin is not installed.
    fn plugin_entry(&self) -> Result<Option<InstalledPlugin>, InstallError> {
        let id = self.plugin_id();
        let plugins = self.run_json(&["plugin", "list", "--json"])?;
        Ok(plugins
            .iter()
            .find(|p| p.get("id").and_then(Value::as_str) == Some(&id))
            .map(|p| InstalledPlugin {
                version: p.get("version").and_then(Value::as_str).map(str::to_owned),
                path: p
                    .get("installPath")
                    .and_then(Value::as_str)
                    .map(PathBuf::from),
            }))
    }

    /// The arguments of `claude plugin install` for this plugin.
    fn install_args(&self) -> Vec<String> {
        vec!["plugin".to_owned(), "install".to_owned(), self.plugin_id()]
    }

    fn run_args(
        &self,
        args: &[String],
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args, observer)?;
        Ok(())
    }

    /// The directory of the plugin in the marketplace directory `dir`.
    fn source_dir(&self, dir: &Path) -> Option<PathBuf> {
        let text = std::fs::read(dir.join(".claude-plugin/marketplace.json")).ok()?;
        let doc: Value = serde_json::from_slice(&text).ok()?;
        let plugins = doc.get("plugins")?.as_array()?;
        let entry = plugins
            .iter()
            .find(|p| p.get("name").and_then(Value::as_str) == Some(&self.plugin))?;
        Some(dir.join(entry.get("source")?.as_str()?))
    }

    fn marketplace_add(
        &self,
        m: &MarketplaceSource,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        self.run_args(&add_args(m), observer)
    }

    fn plugin_install(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.run_args(&self.install_args(), observer)
    }

    fn plugin_uninstall(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.run(&["plugin", "uninstall", &self.plugin_id()], observer)?;
        Ok(())
    }

    fn marketplace_remove(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.run(
            &["plugin", "marketplace", "remove", &self.marketplace],
            observer,
        )?;
        Ok(())
    }

    fn marketplace_update(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.run(
            &["plugin", "marketplace", "update", &self.marketplace],
            observer,
        )?;
        Ok(())
    }

    /// The marketplace is pinned to a ref that cannot change in place: `claude` refuses to add
    /// the same marketplace with another ref, so the old one goes first.
    fn repin(
        &self,
        repo: &str,
        git_ref: &str,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        self.plugin_uninstall(observer)?;
        self.marketplace_remove(observer)?;
        self.marketplace_add(
            &MarketplaceSource::GitHub {
                repo: repo.to_owned(),
                git_ref: Some(git_ref.to_owned()),
            },
            observer,
        )?;
        self.plugin_install(observer)
    }

    /// The repo and ref to pin the marketplace to, unless it is pinned to that ref now.
    fn repin_target<'a>(
        &self,
        m: &'a MarketplaceSource,
        git_ref: Option<&'a str>,
    ) -> Result<Option<(&'a str, &'a str)>, InstallError> {
        let (MarketplaceSource::GitHub { repo, .. }, Some(target)) = (m, git_ref) else {
            return Ok(None);
        };
        let pinned = match self.marketplace_entry()? {
            Some(MarketplaceSource::GitHub { git_ref, .. }) => git_ref,
            Some(MarketplaceSource::Directory(_)) | None => None,
        };
        Ok((pinned.as_deref() != Some(target)).then_some((repo.as_str(), target)))
    }
}

/// The arguments of `claude plugin marketplace add` for `m`.
fn add_args(m: &MarketplaceSource) -> Vec<String> {
    vec![
        "plugin".to_owned(),
        "marketplace".to_owned(),
        "add".to_owned(),
        add_arg(m),
    ]
}

/// The full command line of `claude args...`, for display.
fn command_line(args: Vec<String>) -> Vec<String> {
    std::iter::once(TOOL.to_owned()).chain(args).collect()
}

/// The source argument of `claude plugin marketplace add`: a directory, or `owner/repo[#ref]`.
fn add_arg(m: &MarketplaceSource) -> String {
    match m {
        MarketplaceSource::Directory(dir) => dir.display().to_string(),
        MarketplaceSource::GitHub {
            repo,
            git_ref: Some(r),
        } => format!("{repo}#{r}"),
        MarketplaceSource::GitHub {
            repo,
            git_ref: None,
        } => repo.clone(),
    }
}

impl Harness for ClaudeCodeHarness {
    fn name(&self) -> &'static str {
        "cc"
    }

    fn status(&self) -> Result<HarnessStatus, InstallError> {
        let Some(marketplace) = self.marketplace_entry()? else {
            return Ok(HarnessStatus::NotInstalled);
        };
        Ok(match self.plugin_entry()? {
            None => HarnessStatus::Partial { marketplace },
            Some(plugin) => HarnessStatus::Installed {
                marketplace,
                plugin_version: plugin.version,
            },
        })
    }

    fn is_current(&self, m: &MarketplaceSource) -> bool {
        let MarketplaceSource::Directory(dir) = m else {
            return false;
        };
        let installed = self.plugin_entry().ok().flatten().and_then(|p| p.path);
        match (self.source_dir(dir), installed) {
            (Some(source), Some(installed)) => same_tree(&source, &installed, &MARKERS),
            _ => false,
        }
    }

    fn install_commands(&self, m: &MarketplaceSource) -> Vec<Vec<String>> {
        vec![command_line(add_args(m)), command_line(self.install_args())]
    }

    fn install(
        &self,
        m: &MarketplaceSource,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        self.marketplace_add(m, observer)?;
        self.plugin_install(observer)
    }

    fn finish_commands(&self) -> Vec<Vec<String>> {
        vec![command_line(self.install_args())]
    }

    fn finish(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        self.plugin_install(observer)
    }

    fn update(
        &self,
        m: &MarketplaceSource,
        step: &PluginStep,
        observer: &dyn InstallObserver,
    ) -> Result<(), InstallError> {
        match step {
            PluginStep::Current
            | PluginStep::Skip
            | PluginStep::NotSetUp
            | PluginStep::Unfinished => Ok(()),
            PluginStep::Reinstall => {
                self.marketplace_update(observer)?;
                self.plugin_uninstall(observer)?;
                self.plugin_install(observer)
            }
            PluginStep::Update { git_ref } => {
                if let Some((repo, target)) = self.repin_target(m, git_ref.as_deref())? {
                    return self.repin(repo, target, observer);
                }
                self.marketplace_update(observer)?;
                self.run(&["plugin", "update", &self.plugin_id()], observer)?;
                Ok(())
            }
        }
    }

    fn remove(&self, observer: &dyn InstallObserver) -> Result<(), InstallError> {
        // A half-finished setup has no plugin: `plugin uninstall` would fail on it.
        if self.plugin_entry()?.is_some() {
            self.plugin_uninstall(observer)?;
        }
        self.marketplace_remove(observer)
    }
}
