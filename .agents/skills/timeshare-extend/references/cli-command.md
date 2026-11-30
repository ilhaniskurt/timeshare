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
4. **Schema policy.** `schema_policy` in `compose.rs` refuses state files of another schema for
   every command, also a new one. Change it only if the command must run during an upgrade (like
   `doctor` and `update`).
5. **tokio.** Not allowed outside the four edges (MCP server, `__supervise`, the `view` viewer in `view/edge.rs`, `release.rs`).
   A command that needs async work goes through one of them or stays blocking.

## If agents should call it: the MCP tool

6. In `crates/timeshare-cli/src/mcp.rs`: a `<Name>Params` struct (schemars) and a method in
   `impl TimeshareMcp` that calls the same use case. Not every command is a tool (for example
   `setup`, `update`, `dev` and `view` are not). Update `INSTRUCTIONS` if the tool changes how agents work.
7. Test it in `crates/timeshare-cli/tests/mcp.rs`.

## Docs and plugin (these were missed before)

8. `README.md`: the "Commands" section, plus "Exit codes" and "JSON envelope" if they change.
9. `plugin/skills/timeshare/SKILL.md`: when agents should use the command, its flags, and its exit
   codes table. Keep it in sync with the README.
10. If the command prints new doctor lines or help text, update the `cli_short` asserts. Assert
    facts, not the whole text.
11. Run `claude plugin validate plugin` and the `plugin_files` tests (see the timeshare-testing
    skill, `references/plugin-checks.md`).

## Check

Run the gate (timeshare-testing skill). Run e2e if the command starts or stops processes.
