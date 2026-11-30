use crate::procfs::{self, Stat, StatError};
use timeshare_app::ports::process::ProcessIdentityProbe;
use timeshare_domain::process::{ProbeResult, ProcessIdentity};

/// Identifies processes by pid, `/proc/<pid>/stat` start ticks and the kernel boot id.
#[derive(Clone, Debug)]
pub struct LinuxIdentityProbe {
    /// Read once at construction. `None` makes every probe `Unreadable`.
    boot_id: Option<String>,
}

impl LinuxIdentityProbe {
    /// Reads the boot id from `/proc/sys/kernel/random/boot_id`.
    pub fn new() -> Self {
        Self {
            boot_id: procfs::read_boot_id(),
        }
    }

    /// Probes `id` and returns the stat it compared against, so callers can check more
    /// fields from the same read.
    pub(crate) fn probe_stat(&self, id: &ProcessIdentity) -> (ProbeResult, Option<Stat>) {
        let Some(boot_id) = &self.boot_id else {
            return (ProbeResult::Unreadable, None);
        };
        let stat = match procfs::read_stat(id.pid) {
            Ok(s) => s,
            Err(StatError::Missing) => return (ProbeResult::Gone, None),
            Err(StatError::Unreadable) => return (ProbeResult::Unreadable, None),
        };
        if stat.is_dead() {
            return (ProbeResult::Gone, None);
        }
        let observed = ProcessIdentity {
            pid: id.pid,
            start_ticks: stat.start_ticks,
            boot_id: boot_id.clone(),
        };
        (ProcessIdentity::compare(id, &observed), Some(stat))
    }
}

impl Default for LinuxIdentityProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessIdentityProbe for LinuxIdentityProbe {
    fn probe(&self, id: &ProcessIdentity) -> ProbeResult {
        self.probe_stat(id).0
    }

    /// `None` when the process is missing, unreadable, a zombie or dead.
    fn current(&self, pid: u32) -> Option<ProcessIdentity> {
        let boot_id = self.boot_id.clone()?;
        let stat = procfs::read_stat(pid).ok()?;
        (!stat.is_dead()).then_some(ProcessIdentity {
            pid,
            start_ticks: stat.start_ticks,
            boot_id,
        })
    }
}
