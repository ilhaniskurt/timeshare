//! Helpers shared by the platform integration tests.

use std::process::Child;

/// A child process that is killed and reaped when this drops, whatever the test did.
pub(crate) struct KillOnDrop(pub(crate) Child);

impl Drop for KillOnDrop {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "`Drop` cannot report an error; a kill of a child that already ended fails, and the wait still reaps it"
    )]
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
