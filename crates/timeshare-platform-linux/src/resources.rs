//! Memory and CPU use of a process group, read from `/proc`.

use crate::procfs;
use nix::unistd::{SysconfVar, sysconf};
use timeshare_app::ports::telemetry::{ResourceProbe, Usage};

/// Sums resident memory and CPU time over the processes of one group, in a single pass
/// over `/proc`.
#[derive(Clone, Copy, Debug)]
pub struct LinuxResourceProbe {
    page_size: u64,
    clock_ticks: u64,
}

impl LinuxResourceProbe {
    /// Reads the page size and the clock tick rate once.
    pub fn new() -> Self {
        let get = |v, fallback| {
            sysconf(v)
                .ok()
                .flatten()
                .and_then(|n| u64::try_from(n).ok())
                .filter(|&n| n > 0)
                .unwrap_or(fallback)
        };
        Self {
            page_size: get(SysconfVar::PAGE_SIZE, 4096),
            clock_ticks: get(SysconfVar::CLK_TCK, 100),
        }
    }
}

impl Default for LinuxResourceProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceProbe for LinuxResourceProbe {
    /// A zombie counts for its CPU time but holds no memory. `None` when no process has
    /// `pgid` as its group.
    fn sample_group(&self, pgid: u32) -> Option<Usage> {
        let pids = procfs::pids().ok()?;
        let mut found = false;
        let mut pages = 0u64;
        let mut ticks = 0u64;
        for stat in pids.into_iter().filter_map(|p| procfs::read_stat(p).ok()) {
            if stat.pgid != pgid {
                continue;
            }
            found = true;
            pages += stat.rss;
            ticks += cpu_ticks(&stat);
        }
        found.then(|| Usage {
            rss_bytes: pages * self.page_size,
            cpu_ms: ticks_to_ms(ticks, self.clock_ticks),
        })
    }
}

/// The CPU time of a process and of its children it has waited for.
fn cpu_ticks(stat: &procfs::Stat) -> u64 {
    stat.utime + stat.stime + stat.cutime + stat.cstime
}

fn ticks_to_ms(ticks: u64, clock_ticks: u64) -> u64 {
    ticks * 1000 / clock_ticks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_counts_waited_for_children() {
        let stat = procfs::Stat {
            state: 'S',
            ppid: 1,
            pgid: 9,
            start_ticks: 1,
            utime: 1,
            stime: 2,
            cutime: 4,
            cstime: 8,
            rss: 0,
        };
        assert_eq!(cpu_ticks(&stat), 15);
    }

    #[test]
    fn ticks_become_milliseconds() {
        assert_eq!(ticks_to_ms(0, 100), 0);
        assert_eq!(ticks_to_ms(18, 100), 180);
        assert_eq!(ticks_to_ms(3, 250), 12);
    }
}
