# Start order and holds

Where the launch ordering of the services of one checkout lives. Read it before you change
`start_order`, `--no-deps`, a hold, or anything that reads `InstanceState::Starting`.

## Domain

- `timeshare-domain/src/start_order.rs`: `blocks`, `blocker_done`, `hold_until`,
  `order_conflict`, `parse_start_order_arg`, the words `waiting_word` and `name_without`, and
  `NULL_PORT` (the port of a missing `--no-deps` dependency).
- `timeshare-domain/src/instance.rs`: `Instance.hold` (`Hold`: `waits_for`, `until`),
  `Instance.no_deps`, `Instance.missing_deps`, `Instance::is_building` and
  `Instance::active_hold` (the hold only while the state is Starting or Restarting: every
  place that shows or waits for a hold reads it through this method, so a stale hold in
  another state shows nothing).
- The config key `ServiceConfig.start_order` and its check `check_start_order`
  (`config_toml/checks.rs`, next to `check_cycles`; not in `launch_hash`).

## `up`

- `usecases/up_exec.rs` `hold_for` decides the hold, under the project lock (`GRACE` is 5 s).
  `start` calls it for a new instance, and `begin_restart` for an instance that `up` restarts
  or relaunches (`restart_crashed`, `reconnect_join`, `grant_existing` through `relaunch`).
  `begin_restart` stores Restarting with no readiness at the commit, as `restart` does, so the
  instance counts as building (`is_building`) for the later commits of the same `up` and for
  other sessions.
- The layer waits in `wait_ready` and `join_wait`; a held instance has no timeout until its
  hold ends (`poll_one`). A join that is not waited for (`wait_on_join` is false: CLI and
  MCP) still tells the observer, and its report names the blockers: `note_joined_hold`.
- `release_unneeded` gives up the claims that a failed `up` added only for a dependency
  (`Released` and `AppError::Readiness.released` in `error.rs`; `Released.failed` is true for a
  dependency that crashed or exited, and its line is `<service> released`; `output.rs`
  `envelope_of` adds `error.released`, without `failed`).
- The flags: `UpRequest.start_order` and `UpRequest.no_deps` (`usecases/up.rs`) from
  `UpArgs::start_order` and `UpArgs::no_deps` and from `UpParams.start_order` and `no_deps` in
  `mcp.rs`; `UpAction::Reconnected` (a join that relaunches an instance with `missing_deps`).

## Supervisor

- `Supervisor::try_hold` (`usecases/supervise/mod.rs`) launches the child when the blockers are
  done or the limit is over. `try_request` keeps a hold on a restart (it sets `held`, and
  `finish_relaunch` ends the old child and does not launch while the instance has a hold).
  No launch and no child while held.
- `supervise/peers.rs` (`peers`, `Peers`) gives a missing dependency of a `no_deps` instance
  the null address.

## Readers

Every reader of `InstanceState::Starting` must be right for a held instance (state Starting or
Restarting, no child, `hold` is `Some`). The views: `ServiceView` and `InstanceLine` carry
`waited_for`, `waiting_for`, `without` (`commands/up.rs`, `commands/ls.rs`); the words from
`waiting_word` and `name_without` in `list.rs` (`instance_line`, SessionStart);
`commands/rich/up.rs`; `commands/rich/ls.rs`; `term/up_live.rs` (`Board`,
`UpObserver::waiting`); `commands/dev_text.rs` (`waiting_line`) with `DevRunStep::Waiting`; and
the viewer (`view/ui/text.rs` `state_word`, `view/ui/home.rs` `state_cell`: a held instance
shows `waiting` in the narrow cell).
