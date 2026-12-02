//! State store, config and other infrastructure adapters.

mod cargo;
mod clock;
mod config_toml;
mod dev_runs_json;
mod env_files;
mod events_jsonl;
mod files;
mod fingerprint_git;
mod fingerprint_match;
mod fingerprint_select;
mod fingerprint_walk;
mod fsx;
mod git_cli;
mod harness_claude;
mod ids;
mod logs;
mod readiness_http;
mod schema;
mod store_json;
mod telemetry_json;
mod tool;
mod tree;
mod user_config;

pub use cargo::{CargoGitUpdater, CargoPathUpdater, CargoProbe, CratesIoUpdater};
pub use clock::SystemClock;
pub use config_toml::{CONFIG_FILE, TomlConfigLoader};
pub use dev_runs_json::JsonDevRunStore;
pub use env_files::StdEnvFiles;
pub use events_jsonl::JsonlEventLog;
pub use files::StdFiles;
pub use fingerprint_git::GitFingerprinter;
pub use fingerprint_select::SelectingFingerprinter;
pub use fingerprint_walk::WalkFingerprinter;
pub use git_cli::GitCli;
pub use harness_claude::ClaudeCodeHarness;
pub use ids::UuidIds;
pub use logs::FileLogSink;
pub use readiness_http::HttpReadiness;
pub use schema::json_schema;
pub use store_json::{JsonStateStore, SchemaPolicy};
pub use telemetry_json::JsonTelemetryStore;
pub use user_config::{LoadedSettings, UserConfig, load_settings, read_user_config};

/// The state schema version this build reads and writes.
pub const STATE_SCHEMA: u32 = fsx::SCHEMA;
