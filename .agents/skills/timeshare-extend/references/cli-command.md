# Add or change a CLI command (and its MCP tool)

Tests first (AGENTS.md TDD order): a use-case test against fakes, then a cli test.

## Code

1. **Use case.** `crates/timeshare-app/src/usecases/<name>.rs`, registered in `usecases/mod.rs`. It
   takes `&Deps` and returns `Result<_, AppError>`. No I/O outside the ports. Test it in
   `crates/timeshare-app/tests/<name>.rs` with the fakes from `timeshare_app::testing`.
   - A new external dependency (process, file, network) is a new port in `timeshare-app/src/ports/`,
     a field in `Deps`, a fake in `timeshare-app/src/testing/`, a real adapter in
     infra or platform-linux, and wiring in `compose.rs` (`deps_with`).
   - First check whether the behaviour already exists in another command (`doctor` already
     detects the install source, for example). Reuse that code.
   - Tests for a use case go in `crates/timeshare-app/tests/`, unless the module already keeps
     its fake-based tests in its own `mod tests` (as `usecases/install.rs` does). Follow the module.
2. **Arguments.** Add the variant to `UserCommand` in `crates/timeshare-cli/src/args.rs` and its arm in
   `UserCommand::name` (the name is used for telemetry and must be the name as typed).
   - The variant order is the `--help` order. `EdgeCommand::Mcp` has `#[command(display_order = 14)]`,
     and the test `help_lists_mcp_between_doctor_and_events` checks where it shows. A new variant
     in the middle moves it. Put the variant last, or update `display_order` and that test.
3. **Command file.** `crates/timeshare-cli/src/commands/<name>.rs` with `pub(crate) fn run(ctx: &Ctx, ...)
   -> Done`. Add `mod <name>;` and the arm in `run_command` in `commands/mod.rs`. Use the
   existing `emit` path for text and `--json` output. Telemetry per command is recorded for you.
   - The plain text and the `--json` data are a contract (agents, hooks and the plugin read them).
     Never change their bytes for looks.
   - **Plain and rich renderers.** A command with text for people gets a second, terminal-only
     renderer in `commands/rich/<name>.rs` (built from `term::{Line, Block, table}`; look
     at an existing one such as `rich/ls.rs`). Call `ctx.emit_rich(&result, plain, rich)`: a rich
     stdout gets `rich`, any other stream gets `plain`. An error goes through `rich::error::rich_error`
     on a rich stderr. `ctx.screen` says which streams are rich. A unit test of the rich text checks
     facts, no row wider than the width at 40, 80 and 120 columns, and no ESC without color.
     Add a pty test (`tests/cli_rich.rs`, `support::pty::Pty`) for the look, and a test that piped
     stdout is byte-identical to the plain text.
   - **Slow work.** Wrap a call that can take over 300 ms in `term::live::wait(&ctx.screen.err,
     "Label", || ...)`: it shows a spinner only on a rich stderr. A command with steps or
     services that change (like `up` or `update`) gets a live area instead: an observer port
     in the use case (see `UpObserver` and `InstallObserver`), and a `term/` observer that draws it.
   - **Live area rules.** While a `term::live::Live` is drawn, nothing else writes to the terminal on
     that thread (`output::write_stdout` and `write_stderr` assert it in debug builds). Drop the
     area before a prompt, before the summary and before an error. The summary goes to stdout and
     the area goes to stderr. Never hide the cursor or use raw mode.
4. **Schema policy.** `schema_policy` in `compose.rs` refuses state files of a schema above ours for
   every command, also a new one. Change it only if the command must run during an upgrade (like
   `doctor` and `update`).
5. **tokio.** Not allowed outside the four edges (MCP server, `__supervise`, the `view` viewer in `view/edge.rs`, `release.rs`).
   A command that needs async work goes through one of them or stays blocking.

## If agents should call it: the MCP tool

6. In `crates/timeshare-cli/src/mcp.rs`: a `<Name>Params` struct (schemars) and a method in
   `impl TimeshareMcp` that calls the same use case. Not every command is a tool (for example
   `setup`, `update`, `dev` and `view` are not). Update `INSTRUCTIONS` if the tool changes how agents work.
   Each `#[tool(...)]` has `annotations(read_only_hint, destructive_hint, idempotent_hint, open_world_hint)`:
   `ls`, `logs` and `doctor` are read-only; every other tool is not and has `destructive_hint = false`
   and `open_world_hint = false`; only `up` and `hold` are idempotent. The test `every_tool_has_annotations`
   pins the table, so a new tool must be added there.
7. Test it in `crates/timeshare-cli/tests/mcp.rs`.

## Docs and plugin (these were missed before)

8. `README.md`: the "Commands" section, plus "Exit codes" and "JSON envelope" if they change, and
   "Terminal output" if the command shows a live area.
9. `plugin/skills/timeshare/SKILL.md`: when agents should use the command, its flags, and its exit
   codes table. Keep it in sync with the README.
10. If the command prints new doctor lines or help text, update the `cli_short` asserts. Assert
    facts, not the whole text.
11. Run `claude plugin validate plugin` and the `plugin_files` tests (see the timeshare-testing
    skill, `references/plugin-checks.md`).

## Check

Run the gate (timeshare-testing skill). Run e2e if the command starts or stops processes.
