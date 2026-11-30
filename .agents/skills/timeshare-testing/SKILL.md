---
name: timeshare-testing
description: How to run, write and debug the timeshare test suite without crashing the machine. Use this whenever you run tests, clippy or the full gate in this repo, write or change a test, see a test fail (once, under load, or only sometimes), hunt flaky tests, run e2e, coverage, cargo-mutants, the timing tests or the plugin evals, or verify work before a commit or merge. Use it even for "just run the tests".
---

# timeshare testing

The suite starts real processes, signals, locks, ports, `dotnet watch` and vite. A full run at
full parallelism has crashed the user's terminal several times (WSL2, 8 cores). So every
heavy command here runs with limited jobs, in the background, with output in a log file.

## Pick the run

| Goal | Command | Notes |
| --- | --- | --- |
| Full local gate | `.agents/skills/timeshare-testing/scripts/gate.sh [--e2e] [--release]` | fmt, clippy, nextest, deny, typos, with `--locked`. Runs at `-j 3`. Prints a summary; full log in `target/gate.log`. Before a merge use `--e2e --release`, then coverage. |
| One crate / one test | `cargo nextest run -p <crate> -E 'test(<name>)'` | Fast feedback loop. |
| e2e | `npm ci --prefix fixtures/vite-min` once per checkout, then `TIMESHARE_E2E=1 cargo nextest run -p timeshare-cli -E 'binary(/^e2e_/)'` | Without `TIMESHARE_E2E=1` the e2e tests print "skipped" and pass. A fresh worktree has no `node_modules`. |
| e2e with another .NET SDK | read `references/dotnet-sdks.md` | CI can pick a newer SDK than yours. |
| Timing tests | `cargo nextest run --workspace --run-ignored only -E 'test(/_under_20ms$\|^perf_large_tree_sized$/)'` | Manual, quiet machine only. Never in CI. |
| Coverage, mutants | read `references/coverage-mutants.md` | Slow. Coverage has a 90% CI floor. |
| Plugin evals | read `references/plugin-checks.md` | After a change in `plugin/`. |
| A test fails only sometimes | read `references/flaky.md` | Uses `scripts/load.sh` and `scripts/loop.sh`. |

CI (`.github/workflows/ci.yml`) runs: fmt, clippy (debug and `--release`), `cargo deny check`,
`typos`, nextest with `--profile ci` (no retries), e2e, and `scripts/coverage.sh --min 90`.
The gate script covers all of them except coverage (and the release clippy without `--release`).

## Heavy runs

- Limit jobs: `cargo build/clippy -j 3`; `cargo nextest run --build-jobs 3 -j 3` (in nextest,
  `-j` is the number of test threads, `--build-jobs` the compile jobs); `cargo mutants --jobs 2`.
- Run anything longer than about a minute with `run_in_background`, output to a log under
  `target/`. Wait for the completion notification. Do not poll.
- If you must wait on a condition, never use `pgrep -f <pattern>` in the loop: it matches the
  loop's own command line and never ends. Check a file the job writes (a log line, an exit
  marker).
- Do not start a second heavy run while one is going. Two load loops at once once pushed the
  load average to 40 and made every timing result useless.

## Writing tests

The conventions are in `AGENTS.md` (TestResult, no unwrap/expect/panic, `support::` helpers,
proptest for open-ended input). `references/writing-tests.md` has the helpers that exist and
the traps earlier sessions fell into: fixed ports, signed git commits in fixtures, inotify
limits, wall-clock waits, fakes that differ from the real adapter. Read it before you add a test
in `timeshare-cli/tests` or `timeshare-platform-linux/tests`.

## A failing test is a bug

The nextest `ci` profile has `retries = 0` on purpose. There is no list of accepted flaky tests.
If a test fails, find out why (see `references/flaky.md`). Do not re-run until green and move on,
and do not only raise a timeout.
