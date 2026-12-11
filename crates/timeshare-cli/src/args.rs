//! The command line.

use clap::builder::Styles;
use clap::builder::styling::{AnsiColor, Effects};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::collections::BTreeMap;
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::usecases::take::Take;
use timeshare_app::usecases::update::UpdateOptions;
use timeshare_domain::env_file::parse_env_arg;
use timeshare_domain::ids::{InstanceId, ServiceName, VariantName};
use timeshare_domain::install::UpdateScope;
use timeshare_domain::resolution::Mode;
use timeshare_domain::start_order::parse_start_order_arg;
use timeshare_domain::telemetry::Since;

/// The log lines `logs` prints when the caller gives no number.
pub(crate) const DEFAULT_LOG_LINES: usize = 100;

/// The colors of `--help` on a terminal: green bold headings, cyan commands and flags. Clap
/// writes no color to a pipe, a file or a terminal under `NO_COLOR`.
const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Cyan.on_default())
    .placeholder(AnsiColor::Cyan.on_default().effects(Effects::DIMMED));

/// Share dev processes between Claude Code sessions.
#[derive(Debug, Parser)]
#[command(name = "timeshare", version, styles = STYLES)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

/// Flags every command takes.
#[derive(Debug, Args)]
pub(crate) struct Global {
    /// Print the JSON envelope instead of text.
    #[arg(long, global = true)]
    pub json: bool,
    /// Act as this session id.
    #[arg(long, global = true, value_name = "ID")]
    pub session: Option<String>,
    /// The label other sessions see for this caller.
    #[arg(long = "as", global = true, value_name = "LABEL")]
    pub label: Option<String>,
}

impl Global {
    /// What the CLI knows about its caller.
    pub(crate) fn hint(&self) -> CallerHint {
        CallerHint {
            explicit_session: self.session.clone(),
            hook_session: None,
            label: self.label.clone(),
        }
    }
}

/// Every subcommand, in the two stages that `run` dispatches.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    #[command(flatten)]
    User(UserCommand),
    #[command(flatten)]
    Edge(EdgeCommand),
}

/// The subcommands that run before the composition root exists.
#[derive(Debug, Subcommand)]
pub(crate) enum EdgeCommand {
    /// The entry point of every Claude Code hook: one JSON object on stdin.
    #[command(name = "__hook", hide = true)]
    Hook {
        /// Use this event name instead of `hook_event_name` (for tests).
        #[arg(long, hide = true)]
        event: Option<String>,
    },
    /// Run the stdio MCP server (started by Claude Code).
    // The display order of `doctor` (clap counts the global flags too): on a tie clap
    // sorts by name, so `mcp` stays between `doctor` and `events` in `--help`.
    #[command(display_order = 14)]
    Mcp,
}

/// The subcommands that run with the composed dependencies.
#[derive(Debug, Subcommand)]
pub(crate) enum UserCommand {
    /// Join or start services (every enabled service when none is named).
    Up(UpArgs),
    /// Restart a service you hold, in place, on the same port.
    Restart {
        service: String,
        #[command(flatten)]
        take: TakeArgs,
        #[command(flatten)]
        variant: VariantArg,
    },
    /// Start or stop your profile's services as a human holder (your terminal only;
    /// agents use `up` and `leave`).
    Dev(DevArgs),
    /// Run the supervisor of one instance (started by `up`).
    #[command(name = "__supervise", hide = true)]
    Supervise {
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// List the instances of this project.
    Ls {
        /// Only instances this session holds.
        #[arg(long)]
        mine: bool,
        /// Instances of every project.
        #[arg(long)]
        all_projects: bool,
        /// Print the `SessionStart` context block (or nothing).
        #[arg(long)]
        context: bool,
    },
    /// Leave services (this session no longer holds them).
    #[command(mut_arg(
        "variant",
        |a| a.help("Leave only the instances in this variant (see `up --variant`). Without it, \
leave the default instance and every variant instance of the service")
    ))]
    Leave {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        services: Vec<String>,
        /// Leave every instance this session holds, in every project.
        #[arg(long, conflicts_with = "variant")]
        all: bool,
        /// Stop at once each instance this call leaves and nobody else holds, so that its
        /// port is free. An instance that another session holds keeps running.
        #[arg(long)]
        now: bool,
        #[command(flatten)]
        variant: VariantArg,
    },
    /// Keep this session live while it is idle, for a while.
    Hold {
        /// How long, at most 60 minutes (e.g. `30m`).
        #[arg(long = "for", value_name = "DURATION", value_parser = humantime::parse_duration)]
        duration: Duration,
    },
    /// Set or clear this session's note on the services it holds.
    #[command(mut_arg(
        "variant",
        |a| a.help("Note only the instance in this variant (see `up --variant`). Without it, \
note every instance of the service that you hold")
    ))]
    Note {
        /// Service names first, then the note text as the last argument
        /// (`note web api "fixing login"`). A single argument is the note text for every
        /// claim of this session in this project. With `--clear`, every argument is a service.
        #[arg(value_name = "SERVICE|TEXT", required_unless_present = "clear")]
        words: Vec<String>,
        /// Clear the note instead of setting one.
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        variant: VariantArg,
    },
    /// Print the log of a service.
    Logs {
        service: String,
        /// How many lines.
        #[arg(short = 'n', default_value_t = DEFAULT_LOG_LINES)]
        lines: usize,
        /// Keep printing new output until Ctrl+C.
        #[arg(short = 'f', long)]
        follow: bool,
        /// Keep ANSI escape sequences.
        #[arg(long)]
        raw: bool,
        #[command(flatten)]
        variant: VariantArg,
    },
    /// Leave a service and stop it when no live holder is left; or stop the lingering
    /// (`--linger`) or all (`--every`) instances of this project.
    Stop {
        #[arg(required_unless_present_any = ["linger", "every"])]
        service: Option<String>,
        /// Stop it now, even with other holders.
        #[arg(long)]
        force: bool,
        /// Stop every instance in this project that no live holder uses (humans only).
        #[arg(long, group = "bulk", conflicts_with_all = ["service", "force", "variant"])]
        linger: bool,
        /// Stop every instance in this project, held or not; asks first (humans only).
        #[arg(long, group = "bulk", conflicts_with_all = ["service", "force", "variant"])]
        every: bool,
        /// Only instances a human started.
        #[arg(long, requires = "bulk")]
        owned: bool,
        /// Do not ask.
        #[arg(short = 'y', long, requires = "every", conflicts_with_all = ["linger", "service"])]
        yes: bool,
        #[command(flatten)]
        variant: VariantArg,
    },
    /// Release dead sessions, reap dead supervisors and delete old files.
    Sweep {
        /// Print nothing on success.
        #[arg(long)]
        quiet: bool,
    },
    /// Show what timeshare sees: identity, state dir, config, ports.
    Doctor,
    /// Events on the instances this session holds.
    Events {
        /// Only events not shown before (moves the cursor).
        #[arg(long)]
        unseen: bool,
        /// Print the hook context text (or nothing).
        #[arg(long)]
        context: bool,
    },
    /// Connect timeshare to a harness: install the plugin (asks first unless `--yes`).
    Setup(SetupArgs),
    /// Replace the binary and the plugin from the install source (asks first unless `--yes`).
    Update(UpdateArgs),
    /// Print local usage and savings telemetry (stays on this machine).
    Report {
        /// Only this far back: 30d, 2w, 3m, 1y or YYYY-MM-DD (default: everything).
        #[arg(long, value_parser = parse_since)]
        since: Option<Since>,
        /// Only the project with this name.
        #[arg(long)]
        project: Option<String>,
    },
    /// Write a commented timeshare.toml template in this directory.
    Init,
    /// Print the JSON schema of timeshare.toml.
    Schema,
    /// Run the starter of one dev run (started by `dev up`). Last, so that the visible
    /// commands keep their `--help` order (see `EdgeCommand::Mcp`).
    #[command(name = "__dev-up", hide = true)]
    DevRun {
        #[arg(allow_hyphen_values = true)]
        project: String,
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// Watch this project's processes, sessions and logs in a fullscreen viewer (humans
    /// only; needs a terminal).
    View,
}

/// The harnesses `setup` knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum HarnessArg {
    /// Claude Code.
    Cc,
}

impl HarnessArg {
    /// The name the harness registry knows.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Cc => "cc",
        }
    }
}

impl UserCommand {
    /// The subcommand name as typed.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Up(_) => "up",
            Self::Restart { .. } => "restart",
            Self::Dev(_) => "dev",
            Self::Supervise { .. } => "__supervise",
            Self::DevRun { .. } => "__dev-up",
            Self::Ls { .. } => "ls",
            Self::Leave { .. } => "leave",
            Self::Hold { .. } => "hold",
            Self::Note { .. } => "note",
            Self::Logs { .. } => "logs",
            Self::Stop { .. } => "stop",
            Self::Sweep { .. } => "sweep",
            Self::Doctor => "doctor",
            Self::Events { .. } => "events",
            Self::Report { .. } => "report",
            Self::Setup(_) => "setup",
            Self::Update(_) => "update",
            Self::Init => "init",
            Self::Schema => "schema",
            Self::View => "view",
        }
    }
}

/// `up` flags.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one bool for each `up` flag; clap rejects the combinations that conflict"
)]
pub(crate) struct UpArgs {
    pub services: Vec<String>,
    /// Join a matching instance, else start one here (the default).
    #[arg(long, conflicts_with_all = ["shared", "here"])]
    pub auto: bool,
    /// Join a running instance even when it differs from this checkout.
    #[arg(long, conflicts_with = "here")]
    pub shared: bool,
    /// Use or start the instance of this checkout.
    #[arg(long)]
    pub here: bool,
    /// Join running dependencies even when they differ from this checkout.
    #[arg(long)]
    pub shared_deps: bool,
    #[command(flatten)]
    pub take: TakeArgs,
    /// Your note on the services, shown to other holders.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,
    /// Start or join the services in this variant of timeshare.toml: a separate instance
    /// with other env (for example a test database). It never joins the default instance.
    #[arg(long, value_name = "NAME")]
    pub variant: Option<String>,
    /// Env for the services you name, in a variant (needs --variant; repeatable; a later
    /// KEY wins). A NAME that timeshare.toml does not have makes an ad hoc variant. The
    /// pairs are stored in the timeshare state directory, in clear text: not for secrets.
    /// Another call for the same service and variant must give the same pairs, or none.
    #[arg(long, value_name = "KEY=VALUE")]
    pub env: Vec<String>,
    /// Start order of a service of this run: SERVICE=N (repeatable; a later value for the
    /// same service wins). A service with an N waits for a service of the checkout
    /// with another N that still starts. A service with no N never waits and is never waited
    /// for. It replaces `start_order` of timeshare.toml for this call.
    #[arg(long, value_name = "SERVICE=N", value_parser = start_order_value)]
    pub start_order: Vec<String>,
    /// Run only the services you name: their dependencies are not started or waited for,
    /// and a missing dependency gets a null address. Needs a service name.
    #[arg(long, conflicts_with = "shared_deps")]
    pub no_deps: bool,
}

/// The value parser of `--start-order`: a malformed value is a clap error that names the flag.
fn start_order_value(text: &str) -> Result<String, String> {
    parse_start_order_arg(text).map(|_| text.to_owned())
}

impl UpArgs {
    /// The orders of the `--start-order` flags; a later value for a service wins.
    pub(crate) fn start_order(&self) -> Result<BTreeMap<ServiceName, u16>, AppError> {
        self.start_order
            .iter()
            .map(|arg| parse_start_order_arg(arg).map_err(AppError::Usage))
            .collect()
    }

    /// The variant the flag names. A name that cannot be a variant name is a usage error.
    pub(crate) fn variant(&self) -> Result<Option<VariantName>, AppError> {
        Ok(self
            .variant
            .as_deref()
            .map(VariantName::parse)
            .transpose()?)
    }

    /// The pairs of the `--env` flags. A flag that is not `KEY=VALUE` is a usage error that
    /// does not repeat the flag, because its value may be a secret.
    pub(crate) fn env(&self) -> Result<BTreeMap<String, String>, AppError> {
        self.env
            .iter()
            .map(|arg| parse_env_arg(arg).map_err(|e| AppError::Usage(e.to_string())))
            .collect()
    }

    /// The resolution mode the flags ask for.
    pub(crate) const fn mode(&self) -> Mode {
        match (self.auto, self.shared, self.here) {
            (false, true, _) => Mode::Shared,
            (false, false, true) => Mode::Here,
            (true, _, _) | (false, false, false) => Mode::Auto,
        }
    }
}

/// `setup` flags.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one bool for each `setup` flag; clap rejects `--remove` with `--status`"
)]
pub(crate) struct SetupArgs {
    pub harness: HarnessArg,
    /// Do not ask before changing the harness.
    #[arg(long)]
    pub yes: bool,
    /// Replace a plugin that is installed from another source.
    #[arg(long)]
    pub force: bool,
    /// Uninstall the plugin and remove its marketplace.
    #[arg(long, conflicts_with = "status")]
    pub remove: bool,
    /// Show the plugin state only.
    #[arg(long)]
    pub status: bool,
}

/// What `setup` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupMode {
    Status,
    Remove,
    Install { force: bool },
}

impl SetupArgs {
    /// What the flags ask for.
    pub(crate) const fn mode(&self) -> SetupMode {
        match (self.status, self.remove) {
            (true, _) => SetupMode::Status,
            (false, true) => SetupMode::Remove,
            (false, false) => SetupMode::Install { force: self.force },
        }
    }
}

/// `update` flags.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one bool for each `update` flag; clap rejects `--binary-only` with `--plugin-only`"
)]
pub(crate) struct UpdateArgs {
    /// Show what would change and change nothing.
    #[arg(long)]
    pub check: bool,
    /// Update the binary only.
    #[arg(long, conflicts_with = "plugin_only")]
    pub binary_only: bool,
    /// Update the plugin only.
    #[arg(long)]
    pub plugin_only: bool,
    /// Install again what a local checkout install has already.
    #[arg(long)]
    pub force: bool,
    /// Do not ask before changing anything.
    #[arg(long)]
    pub yes: bool,
}

impl UpdateArgs {
    /// What the flags ask for.
    pub(crate) const fn options(&self) -> UpdateOptions {
        UpdateOptions {
            scope: self.scope(),
            force: self.force,
        }
    }

    /// The parts the flags ask to update.
    const fn scope(&self) -> UpdateScope {
        match (self.binary_only, self.plugin_only) {
            (true, _) => UpdateScope::BinaryOnly,
            (false, true) => UpdateScope::PluginOnly,
            (false, false) => UpdateScope::All,
        }
    }
}

/// `dev up [profile]` and `dev down [profile | --all]`.
#[derive(Debug, Args)]
#[command(arg_required_else_help = true)]
pub(crate) struct DevArgs {
    #[command(subcommand)]
    pub action: DevAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum DevAction {
    /// Start or join the services of a profile, and wait until they are ready.
    Up {
        /// The profile (`default` when omitted).
        profile: Option<String>,
    },
    /// End your human claims; services that nobody else holds stop at once.
    Down {
        /// The profile (`default` when omitted).
        #[arg(conflicts_with = "all")]
        profile: Option<String>,
        /// Every human claim of yours in this project.
        #[arg(long)]
        all: bool,
    },
}

/// The `--variant` flag of the commands that pick an instance by its service.
#[derive(Debug, Args)]
pub(crate) struct VariantArg {
    /// Act on the instance of the service in this variant (see `up --variant`). Without it,
    /// the instance you hold, else this checkout's default instance.
    #[arg(long, value_name = "NAME")]
    pub variant: Option<String>,
}

impl VariantArg {
    /// The variant the flag names. A name that cannot be a variant name is a usage error.
    pub(crate) fn name(&self) -> Result<Option<VariantName>, AppError> {
        Ok(self
            .variant
            .as_deref()
            .map(VariantName::parse)
            .transpose()?)
    }
}

/// Capability takes, shared by `up` and `restart`.
#[derive(Debug, Args)]
pub(crate) struct TakeArgs {
    /// Take this capability (repeatable; `all` takes every one the service lists).
    #[arg(long = "take", value_name = "CAP")]
    pub take: Vec<String>,
    /// Take it from this instance.
    #[arg(long, value_name = "INSTANCE")]
    pub from: Option<String>,
    /// Go ahead although others hold the instance (a take from it, or a restart of an
    /// instance you do not hold).
    #[arg(long)]
    pub force: bool,
}

impl TakeArgs {
    /// The take that the flags ask for. A `--from` that cannot be an instance id is a
    /// usage error.
    pub(crate) fn take(&self) -> Result<Take, AppError> {
        let from = self.from.as_deref().map(InstanceId::parse).transpose()?;
        Ok(Take::parse(&self.take, from, self.force))
    }
}

fn parse_since(text: &str) -> Result<Since, String> {
    Since::parse(text)
        .ok_or_else(|| format!("bad --since value {text:?}: use 30d, 2w, 3m, 1y or YYYY-MM-DD"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use timeshare_app::testing::{TestResult, expect_err};

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_lists_mcp_between_doctor_and_events() {
        let help = Cli::command().render_help().to_string();
        let names: Vec<&str> = help
            .lines()
            .filter_map(|l| l.strip_prefix("  ")?.split(' ').next())
            .collect();
        assert!(names.windows(3).any(|w| w == ["doctor", "mcp", "events"]));
        assert!(!help.contains("__hook") && !help.contains("__supervise"));
        assert!(!help.contains("__dev-up"));
    }

    #[test]
    fn the_ids_of_the_hidden_commands_may_start_with_a_hyphen() -> TestResult {
        let cli = Cli::parse_from(["timeshare", "__dev-up", "-demo-0123abcd", "-run-1"]);
        let Command::User(UserCommand::DevRun { project, id }) = cli.command else {
            return Err("not the dev run starter".into());
        };
        assert_eq!(
            (project.as_str(), id.as_str()),
            ("-demo-0123abcd", "-run-1")
        );
        let cli = Cli::parse_from(["timeshare", "__supervise", "-demo.web.0123abcd.0"]);
        let Command::User(UserCommand::Supervise { id }) = cli.command else {
            return Err("not the supervisor".into());
        };
        assert_eq!(id, "-demo.web.0123abcd.0");
        Ok(())
    }

    #[test]
    fn dev_run_takes_a_project_and_an_id() -> TestResult {
        let cli = Cli::parse_from(["timeshare", "__dev-up", "demo-0123abcd", "run-1"]);
        let Command::User(command) = cli.command else {
            return Err("not a user command".into());
        };
        assert_eq!(command.name(), "__dev-up");
        let UserCommand::DevRun { project, id } = command else {
            return Err("not the dev run starter".into());
        };
        assert_eq!((project.as_str(), id.as_str()), ("demo-0123abcd", "run-1"));
        assert!(Cli::try_parse_from(["timeshare", "__dev-up", "demo-0123abcd"]).is_err());
        Ok(())
    }

    #[test]
    fn global_flags_become_hint() {
        let cli = Cli::parse_from(["timeshare", "ls", "--session", "s1", "--as", "alice"]);
        assert_eq!(
            cli.global.hint(),
            CallerHint {
                explicit_session: Some("s1".into()),
                hook_session: None,
                label: Some("alice".into()),
            }
        );
    }

    #[test]
    fn note_splits_into_services_and_text() -> TestResult {
        let cli = Cli::parse_from(["timeshare", "note", "web", "api", "on it"]);
        let Command::User(UserCommand::Note { words, clear, .. }) = cli.command else {
            return Err("not note".into());
        };
        assert_eq!(words, ["web", "api", "on it"]);
        assert!(!clear);
        assert!(Cli::try_parse_from(["timeshare", "note"]).is_err());
        assert!(Cli::try_parse_from(["timeshare", "note", "--clear"]).is_ok());
        assert!(Cli::try_parse_from(["timeshare", "leave"]).is_err());
        Ok(())
    }

    #[test]
    fn dev_takes_up_or_down() {
        let dev = |argv: &[&str]| {
            let full: Vec<&str> = ["timeshare", "dev"].iter().chain(argv).copied().collect();
            match Cli::try_parse_from(full).map(|c| c.command) {
                Ok(Command::User(UserCommand::Dev(args))) => Some(args.action),
                _ => None,
            }
        };
        assert!(dev(&[]).is_none());
        assert!(dev(&["front"]).is_none());
        assert!(matches!(
            dev(&["up"]),
            Some(DevAction::Up { profile: None })
        ));
        assert!(matches!(
            dev(&["up", "front"]),
            Some(DevAction::Up { profile: Some(p) }) if p == "front"
        ));
        assert!(dev(&["up", "front", "back"]).is_none());
        assert!(matches!(
            dev(&["down"]),
            Some(DevAction::Down {
                profile: None,
                all: false
            })
        ));
        assert!(matches!(
            dev(&["down", "front"]),
            Some(DevAction::Down { profile: Some(p), all: false }) if p == "front"
        ));
        assert!(matches!(
            dev(&["down", "--all"]),
            Some(DevAction::Down {
                profile: None,
                all: true
            })
        ));
        assert!(dev(&["down", "front", "--all"]).is_none());
    }

    #[test]
    fn dev_alone_asks_for_its_help() {
        let err = Cli::try_parse_from(["timeshare", "dev"]).err();
        assert_eq!(
            err.map(|e| e.kind()),
            Some(clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand)
        );
    }

    #[test]
    fn up_modes_exclude_each_other_and_take_repeats() -> TestResult {
        for pair in [
            ["--auto", "--shared"],
            ["--shared", "--here"],
            ["--auto", "--here"],
        ] {
            let argv = ["timeshare", "up", "api", pair[0], pair[1]];
            assert!(Cli::try_parse_from(argv).is_err(), "{pair:?}");
        }
        let cli = Cli::parse_from([
            "timeshare",
            "up",
            "api",
            "web",
            "--take",
            "pay",
            "--take",
            "all",
            "--note",
            "hi",
        ]);
        let Command::User(UserCommand::Up(up)) = cli.command else {
            return Err("not up".into());
        };
        assert_eq!(up.services, ["api", "web"]);
        assert_eq!(up.take.take, ["pay", "all"]);
        assert_eq!(up.note.as_deref(), Some("hi"));
        assert!(Cli::try_parse_from(["timeshare", "up", "--new"]).is_err());
        assert!(Cli::try_parse_from(["timeshare", "restart"]).is_err());
        Ok(())
    }

    #[test]
    fn the_commands_that_pick_an_instance_take_a_variant() -> TestResult {
        let variant_of = |argv: &[&str]| -> TestResult<Option<VariantName>> {
            let full: Vec<&str> = ["timeshare"].iter().chain(argv).copied().collect();
            match Cli::try_parse_from(full)?.command {
                Command::User(
                    UserCommand::Restart { variant, .. }
                    | UserCommand::Leave { variant, .. }
                    | UserCommand::Note { variant, .. }
                    | UserCommand::Logs { variant, .. }
                    | UserCommand::Stop { variant, .. },
                ) => Ok(variant.name()?),
                Command::User(_) | Command::Edge(_) => Err("not a command with a variant".into()),
            }
        };
        let testdb = Some(VariantName("testdb".into()));
        for argv in [
            &["restart", "web", "--variant", "testdb"][..],
            &["leave", "web", "--variant", "testdb"],
            &["note", "web", "--variant", "testdb", "text"],
            &["note", "web", "--clear", "--variant", "testdb"],
            &["logs", "web", "--variant", "testdb"],
            &["stop", "web", "--variant", "testdb"],
        ] {
            assert_eq!(variant_of(argv)?, testdb, "{argv:?}");
        }
        assert_eq!(variant_of(&["stop", "web"])?, None);
        let bad = expect_err(variant_of(&["logs", "web", "--variant", "a/b"]))?;
        assert!(format!("{bad:?}").contains("variant name"), "{bad:?}");
        // The bulk commands and `leave --all` never take a variant.
        for argv in [
            &["stop", "--linger", "--variant", "testdb"][..],
            &["stop", "--every", "--variant", "testdb"],
            &["leave", "--all", "--variant", "testdb"],
            &["leave", "--variant", "testdb"],
        ] {
            assert!(
                Cli::try_parse_from(["timeshare"].iter().chain(argv)).is_err(),
                "{argv:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn up_takes_a_variant_name_that_is_checked_as_a_name() -> TestResult {
        let up = |argv: &[&str]| -> TestResult<UpArgs> {
            let full: Vec<&str> = ["timeshare", "up"].iter().chain(argv).copied().collect();
            match Cli::try_parse_from(full)?.command {
                Command::User(UserCommand::Up(up)) => Ok(up),
                Command::User(_) | Command::Edge(_) => Err("not up".into()),
            }
        };
        assert_eq!(up(&["web"])?.variant()?, None);
        assert_eq!(
            up(&["web", "--variant", "testdb"])?.variant()?,
            Some(VariantName("testdb".into()))
        );
        let bad = expect_err(up(&["web", "--variant", "a/b"])?.variant())?;
        assert!(matches!(bad, AppError::Usage(_)), "{bad:?}");
        assert_eq!(bad.exit_code(), 2);
        assert!(Cli::try_parse_from(["timeshare", "up", "web", "--variant"]).is_err());
        Ok(())
    }

    #[test]
    fn up_takes_env_pairs_that_divide_at_the_first_equals() -> TestResult {
        let up = |argv: &[&str]| -> TestResult<UpArgs> {
            let full: Vec<&str> = ["timeshare", "up"].iter().chain(argv).copied().collect();
            match Cli::try_parse_from(full)?.command {
                Command::User(UserCommand::Up(up)) => Ok(up),
                Command::User(_) | Command::Edge(_) => Err("not up".into()),
            }
        };
        assert_eq!(up(&["web"])?.env()?, BTreeMap::new());
        let pairs = up(&[
            "web",
            "--variant",
            "v",
            "--env",
            "A=1",
            "--env",
            "Conn=Server=db",
            "--env",
            "E=",
            "--env",
            "A=2",
        ])?
        .env()?;
        assert_eq!(
            pairs,
            BTreeMap::from([
                ("A".to_owned(), "2".to_owned()),
                ("Conn".to_owned(), "Server=db".to_owned()),
                ("E".to_owned(), String::new()),
            ]),
            "a later key wins"
        );
        for bad in ["NOEQUALS", "1A=x", "=x", "A B=x"] {
            let err = expect_err(up(&["web", "--env", bad])?.env())?;
            assert!(matches!(err, AppError::Usage(_)), "{bad}: {err:?}");
            assert_eq!(err.exit_code(), 2);
            assert!(!err.to_string().contains(bad), "{err}");
        }
        let secret = expect_err(up(&["web", "--env", "NOEQUALS-s3cret"])?.env())?;
        assert!(!secret.to_string().contains("s3cret"), "{secret}");
        Ok(())
    }

    #[test]
    fn up_takes_start_order_values_and_no_deps() -> TestResult {
        let parse = |argv: &[&str]| {
            let full: Vec<&str> = ["timeshare", "up"].iter().chain(argv).copied().collect();
            Cli::try_parse_from(full)
        };
        let up = |argv: &[&str]| -> TestResult<UpArgs> {
            match parse(argv)?.command {
                Command::User(UserCommand::Up(up)) => Ok(up),
                Command::User(_) | Command::Edge(_) => Err("not up".into()),
            }
        };
        assert_eq!(up(&["web"])?.start_order()?, BTreeMap::new());
        let given = up(&[
            "--start-order",
            "web=0",
            "--start-order",
            "api=3",
            "--start-order",
            "web=7",
        ])?;
        assert_eq!(
            given.start_order()?,
            BTreeMap::from([
                (ServiceName("web".into()), 7),
                (ServiceName("api".into()), 3)
            ]),
            "a later value for the same service wins"
        );
        for bad in ["web", "web=", "web=-1", "web=65536", "=1", "web=1=2"] {
            let err = expect_err(parse(&["--start-order", bad]))?;
            assert_eq!(err.exit_code(), 2, "{bad}");
            assert!(err.to_string().contains("--start-order"), "{bad}: {err}");
        }
        assert!(!up(&["web"])?.no_deps);
        assert!(up(&["web", "--no-deps"])?.no_deps);
        let both = expect_err(parse(&["web", "--no-deps", "--shared-deps"]))?;
        assert_eq!(both.kind(), clap::error::ErrorKind::ArgumentConflict);
        Ok(())
    }
}
