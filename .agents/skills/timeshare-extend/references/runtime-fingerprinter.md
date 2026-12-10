# Add a runtime adapter or a fingerprinter

## Runtime adapter

A runtime knows how to launch one kind of service (`command`, `dotnet`, `npm` exist).

1. `crates/timeshare-runtimes/src/<name>.rs` with a struct that implements `RuntimeAdapter`
   (`timeshare-app/src/runtime.rs`): `name`, `entry_schema`, `plan`, `launch_signatures`,
   `default_inputs`. Use `npm.rs` or `dotnet.rs` as the model. A runtime whose launch command
   is written in a JSON file (`package.json`) also implements `script_source`: the loader
   (`timeshare-infra/src/config_toml/guard_facts.rs`) reads that script once, bounded, and
   hands it to `launch_signatures` as `GuardFacts.script_body`.
2. `mod <name>;` and a `registry.register(...)` line in `default_registry` in `lib.rs`.
3. `launch_signatures` feed the guard (`timeshare-domain/src/guard.rs`): the commands that a
   Bash call must not run directly. Test false denies and misses: earlier reviews found both
   (one-token prefixes, `pnpm`/`yarn`, `dotnet -p`). A signature has a `shape`
   (`GuardShape`): `Direct` for the runtime's own command, `Dll` and `Binary` for a built
   assembly and a script binary; `Wrapper` and `Script` come from the matcher and from the
   `guard` key. `TokenPattern::Basename` matches a token by its last path component;
   `TokenPattern::NodeBin` a bare name or one in `node_modules/.bin`; `no_arguments` lets only
   flags (and the value of a `--flag value` pair) follow, and nothing after `--`. The npm
   `Binary` signatures end in the subcommand of the script (`next dev`) and are left out for
   a script with a watch flag, a variable or a runner such as `cross-env`
   (`npm.rs` `script_command`).
4. Regenerate `schema/timeshare.schema.json`:
   `UPDATE_SCHEMA=1 cargo test -p timeshare-infra --test config schema_file_matches_generated`.
5. Tests in the runtime module (`timeshare_domain::testing`), plus an e2e fixture in `fixtures/`
   if the runtime has real-world behaviour worth checking (hot reload, port delivery).
6. Docs: `README.md` "Config reference", the init skill (follow `init-skill.md`: how to detect
   the runtime in a repo, and a checklist line for an existing file), and maybe an `examples/`
   config.

## Fingerprinter

A fingerprinter decides whether two checkouts have the same code (git or a file walk).

1. `crates/timeshare-infra/src/fingerprint_<name>.rs`, implementing the `Fingerprinter` port.
2. A selection rule in `SelectingFingerprinter::new` / `is_repo` (`fingerprint_select.rs`).
3. Tests in `crates/timeshare-infra/tests/fingerprint.rs`. Proptest for path handling. The
   timing test `perf_large_tree_sized` (5,000 files under 150 ms) must still pass on a quiet
   machine.
4. timeshare must work without git and outside a git repo. A command that needs git gives a
   clear error, and the others must not fail because git is missing (`cli_no_git` tests).

## A new platform

The `platform` module in `crates/timeshare-cli/src/compose.rs`, plus the signal wiring in the
cli crate (`signals.rs`). See AGENTS.md.
