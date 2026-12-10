# Add a config key or env var

Never edit a user's project files. timeshare supplies values only through argv flags and env
(AGENTS.md).

## A key in `timeshare.toml` (project config)

0. Check whether the setting exists already under another name (for example the ready timeout
   is `ready = { timeout_s = N }`). If it does, ask the user before you add a second spelling. A
   second spelling must be stored in the same field, and setting both must be an error.
1. Type: `crates/timeshare-app/src/config.rs` (`ProjectConfig`, `ServiceConfig`,
   `CapabilityConfig`, `Profile`, ...).
2. Parser: `crates/timeshare-infra/src/config_toml/validate.rs`. Add the key to the matching
   `*_KEYS` constant, or the key is rejected as unknown. Parse it in the matching `parse_*`
   function, with an error message that names the key and the service.
   - A runtime-specific key belongs to the runtime's `entry_schema` (timeshare-runtimes), not here.
3. JSON schema: `crates/timeshare-infra/src/schema.rs`. Then regenerate the checked-in file:
   `UPDATE_SCHEMA=1 cargo test -p timeshare-infra --test config schema_file_matches_generated`
   and commit `schema/timeshare.schema.json`. The test fails while the file is stale.
4. Tests: `crates/timeshare-infra/tests/config.rs` (valid, invalid, unknown-key message). The
   `examples/*/timeshare.toml` files and `fixtures/timeshare.toml` are loaded by tests; update
   them if the key is required or changes their meaning.
5. Docs: `README.md` "Config reference". The init skill: follow `init-skill.md` (a rule for a new
   file and a checklist line for an existing one). The `timeshare init` template text is in
   `crates/timeshare-cli/src/commands/init.rs`.
6. Does the key change how a service is launched? Then it must be part of
   `ServiceConfig::launch_hash` (`timeshare-app/src/config.rs`), which decides whether a running
   instance matches the config, and so whether `up` joins or reports a mismatch
   (`timeshare-domain/src/resolution.rs`). Decide it on purpose and test it next to
   `launch_hash_changes_with_launch_keys`.

## A key in the user config or an env var

1. `Settings` and its `Default` in `crates/timeshare-app/src/deps.rs`.
2. The env name: a constant in module `env` in `crates/timeshare-app/src/ports/session.rs` (or
   next to the other constants in `user_config.rs` for telemetry and limits).
3. `crates/timeshare-infra/src/user_config.rs`: `apply_file` for the file key, `apply_env` for the
   env var. The env var wins over the file. A bad value becomes a warning, not an error. Only CLI
   callers print warnings, because hooks must stay silent (`compose.rs` `settings`).
4. Tests in `crates/timeshare-infra/tests/user_config.rs`. Proptest for any value parser.
5. Docs: `README.md` "User config and telemetry".
6. Work that only telemetry needs must not run at all when telemetry is off (`Deps::telemetry` is
   `None`).
