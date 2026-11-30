//! The fullscreen viewer (`timeshare view`): log history and the escape filter, and the
//! model with its tabs, keys and log pane. The rendering and the terminal edge are added
//! next to them.

pub mod actions;
pub mod ansi;
#[cfg(test)]
mod fixtures;
pub mod history;
pub mod keys;
pub mod log_pane;
pub mod model;
pub mod tabs;
pub mod ui;
