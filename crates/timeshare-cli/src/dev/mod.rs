//! `timeshare dev`: the developer's inline viewer. CLI only; never offered through MCP.
//!
//! Every byte the viewer prints goes through `Terminal::write`, so its output cannot be
//! reordered against a second, buffered stdout path.
#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod render;
mod viewer;

pub use viewer::Viewer;
