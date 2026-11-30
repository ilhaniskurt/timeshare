use serde::{Deserialize, Serialize};

/// A process pinned by pid, start time and boot, so a reused pid is never mistaken for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_ticks: u64,
    pub boot_id: String,
}

/// What a probe found when it looked for a recorded process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProbeResult {
    Same,
    Gone,
    Different,
    Unreadable,
}

impl ProcessIdentity {
    /// Compares a recorded identity with the one now observed.
    /// A different pid is `Different`; another boot is `Gone`; another start time is `Different`.
    /// Never returns `Unreadable`; only platform probes produce that.
    pub fn compare(recorded: &Self, observed: &Self) -> ProbeResult {
        if recorded.pid != observed.pid {
            ProbeResult::Different
        } else if recorded.boot_id != observed.boot_id {
            ProbeResult::Gone
        } else if recorded.start_ticks != observed.start_ticks {
            ProbeResult::Different
        } else {
            ProbeResult::Same
        }
    }
}

/// True only when the identity is proven the same process.
pub fn may_signal(result: ProbeResult) -> bool {
    result == ProbeResult::Same
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(pid: u32, start_ticks: u64, boot: &str) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            start_ticks,
            boot_id: boot.into(),
        }
    }

    #[test]
    fn identity_from_other_boot_is_gone() {
        let recorded = identity(42, 100, "boot-a");
        assert_eq!(
            ProcessIdentity::compare(&recorded, &identity(42, 100, "boot-b")),
            ProbeResult::Gone
        );
    }

    #[test]
    fn same_boot_other_start_ticks_is_different() {
        let recorded = identity(42, 100, "boot-a");
        assert_eq!(
            ProcessIdentity::compare(&recorded, &identity(42, 101, "boot-a")),
            ProbeResult::Different
        );
    }

    #[test]
    fn compare_with_different_pid_is_different() {
        let recorded = identity(42, 100, "boot-a");
        assert_eq!(
            ProcessIdentity::compare(&recorded, &identity(43, 100, "boot-a")),
            ProbeResult::Different
        );
    }

    #[test]
    fn equal_identity_is_same() {
        let recorded = identity(42, 100, "boot-a");
        assert_eq!(
            ProcessIdentity::compare(&recorded, &recorded.clone()),
            ProbeResult::Same
        );
    }

    #[test]
    fn only_same_identity_may_be_signalled() {
        assert!(may_signal(ProbeResult::Same));
        for r in [
            ProbeResult::Gone,
            ProbeResult::Different,
            ProbeResult::Unreadable,
        ] {
            assert!(!may_signal(r));
        }
    }
}
