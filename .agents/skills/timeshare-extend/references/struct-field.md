# Add a field to a stored or widely built struct

Examples from earlier sessions: `Instance.config_hash` (11 construction sites), `ExitInfo.usage`
(every literal).

1. Find every construction site before you edit:
   `s.lsp.find_referencing_symbols("Instance", relative_path="crates/timeshare-domain/src/instance.rs")`.
   Test code often builds the struct through the builders in `timeshare_domain::testing`
   (`instance`, `session`). Add the field there with a sensible default, so most tests do not
   change.
2. Is the struct stored on disk (state store, event log, telemetry)? Then:
   - An old file without the field must still load. Use `#[serde(default)]` or an `Option`,
     and add a test that loads the old shape.
   - A change that old binaries cannot read needs a new state schema: `SCHEMA` in
     `crates/timeshare-infra/src/fsx.rs` (exported as `STATE_SCHEMA`). That affects
     `timeshare update` (exit 19 path) and `scripts/release-meta.sh`. Ask the user first.
     The store reads files of every older schema and refuses only a newer one, so the new binary
     still reads the old files (check that the old shape loads: step above). It never overwrites an
     instance file of an older schema (an older supervisor may still run it); a path that must
     only remove a dead instance has to delete, not rewrite.
     After the bump, tests that write a literal schema (`"schema":3` as "a future file",
     `schema 2` in a refusal text, `state_schema` 2) fail in `timeshare-infra` and
     `timeshare-cli`: raise each. Run `scripts/release-meta.sh target/debug/timeshare` and
     check that it prints the new number.
   - Every write path must keep `guard_newer_schema`, so this binary never overwrites a file
     that a newer binary wrote. An earlier review found a write path that skipped it.
3. Is it in the JSON output (`--json`, MCP)? Then it is public API: document it in the README
   "JSON envelope" section if the shape changes.
4. Counters and metrics: count each event once. Earlier reviews found the same metric counted on
   two paths three times. Test that the count is exact.
