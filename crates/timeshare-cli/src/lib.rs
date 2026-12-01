//! `timeshare`: share dev processes between Claude Code sessions.
//!
//! The binary is a thin `main` over [`run`]. The library exists so that tests can reach
//! the release code.

mod args;
mod commands;
mod compose;
mod hook;
mod mcp;
mod output;
mod project_dir;
pub mod release;
mod signals;
mod supervise;
mod term;
mod view;

use clap::error::ErrorKind;
use clap::{CommandFactory, FromArgMatches};
use std::process::ExitCode;
use timeshare_app::error::AppError;
use timeshare_domain::install::{BuildInfo, BuildKind};

/// The version and build identity compiled into this binary.
pub fn build_info() -> BuildInfo {
    let sha = env!("TIMESHARE_BUILD_SHA");
    BuildInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        kind: BuildKind::parse(env!("TIMESHARE_BUILD_KIND")).unwrap_or(BuildKind::Local),
        sha: (!sha.is_empty()).then(|| sha.to_owned()),
        dirty: env!("TIMESHARE_BUILD_DIRTY") == "1",
    }
}

/// The whole command line: parses argv, runs the command and returns its exit code.
pub fn run() -> ExitCode {
    let command = args::Cli::command().version(build_info().version_line());
    let parsed = command
        .try_get_matches()
        .and_then(|m| args::Cli::from_arg_matches(&m));
    let cli = match parsed {
        Ok(cli) => cli,
        // A hook must never fail a Claude Code session, whatever its argv.
        Err(e) if std::env::args_os().nth(1).is_some_and(|a| a == "__hook") => {
            return hook::bad_argv(&e.to_string());
        }
        Err(e) => return usage_error(&e),
    };
    let command = match cli.command {
        args::Command::Edge(args::EdgeCommand::Hook { event }) => return hook::run(event),
        args::Command::Edge(args::EdgeCommand::Mcp) => return mcp::run(),
        args::Command::User(command) => command,
    };
    let deps = compose::deps_for(compose::CallerMode::Cli, Some(&command));
    commands::run(command, &cli.global, deps)
}

/// Help and version print as clap prints them. Other parse errors exit 2: as a `usage`
/// envelope on stdout when `--json` is on the command line, else as clap's text.
fn usage_error(e: &clap::Error) -> ExitCode {
    let wants_json = std::env::args_os().skip(1).any(|a| a == "--json");
    let shown = matches!(
        e.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    if shown || !wants_json {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "clap prints on stdout or stderr; when that stream is closed, the exit code still tells the result"
        )]
        let _ = e.print();
        return ExitCode::from(u8::try_from(e.exit_code()).unwrap_or(2));
    }
    let text = e.to_string();
    let first = text.lines().next().unwrap_or("invalid arguments");
    let message = first.strip_prefix("error: ").unwrap_or(first).to_owned();
    output::emit::<()>(true, &Err(AppError::Usage(message)), |()| String::new()).code
}
