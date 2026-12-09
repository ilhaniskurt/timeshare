//! Pure domain types and rules. No I/O, no workspace dependencies.

pub mod capability;
pub mod capacity;
pub mod claim;
pub mod dev_run;
pub mod env_file;
pub mod event;
pub mod fingerprint;
pub mod guard;
pub mod ids;
pub mod install;
pub mod instance;
pub mod lifetime;
pub mod ports;
pub mod process;
pub mod resolution;
pub mod session;
pub mod shell;
pub mod start_order;
pub mod telemetry;
pub mod template;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod time;
