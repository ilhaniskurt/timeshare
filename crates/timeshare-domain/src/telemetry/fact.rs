use super::metric;
use super::tally::Tally;
use crate::capacity::CapacityScope;
use crate::guard::GuardShape;
use crate::instance::StopReason;
use crate::session::HolderKind;

const MIB: u64 = 1_048_576;

/// Which front door a command came through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Cli,
    Mcp,
}

/// Why a stale instance was cleaned up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReapKind {
    Dead,
    Orphan,
}

/// Why an instance did not get ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyFailure {
    TimedOut,
    Exited,
}

/// How an `up` ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpOutcome {
    Joined,
    JoinedDespite {
        groups: Vec<String>,
    },
    JoinedLingering,
    StartedCold,
    RestartedCrashed,
    Unresolved {
        groups: Vec<String>,
    },
    RefusedCapacity {
        scope: CapacityScope,
    },
    ForcedHere,
    /// A repeat `up` by a session that already holds the instance.
    AlreadyHolding,
}

/// One thing that happened, before it is folded into a [`Tally`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    Command {
        name: String,
        channel: Channel,
        caller: HolderKind,
        error: Option<String>,
    },
    Resolved {
        caller: HolderKind,
        outcome: UpOutcome,
    },
    Take {
        granted: bool,
    },
    Ready {
        cold_ms: u64,
        cpu_ms: Option<u64>,
    },
    ReadyFailed {
        failure: ReadyFailure,
    },
    Crashed,
    Restarted,
    Stopped {
        reason: StopReason,
        uptime_ms: u64,
        cpu_ms: Option<u64>,
        peak_rss_bytes: Option<u64>,
    },
    Joined {
        saved_cold_ms: Option<u64>,
        saved_cpu_ms: Option<u64>,
    },
    Left {
        held_ms: u64,
        rss_bytes: u64,
    },
    PortReassigned,
    Reaped {
        kind: ReapKind,
    },
    GuardDenied {
        shape: GuardShape,
        /// The denied command ran in a subagent.
        subagent: bool,
    },
    SessionSeen {
        caller: HolderKind,
    },
    /// An agent session called `up` for the first time.
    SessionCalledUp,
    /// A subagent called `up` (MCP tool or `timeshare up` in Bash).
    SubagentUp,
    /// An `up` call that names a variant. Never the name, env keys or env values.
    VariantUp,
}

fn stop_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::LingerEnded => metric::STOP_LINGER_ENDED,
        StopReason::Requested => metric::STOP_REQUESTED,
        StopReason::Evicted => metric::STOP_EVICTED,
        StopReason::CapabilityEvicted => metric::STOP_CAPABILITY_EVICTED,
        StopReason::Forced => metric::STOP_FORCED,
        StopReason::Swept => metric::STOP_SWEPT,
    }
}

fn up_outcome(outcome: &UpOutcome) -> &'static str {
    match outcome {
        UpOutcome::Joined => metric::UP_JOINED,
        UpOutcome::JoinedDespite { .. } => metric::UP_JOINED_DESPITE,
        UpOutcome::JoinedLingering => metric::UP_JOINED_LINGERING,
        UpOutcome::StartedCold => metric::UP_STARTED_COLD,
        UpOutcome::RestartedCrashed => metric::UP_RESTARTED_CRASHED,
        UpOutcome::Unresolved { .. } => metric::UP_UNRESOLVED,
        UpOutcome::RefusedCapacity {
            scope: CapacityScope::Service,
        } => metric::UP_REFUSED_CAPACITY_SERVICE,
        UpOutcome::RefusedCapacity {
            scope: CapacityScope::Global,
        } => metric::UP_REFUSED_CAPACITY_GLOBAL,
        UpOutcome::ForcedHere => metric::UP_FORCED_HERE,
        UpOutcome::AlreadyHolding => metric::UP_ALREADY_HOLDING,
    }
}

fn fold_command(
    t: &mut Tally,
    name: &str,
    channel: Channel,
    caller: HolderKind,
    error: Option<&str>,
) {
    // An MCP call is always an agent's: there is no human MCP counter.
    let prefix = match (channel, caller) {
        (Channel::Cli, HolderKind::Agent) => metric::CMD_AGENT_CLI_PREFIX,
        (Channel::Cli, HolderKind::Human) => metric::CMD_HUMAN_CLI_PREFIX,
        (Channel::Mcp, _) => metric::CMD_AGENT_MCP_PREFIX,
    };
    t.add(&format!("{prefix}{name}"), 1);
    if let Some(code) = error {
        t.add(&format!("{}{code}", metric::ERR_PREFIX), 1);
    }
}

fn fold_guard_denied(t: &mut Tally, shape: GuardShape, subagent: bool) {
    t.add(metric::GUARD_DENIED, 1);
    t.add(
        &format!("{}{}", metric::GUARD_DENIED_SHAPE_PREFIX, shape.name()),
        1,
    );
    if subagent {
        t.add(metric::GUARD_DENIED_SUBAGENT, 1);
    }
}

fn fold_resolved(t: &mut Tally, caller: HolderKind, outcome: &UpOutcome) {
    t.add(up_outcome(outcome), 1);
    t.add(
        match caller {
            HolderKind::Agent => metric::UP_BY_AGENT,
            HolderKind::Human => metric::UP_BY_HUMAN,
        },
        1,
    );
    if let UpOutcome::JoinedDespite { groups } | UpOutcome::Unresolved { groups } = outcome {
        for g in groups {
            t.add(&format!("{}{g}", metric::MISS_GROUP_PREFIX), 1);
        }
    }
}

fn fold_stopped(
    t: &mut Tally,
    reason: StopReason,
    uptime_ms: u64,
    cpu_ms: Option<u64>,
    peak_rss_bytes: Option<u64>,
) {
    t.add(stop_reason(reason), 1);
    t.observe(metric::STOP_UPTIME_MS, uptime_ms);
    if let Some(cpu) = cpu_ms {
        t.add(metric::CPU_TOTAL_MS, cpu);
    }
    if let Some(rss) = peak_rss_bytes {
        t.observe(metric::STOP_PEAK_RSS_MB, rss / MIB);
    }
}

fn fold_joined(t: &mut Tally, saved_cold_ms: Option<u64>, saved_cpu_ms: Option<u64>) {
    t.add(metric::SAVED_JOINS, 1);
    if let Some(ms) = saved_cold_ms {
        t.add(metric::SAVED_WALL_MS, ms);
    }
    if let Some(ms) = saved_cpu_ms {
        t.add(metric::SAVED_CPU_MS, ms);
    }
}

fn fold_ready(t: &mut Tally, cold_ms: u64, cpu_ms: Option<u64>) {
    t.add(metric::READY_COUNT, 1);
    t.observe(metric::READY_COLD_MS, cold_ms);
    if let Some(cpu) = cpu_ms {
        t.observe(metric::READY_CPU_MS, cpu);
    }
}

/// Adds the counters and histograms for `f` to `t`.
pub fn fold(t: &mut Tally, f: &Fact) {
    match f {
        Fact::Command {
            name,
            channel,
            caller,
            error,
        } => fold_command(t, name, *channel, *caller, error.as_deref()),
        Fact::Resolved { caller, outcome } => fold_resolved(t, *caller, outcome),
        Fact::Take { granted } => t.add(
            if *granted {
                metric::TAKE_GRANTED
            } else {
                metric::TAKE_REFUSED
            },
            1,
        ),
        Fact::Ready { cold_ms, cpu_ms } => fold_ready(t, *cold_ms, *cpu_ms),
        Fact::ReadyFailed { failure } => t.add(
            match failure {
                ReadyFailure::TimedOut => metric::READY_FAIL_TIMED_OUT,
                ReadyFailure::Exited => metric::READY_FAIL_EXITED,
            },
            1,
        ),
        Fact::Crashed => t.add(metric::CRASH, 1),
        Fact::Restarted => t.add(metric::RESTART, 1),
        Fact::Stopped {
            reason,
            uptime_ms,
            cpu_ms,
            peak_rss_bytes,
        } => fold_stopped(t, *reason, *uptime_ms, *cpu_ms, *peak_rss_bytes),
        Fact::Joined {
            saved_cold_ms,
            saved_cpu_ms,
        } => fold_joined(t, *saved_cold_ms, *saved_cpu_ms),
        Fact::Left { held_ms, rss_bytes } => {
            t.add(
                metric::SAVED_MEM_MB_S,
                (rss_bytes / MIB).saturating_mul(*held_ms) / 1000,
            );
        }
        Fact::PortReassigned => t.add(metric::PORT_REASSIGNED, 1),
        Fact::Reaped { kind } => t.add(
            match kind {
                ReapKind::Dead => metric::REAP_DEAD,
                ReapKind::Orphan => metric::REAP_ORPHAN,
            },
            1,
        ),
        Fact::GuardDenied { shape, subagent } => fold_guard_denied(t, *shape, *subagent),
        Fact::SessionSeen { caller } => t.add(
            match caller {
                HolderKind::Agent => metric::SESSIONS_AGENT,
                HolderKind::Human => metric::SESSIONS_HUMAN,
            },
            1,
        ),
        Fact::SessionCalledUp => t.add(metric::SESSIONS_AGENT_UP, 1),
        Fact::SubagentUp => t.add(metric::UP_CALLS_SUBAGENT, 1),
        Fact::VariantUp => t.add(metric::UP_VARIANT, 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folded(f: &Fact) -> Tally {
        let mut t = Tally::default();
        fold(&mut t, f);
        t
    }

    fn counters(t: &Tally) -> Vec<(&str, u64)> {
        t.counters.iter().map(|(k, v)| (k.as_str(), *v)).collect()
    }

    #[test]
    fn fold_command() {
        let t = folded(&Fact::Command {
            name: "up".into(),
            channel: Channel::Cli,
            caller: HolderKind::Agent,
            error: None,
        });
        assert_eq!(counters(&t), [("cmd.agent.cli.up", 1)]);
        let t = folded(&Fact::Command {
            name: "down".into(),
            channel: Channel::Mcp,
            caller: HolderKind::Agent,
            error: Some("no_config".into()),
        });
        assert_eq!(
            counters(&t),
            [("cmd.agent.mcp.down", 1), ("err.no_config", 1)]
        );
        let t = folded(&Fact::Command {
            name: "view".into(),
            channel: Channel::Cli,
            caller: HolderKind::Human,
            error: None,
        });
        assert_eq!(counters(&t), [("cmd.human.cli.view", 1)]);
    }

    #[test]
    fn fold_resolved() {
        let t = folded(&Fact::Resolved {
            caller: HolderKind::Agent,
            outcome: UpOutcome::Unresolved {
                groups: vec!["src".into()],
            },
        });
        assert_eq!(
            counters(&t),
            [
                ("miss.group.src", 1),
                ("up.by.agent", 1),
                ("up.unresolved", 1)
            ]
        );
        let t = folded(&Fact::Resolved {
            caller: HolderKind::Human,
            outcome: UpOutcome::JoinedDespite {
                groups: vec!["a".into(), "b".into()],
            },
        });
        assert_eq!(
            counters(&t),
            [
                ("miss.group.a", 1),
                ("miss.group.b", 1),
                ("up.by.human", 1),
                ("up.joined_despite", 1)
            ]
        );
        let names = [
            (UpOutcome::Joined, "up.joined"),
            (UpOutcome::JoinedLingering, "up.joined_lingering"),
            (UpOutcome::StartedCold, "up.started_cold"),
            (UpOutcome::RestartedCrashed, "up.restarted_crashed"),
            (UpOutcome::ForcedHere, "up.forced_here"),
            (UpOutcome::AlreadyHolding, "up.already_holding"),
            (
                UpOutcome::RefusedCapacity {
                    scope: CapacityScope::Service,
                },
                "up.refused_capacity.service",
            ),
            (
                UpOutcome::RefusedCapacity {
                    scope: CapacityScope::Global,
                },
                "up.refused_capacity.global",
            ),
        ];
        for (outcome, name) in names {
            let t = folded(&Fact::Resolved {
                caller: HolderKind::Agent,
                outcome,
            });
            assert_eq!(t.get(name), 1, "{name}");
            assert_eq!(t.get("up.by.agent"), 1);
            assert_eq!(t.counters.len(), 2, "{name}");
        }
    }

    #[test]
    fn fold_take() {
        assert_eq!(
            counters(&folded(&Fact::Take { granted: true })),
            [("take.granted", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::Take { granted: false })),
            [("take.refused", 1)]
        );
    }

    #[test]
    fn fold_ready() {
        let t = folded(&Fact::Ready {
            cold_ms: 1000,
            cpu_ms: Some(300),
        });
        assert_eq!(counters(&t), [("ready.count", 1)]);
        assert_eq!(t.histograms["ready.cold_ms"].sum, 1000);
        assert_eq!(t.histograms["ready.cpu_ms"].sum, 300);
        let t = folded(&Fact::Ready {
            cold_ms: 5,
            cpu_ms: None,
        });
        assert!(!t.histograms.contains_key("ready.cpu_ms"));
    }

    #[test]
    fn fold_ready_failed() {
        let cases = [
            (ReadyFailure::TimedOut, "ready.fail.timed_out"),
            (ReadyFailure::Exited, "ready.fail.exited"),
        ];
        for (failure, name) in cases {
            assert_eq!(
                counters(&folded(&Fact::ReadyFailed { failure })),
                [(name, 1)]
            );
        }
    }

    #[test]
    fn fold_crash_restart() {
        assert_eq!(counters(&folded(&Fact::Crashed)), [("crash", 1)]);
        assert_eq!(counters(&folded(&Fact::Restarted)), [("restart", 1)]);
    }

    #[test]
    fn fold_stopped() {
        let t = folded(&Fact::Stopped {
            reason: StopReason::LingerEnded,
            uptime_ms: 60_000,
            cpu_ms: Some(2500),
            peak_rss_bytes: Some(300 * 1_048_576),
        });
        assert_eq!(
            counters(&t),
            [("cpu.total_ms", 2500), ("stop.linger_ended", 1)]
        );
        assert_eq!(t.histograms["stop.uptime_ms"].sum, 60_000);
        assert_eq!(t.histograms["stop.peak_rss_mb"].sum, 300);
        let t = folded(&Fact::Stopped {
            reason: StopReason::CapabilityEvicted,
            uptime_ms: 1,
            cpu_ms: None,
            peak_rss_bytes: None,
        });
        assert_eq!(counters(&t), [("stop.capability_evicted", 1)]);
        assert!(!t.histograms.contains_key("stop.peak_rss_mb"));
        for (reason, name) in [
            (StopReason::Requested, "stop.requested"),
            (StopReason::Evicted, "stop.evicted"),
            (StopReason::Forced, "stop.forced"),
            (StopReason::Swept, "stop.swept"),
        ] {
            let t = folded(&Fact::Stopped {
                reason,
                uptime_ms: 0,
                cpu_ms: None,
                peak_rss_bytes: None,
            });
            assert_eq!(t.get(name), 1);
        }
    }

    #[test]
    fn fold_joined_and_left() {
        let t = folded(&Fact::Joined {
            saved_cold_ms: Some(4000),
            saved_cpu_ms: Some(900),
        });
        assert_eq!(
            counters(&t),
            [
                ("saved.cpu_ms", 900),
                ("saved.joins", 1),
                ("saved.wall_ms", 4000)
            ]
        );
        let t = folded(&Fact::Joined {
            saved_cold_ms: None,
            saved_cpu_ms: None,
        });
        assert_eq!(counters(&t), [("saved.joins", 1)]);
        let t = folded(&Fact::Left {
            held_ms: 10_000,
            rss_bytes: 200 * 1_048_576,
        });
        assert_eq!(counters(&t), [("saved.mem_mb_s", 2000)]);
        let t = folded(&Fact::Left {
            held_ms: u64::MAX,
            rss_bytes: u64::MAX,
        });
        assert!(t.get("saved.mem_mb_s") > 0);
    }

    #[test]
    fn fold_guard_denied_counts_the_shape_and_the_subagent() {
        let t = folded(&Fact::GuardDenied {
            shape: GuardShape::Script,
            subagent: true,
        });
        assert_eq!(
            counters(&t),
            [
                ("guard.denied", 1),
                ("guard.denied.script", 1),
                ("guard.denied.subagent", 1)
            ]
        );
        for (shape, name) in [
            (GuardShape::Direct, "guard.denied.direct"),
            (GuardShape::Script, "guard.denied.script"),
            (GuardShape::Wrapper, "guard.denied.wrapper"),
            (GuardShape::Dll, "guard.denied.dll"),
            (GuardShape::Binary, "guard.denied.binary"),
        ] {
            let t = folded(&Fact::GuardDenied {
                shape,
                subagent: false,
            });
            assert_eq!(t.get("guard.denied"), 1, "{name}");
            assert_eq!(t.get(name), 1, "{name}");
            assert_eq!(t.counters.len(), 2, "{name}");
        }
    }

    #[test]
    fn fold_misc() {
        assert_eq!(
            counters(&folded(&Fact::PortReassigned)),
            [("port.reassigned", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::GuardDenied {
                shape: GuardShape::Direct,
                subagent: false
            })),
            [("guard.denied", 1), ("guard.denied.direct", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::SessionCalledUp)),
            [("sessions.agent.up", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::SubagentUp)),
            [("up.calls.subagent", 1)]
        );
        assert_eq!(counters(&folded(&Fact::VariantUp)), [("up.variant", 1)]);
        assert_eq!(
            counters(&folded(&Fact::Reaped {
                kind: ReapKind::Dead
            })),
            [("reap.dead", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::Reaped {
                kind: ReapKind::Orphan
            })),
            [("reap.orphan", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::SessionSeen {
                caller: HolderKind::Agent
            })),
            [("sessions.agent", 1)]
        );
        assert_eq!(
            counters(&folded(&Fact::SessionSeen {
                caller: HolderKind::Human
            })),
            [("sessions.human", 1)]
        );
    }
}
