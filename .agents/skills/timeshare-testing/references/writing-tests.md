# Writing tests in timeshare

`AGENTS.md` has the rules (TDD order, `TestResult`, no unwrap/expect/panic, proptest). This file
has the helpers and the traps.

## Where a test goes

| What you test | Where | Against |
| --- | --- | --- |
| A rule or type in `timeshare-domain` | `#[cfg(test)]` in the module, proptest for open-ended input | nothing |
| A use case | `crates/timeshare-app/tests/<usecase>.rs` | the fakes in `timeshare_app::testing` |
| An adapter (store, config, git, fingerprint) | `crates/timeshare-infra/tests/` | real files in a temp dir |
| procfs, signals, setsid, flock, ports | `crates/timeshare-platform-linux/tests/` | real processes |
| The binary, hooks, MCP, the plugin files | `crates/timeshare-cli/tests/` | the built binary via `support` |
| A whole flow with vite or dotnet | `crates/timeshare-cli/tests/e2e_*.rs`, gated by `support::enabled()` | `fixtures/` |

Write the failing test first and run it to see it fail (RED). Earlier reviews flagged
use-case tests written together with the code, with no RED run.

## Helpers in `crates/timeshare-cli/tests/support/mod.rs`

- `timeshare(home, state, cwd, path)` and `launch(...)`: start the binary. `clean_command` gives
  an env with only `PATH`, `HOME` and `LLVM_PROFILE_FILE`. Nothing else calls `env_clear()`.
- `git_repo(fill)`, `git(dir, args)`, `git_commit_all(dir, msg)`: git with
  `GIT_CONFIG_GLOBAL=/dev/null`, so the user's commit signing never runs. A signed commit in a
  test once opened gpg pinentry on the user's terminal and crashed it. Never call `git` in a
  test without these helpers (or `-c commit.gpgsign=false`).
- `port_range(test_name)`: a port range that no other test holds, also across concurrent cargo
  runs in other worktrees (lock files in `$TMPDIR/timeshare-test-ports`). Never hard-code a port.
  A test that starts a real service through the binary must pass its range as `TIMESHARE_PORT_RANGE` (`Project` does; `World` in `tests/mcp.rs` does). Two state dirs do not see each other's ports, so without a range both take the lowest free port of 20000-29999 and one service dies with `Address already in use` (`readiness_failed`).
- `write_script(path, text)`: writes and closes the file under another name, then renames it.
  A direct write can fail with "Text file busy" when another thread forks.
- `Project` (`git_with`, `git_from`, `worktree`, `write_config`, `run`, `ok`, `json_in`, `ls`,
  `hook`, `instances`, `only`, `processes`) and `Session` (`new`, `anchor_pid`, `crash`): the
  e2e world. `Project` cleans up its processes on drop.
- `wait_for` / `try_wait_for`: wait for a condition, not for a fixed time.
- `support::pty::Pty` (`tests/support/pty.rs`, used by `view_pty.rs`): the binary on a pty (100x30), started through the wrapper of `support::detached` (so a `claude` ancestor of the test run does not make it an agent). `wait_text`/`wait_until` poll the `vt100` screen of everything it wrote, `send` types bytes (a lone Esc must be followed by a wait before the next key, or it reads as Alt+key), `signal` sends a signal while the pid is the one seen, `exit_code` waits for the end (`cpu_millis` is the CPU time it used), `termios` and `modes` show whether the terminal was restored, `hang_up` closes both ends as a closed window does and `start_without_hangup_signal` blocks SIGHUP so that only the state of the tty tells the binary. `Pty::start_command(parent, size, make)` runs any command on the pty through the same wrapper (`make` gets the wrapper dir and returns the call), `start_piped` gives a terminal for stderr and a pipe for stdout. `openpty` leaves its fds open across exec: `Pty::start` sets them close-on-exec, or a closed master would not hang the terminal up. Assert on text that is drawn and stays: the screen is the emulation of ratatui's diffs, not a log.
- Terminal output tests: `tests/cli_rich.rs` (rich text, errors, `NO_COLOR`, piped streams, help color), `tests/cli_live.rs` (`cli_live`: live rows of `up`, `restart` and `dev up` on a pty), `tests/cli_update_live.rs` (`cli_update_live`: live steps of `update` and `setup`), `tests/term_screen.rs` (a plain run asks nothing about the size). Assert text that stays on the screen after the area is gone, and that a piped stream has no ESC byte. `support::install` has `InstallWorld` (`pty`, `installed_by_cargo_from`, `cargo_prints`), `PROGRESS_CARGO` (a fake `cargo` that draws a `\r` bar to 6/6 in about two seconds) and `SLOW_CLAUDE` (a fake `claude` that is slow). Unit tests of rows (`term/up_live/tests.rs`, `term/steps/tests.rs`) check each width (50, 80, 120) for rows over the width.
- `link_node_modules(src, checkout)`: reuse `fixtures/vite-min/node_modules` in a copy.

## Traps from earlier sessions

- **Fixed sleeps and short real-time limits.** Wait for the condition the product signals (a
  log line, a state change, a file). A 20 ms test write against a 30 ms product wait failed
  under load. If the product has a time constant, make it settable and use a large value in
  the test.
- **Fakes that differ from the real adapter.** The fake `tail` returned whole lines only, but the
  real one returns a partial last line. This hid a product bug. When you add or change a fake
  in `timeshare-app/src/testing/`, check it against the real adapter's behaviour.
- **inotify limits.** Each `dotnet watch` takes about 50 inotify instances out of 128 per user.
  The e2e tests set `DOTNET_USE_POLLING_FILE_WATCHER=1`. Keep it for new dotnet tests.
- **Signals.** A test must not `kill -9` a bare pid either. Use the helpers (`KillOnDrop`,
  `Session::crash`), which own the process they signal.
- **Text pinning.** Do not assert a whole help or doctor text. Assert the facts that matter.
  When you change command output, expect some `cli_short` asserts to change.
- **Timing tests** (`*_under_20ms`, `perf_large_tree_sized`) are `#[ignore]`. A new test with a
  time limit must be `#[ignore]` too and match that name filter.
- **The spinner on a slow machine.** A command that shows a spinner (`ls`, `doctor`) draws it
  only after `WAIT_DELAY` in `timeshare-cli/src/term/live.rs`, so a pty test passes here and
  fails under coverage in CI. On the raw bytes of a pty, do not assert "no ESC byte" or "no
  spinner glyph" for a rich run: check for style codes only, or check the final screen. To find
  such a test, add a temporary 600 ms sleep before `f()` in `wait_on` (same file), run
  `cargo nextest run -p timeshare-cli --no-fail-fast`, and revert the sleep.

## Proptest

When proptest finds a failure, it writes `proptest-regressions/<module>.txt` next to the
source. Commit that file.

A property that excludes words the code treats specially uses the code's own constant
(`COMMAND_KEYWORDS` for the launch guard), not a copy of it. A copy that misses a word fails
only when the random input hits it.
