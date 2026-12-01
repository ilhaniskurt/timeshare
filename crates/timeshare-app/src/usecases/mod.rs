//! Use cases: one module per command.

pub mod activity;
mod caller;
pub mod claims_view;
pub mod dev;
pub mod dev_run;
mod dev_run_observer;
pub mod doctor;
pub mod events;
pub mod guard;
pub mod hold;
pub mod install;
pub mod join_instance;
pub mod launch;
pub mod leave;
pub mod list;
pub mod logs;
pub mod note;
pub mod project_view;
pub mod report;
mod requests;
pub mod restart;
mod scene;
pub mod session_hooks;
pub mod setup;
pub mod stop;
pub mod stop_many;
pub mod supervise;
pub mod sweep;
pub mod take;
pub mod up;
mod up_exec;
pub mod up_observer;
mod up_plan;
pub mod update;

use crate::error::AppError;
use crate::ports::config::ConfigError;

/// The tag that opens every line timeshare writes into hook output and instance logs.
pub const TAG: &str = "[timeshare]";

/// A config error that names no file or key.
pub(crate) fn config_error(message: String) -> AppError {
    AppError::Config(ConfigError::message(message))
}
