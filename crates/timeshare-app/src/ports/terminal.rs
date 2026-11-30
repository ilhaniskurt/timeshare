use std::io;
use std::path::Path;
use std::time::Duration;

/// A key press read in cbreak mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Digit(u8),
    Char(char),
    /// Only from terminals where ISIG is off. The Linux adapter keeps ISIG, so Ctrl+C
    /// raises SIGINT there and is never read as a key.
    CtrlC,
    Other,
}

/// The interactive terminal used by `dev`.
pub trait Terminal: Send + Sync {
    fn enter_cbreak(&self) -> io::Result<()>;
    fn leave_cbreak(&self) -> io::Result<()>;
    /// `Ok(None)` when no key arrives within `timeout`.
    fn read_key(&self, timeout: Duration) -> io::Result<Option<Key>>;
    fn write(&self, bytes: &[u8]) -> io::Result<()>;
    fn run_pager(&self, path: &Path) -> io::Result<()>;
}
