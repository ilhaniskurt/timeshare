# timeshare

## What this is

timeshare is a Rust CLI plus MCP server that lets several Claude Code sessions share dev processes (dev servers, watchers) instead of each starting its own. Target: Linux on WSL2 only.

- Local dev notes (not in git): `docs/superpowers/` (design spec, plan), `docs/notes/`.

## Project skills

The project skills live in `.agents/skills/<name>/`. `.claude/skills` is a symlink to `.agents/skills`, so Claude Code finds every skill there. Do not copy a skill into `.claude/`.

| Skill | Use it for |
| --- | --- |
| `timeshare-testing` | Running, writing and debugging tests: the gate, e2e, coverage, mutants, flaky tests, plugin evals |
| `timeshare-extend` | Where code lives, and the step lists for a new command, exit code, config key, runtime, fingerprinter or struct field |
| `timeshare-review` | Reviewing a diff or a subagent's work |

Keep the skills true to the code:

- A change that makes a skill wrong also updates that skill, in the same commit. Examples: a renamed or moved file, symbol or command that a skill names, a new step in a procedure (a new place that must change for a new command), a changed test helper, a changed CI step or tool flag.
- A new procedure that you had to work out, and that another session will need again, goes into the matching skill. Make a new skill only when no existing skill fits.
- Keep `SKILL.md` short: when to use it and where to look. Put the details in `references/` and repeatable commands in `scripts/`.
- Name code by path and symbol, not by line number. Check each name with Serena before you write it.
- After a change to a script in `scripts/`, run it once.
- Facts about one user's machine (gpg, editor, local paths) do not go into project skills.

## Layers

| Crate | Role | May depend on |
| --- | --- | --- |
| `timeshare-domain` | Pure types and rules, no I/O; feature `testing` exposes test support | nothing in the workspace |
| `timeshare-app` | Use cases and ports (traits); feature `testing` exposes fakes and the domain test support | domain |
| `timeshare-runtimes` | Runtime adapters | domain, app |
| `timeshare-infra` | State store, config, fingerprinters, other infrastructure adapters | domain, app |
| `timeshare-platform-linux` | procfs, signals, setsid, flock, bind test | domain, app |
| `timeshare-cli` | Binary `timeshare`, composition root, MCP server, `view` viewer | all |

Rule: dependencies point inward. runtimes, infra and platform-linux never depend on each other. Only `[dependencies]` is checked by `crates/timeshare-cli/tests/architecture.rs`; dev-dependencies may add `timeshare-app` (feature `testing`) to any crate except domain.

Two more dev-dependencies exist:

- `timeshare-infra` has `timeshare-runtimes`. Its config tests load the real runtime schemas.
- `timeshare-runtimes` has `timeshare-domain` (feature `testing`).

Feature `testing` of `timeshare-domain` has `TestResult`, `expect_err` and the `instance` and `session` builders. Feature `testing` of `timeshare-app` re-exports them next to the fakes.

A new runtime = a new adapter, its `mod` and `register` lines, the regenerated schema and the docs. A new fingerprinter also needs a selection rule in `SelectingFingerprinter`. A new platform needs the `platform` module in `compose.rs` and the signal wiring.

Signals are an exception: the `__supervise` loop and the `view` viewer receive SIGTERM, SIGINT, SIGHUP (and the supervisor SIGUSR1, SIGCHLD) through `tokio::signal::unix` in `timeshare-cli`, not through a platform port. The viewer gets the resize of the terminal from crossterm. A new platform also needs that signal wiring in the cli crate.

## Conventions

- TDD order: domain and use-case tests against fakes, then Linux integration tests with real processes, then e2e with `fixtures/`.
- Code that reads open-ended input (parsers, path or shell handling) gets proptest properties next to its example tests. Commit any `proptest-regressions/` file.
- Tests in the cli crate start the binary through `tests/support` (`support::timeshare`, `support::launch`, `support::clean_command`). No other place calls `env_clear()`. `support::clean_command` passes `LLVM_PROFILE_FILE` through. Without it the coverage build writes `.profraw` files into the test repo, which changes the checkout fingerprint, and the run's coverage is lost.
- A test of the viewer that needs a terminal uses `support::pty::Pty`: a pty with a `vt100` screen, started through the wrapper of `support::detached` so that no `claude` ancestor makes it an agent. `Pty::start_command` starts any command through that wrapper. The `view` code reads the env var `TIMESHARE_TEST_VIEW_PANIC` in debug builds only.
- Test git repos in the cli crate come from `support::git_repo`. It sets `GIT_CONFIG_GLOBAL=/dev/null`.
- A test that can fail returns `TestResult` and uses `?`. Test code has no `unwrap`, `expect` or `panic!`.
  - Use `.ok_or("what was missing")?` for an `Option`. Use `expect_err(result)?` for an expected error.
  - A helper that can fail returns `TestResult<T>` and has `#[track_caller]`.
  - A test with no fallible step keeps `fn name()`.
  - In a fake callback that returns `()`, run fallible work through `CallbackLog`. Call `check()` in the test.
  - Types: `timeshare_app::testing::{TestResult, expect_err, CallbackLog}`. Inside domain and runtimes, use `timeshare_domain::testing` (it has no `CallbackLog`).
- Lint policy: `cargo clippy --workspace --all-targets -- -D warnings` must pass. Tests are not exempt.
  - Fix a warning by a code change.
  - Where a fix makes the code worse, use `#[expect(clippy::<lint>, reason = "<why this code is correct>")]` on the smallest item. Never use `#[allow]`.
  - One exception: `allow(dead_code, reason = …)` on test code that only some builds use (a module that several test binaries share, an item for one build profile). `expect` fails there in the builds that use the item.
  - Do not change a lint level in `Cargo.toml` or a limit in `clippy.toml` without approval.
- A `Result` that is ignored on purpose goes through a named function for that kind of call. Examples: `output::say`, `Supervisor::note`, `spawn::kill_and_reap`. That function owns the one `#[expect(clippy::let_underscore_must_use, …)]`. A single site has the attribute on its statement.
- Comments: a `///` on a public item is short. A private item gets a comment (`///` or `//`) only when it states a non-obvious invariant. No comment repeats the name or what the code does.
- No tokio outside the four edges: the MCP server, the `__supervise` loop, the `view` viewer (`view/edge.rs`), the `update` command (`release.rs`). `crates/timeshare-cli/src/signals.rs` (`StopSignals`) is shared by the `__supervise` loop and the `view` viewer.
- Terminal output: plain text and `--json` of a command are a contract and never change for looks. Only a rich stream (`Ctx.screen`) gets the text of `commands/rich/`. The live area (`term/live.rs`) is a std thread on stderr, with no tokio and no signal handler; nothing else writes while it is drawn (`output` asserts it in debug builds). `term/` and `commands/rich/` are in the map of the `timeshare-extend` skill.
- Never signal a process whose identity (pid + start time + boot id) is not proven.
- Never edit project files; supply values only through argv flags and env.

## Commands

```sh
cargo nextest run --workspace   # the test runner; `cargo test --workspace` also works
scripts/coverage.sh             # line coverage; refreshes docs/badges/coverage.svg; CI fails below 90%
cargo mutants -p timeshare-domain -p timeshare-app --jobs 2   # manual, slow; never in CI
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
cargo deny check   # advisories, bans, licenses, sources
typos              # spelling; words in _typos.toml
TIMESHARE_E2E=1 cargo nextest run -p timeshare-cli -E 'binary(/^e2e_/)'
cargo nextest run --workspace --run-ignored only -E 'test(/_under_20ms$|^perf_large_tree_sized$/)'   # timing tests; manual, never in CI
npm ci --prefix fixtures/vite-min
cargo install --path crates/timeshare-cli
claude plugin validate plugin
```

## Git

Commit locally. Never push unless explicitly told to.

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/): `<type>(<optional scope>): <summary>`, for example `fix(supervise): block SIGUSR1 between fork and exec`. Types: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`, `chore`. A scope is a crate or area without the `timeshare-` prefix (`domain`, `app`, `cli`, `infra`, `runtimes`, `platform-linux`, `plugin`, `skills`). A breaking change gets `!` after the type and a `BREAKING CHANGE:` footer.
