//! Linux (WSL2) platform adapter: procfs, signals, sessions, locks.

pub mod identity;
pub mod install;
pub mod lock;
pub mod ports;
mod procfs;
pub mod resources;
pub mod session;
pub mod signal;
pub mod spawn;
pub mod terminal;
