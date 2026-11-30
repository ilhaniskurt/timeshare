# Add an error or exit code

An exit code is public API: agents act on it through the plugin skill. It is listed in four
places (the first one has several lists). Earlier sessions found the lists out of date.

1. `crates/timeshare-app/src/error.rs`: the `AppError` variant, its arm in `AppError::exit_code`
   (the next free number, never reuse one), in `AppError::code` (the snake_case `code` string
   in the JSON envelope), in the list of `AppError::static_code` (it maps a code that a dev run
   record stores as text back to its static name; a code missing there becomes `internal`), and in
   the hand-written `impl fmt::Display for AppError`. Add a row to the table test in `mod tests`
   of that file, which asserts `(exit_code(), code())` and `static_code(code)` per variant.
2. `README.md`, section "Exit codes".
3. `plugin/skills/timeshare/SKILL.md`, section "Exit codes": the same row plus a "What to do"
   column for agents.
4. The JSON envelope text in `INSTRUCTIONS` in `crates/timeshare-cli/src/mcp.rs` names only the
   envelope fields. Change it only if the envelope shape changes.

Add a test that the command returns the new code (cli test), and one for the JSON `code`.

Decide whether the error should carry `hint_commands` (the commands an agent can run next).
