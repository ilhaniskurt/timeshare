//! Names of the telemetry counters and histograms. They are the format on disk.

/// Prefix of the per-command counters of an agent on the cli channel; the command name follows.
pub const CMD_AGENT_CLI_PREFIX: &str = "cmd.agent.cli.";
/// Prefix of the per-command counters of the MCP channel (always an agent); the command name
/// follows.
pub const CMD_AGENT_MCP_PREFIX: &str = "cmd.agent.mcp.";
/// Prefix of the per-command counters of a human on the cli channel; the command name follows.
pub const CMD_HUMAN_CLI_PREFIX: &str = "cmd.human.cli.";
/// Prefix of the per-command counters of the cli channel before the caller kind was recorded.
/// Nothing writes it any more; old day files still hold it.
pub const CMD_CLI_PREFIX: &str = "cmd.cli.";
/// Prefix of the per-command counters of the MCP channel before the caller kind was recorded.
/// Nothing writes it any more; old day files still hold it.
pub const CMD_MCP_PREFIX: &str = "cmd.mcp.";
/// Prefix of the per-error counters; the error code follows.
pub const ERR_PREFIX: &str = "err.";

pub const UP_JOINED: &str = "up.joined";
pub const UP_JOINED_DESPITE: &str = "up.joined_despite";
pub const UP_JOINED_LINGERING: &str = "up.joined_lingering";
pub const UP_STARTED_COLD: &str = "up.started_cold";
pub const UP_RESTARTED_CRASHED: &str = "up.restarted_crashed";
pub const UP_UNRESOLVED: &str = "up.unresolved";
pub const UP_REFUSED_CAPACITY_SERVICE: &str = "up.refused_capacity.service";
pub const UP_REFUSED_CAPACITY_GLOBAL: &str = "up.refused_capacity.global";
pub const UP_FORCED_HERE: &str = "up.forced_here";
pub const UP_ALREADY_HOLDING: &str = "up.already_holding";
pub const UP_BY_AGENT: &str = "up.by.agent";
pub const UP_BY_HUMAN: &str = "up.by.human";
/// Prefix of the missed-join counters; the fingerprint group follows.
pub const MISS_GROUP_PREFIX: &str = "miss.group.";

pub const TAKE_GRANTED: &str = "take.granted";
pub const TAKE_REFUSED: &str = "take.refused";

pub const READY_COUNT: &str = "ready.count";
/// Histogram.
pub const READY_COLD_MS: &str = "ready.cold_ms";
/// Histogram.
pub const READY_CPU_MS: &str = "ready.cpu_ms";
/// Prefix of the readiness-failure counters.
pub const READY_FAIL_PREFIX: &str = "ready.fail.";
pub const READY_FAIL_TIMED_OUT: &str = "ready.fail.timed_out";
pub const READY_FAIL_EXITED: &str = "ready.fail.exited";

pub const CRASH: &str = "crash";
pub const RESTART: &str = "restart";

pub const STOP_LINGER_ENDED: &str = "stop.linger_ended";
pub const STOP_REQUESTED: &str = "stop.requested";
pub const STOP_EVICTED: &str = "stop.evicted";
pub const STOP_CAPABILITY_EVICTED: &str = "stop.capability_evicted";
pub const STOP_FORCED: &str = "stop.forced";
pub const STOP_SWEPT: &str = "stop.swept";
/// Histogram.
pub const STOP_UPTIME_MS: &str = "stop.uptime_ms";
/// Histogram.
pub const STOP_PEAK_RSS_MB: &str = "stop.peak_rss_mb";
pub const CPU_TOTAL_MS: &str = "cpu.total_ms";

pub const SAVED_JOINS: &str = "saved.joins";
pub const SAVED_WALL_MS: &str = "saved.wall_ms";
pub const SAVED_CPU_MS: &str = "saved.cpu_ms";
pub const SAVED_MEM_MB_S: &str = "saved.mem_mb_s";

pub const PORT_REASSIGNED: &str = "port.reassigned";
pub const REAP_DEAD: &str = "reap.dead";
pub const REAP_ORPHAN: &str = "reap.orphan";
pub const GUARD_DENIED: &str = "guard.denied";
/// Prefix of the guard denial counters by shape; the shape name follows.
pub const GUARD_DENIED_SHAPE_PREFIX: &str = "guard.denied.";
/// Guard denials of a command that a subagent ran.
pub const GUARD_DENIED_SUBAGENT: &str = "guard.denied.subagent";
pub const SESSIONS_AGENT: &str = "sessions.agent";
/// Agent sessions that called `up` at least once.
pub const SESSIONS_AGENT_UP: &str = "sessions.agent.up";
/// `up` calls (MCP tool or `timeshare up` in Bash) made inside a subagent.
pub const UP_CALLS_SUBAGENT: &str = "up.calls.subagent";
/// `up` calls that name a variant, one for each call.
pub const UP_VARIANT: &str = "up.variant";
pub const SESSIONS_HUMAN: &str = "sessions.human";
