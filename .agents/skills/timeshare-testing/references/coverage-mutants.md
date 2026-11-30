# Coverage and mutation testing

## Coverage

```sh
scripts/coverage.sh            # add --html for a report, --min 90 to fail like CI
```

- Needs `cargo-llvm-cov`, `cargo-nextest` and the rustup component `llvm-tools-preview`.
- It runs the whole suite with `--profile ci`. That is a heavy run: start it with
  `run_in_background` and send the output to `target/coverage.log`. The script has no jobs
  flag. Limit it through the environment:
  `CARGO_BUILD_JOBS=3 NEXTEST_TEST_THREADS=3 scripts/coverage.sh --min 90`.
- `TIMESHARE_E2E=1` includes the e2e tests (much slower).
- It excludes `tests/`, `testing/` (fakes) and `fixtures/`, writes `target/llvm-cov/lcov.info`
  and rewrites `docs/badges/coverage.svg`. Commit the badge in the same commit as the change
  that moved the number. Do not commit a badge from a partial run.
- CI fails below 90% line coverage.
- If a coverage run fails but the normal run passes, look at environment differences first.
  A child started with a cleared env once lost `LLVM_PROFILE_FILE` and wrote `.profraw` files
  into the test repo. That changed the checkout fingerprint and the test failed.
  `support::clean_command` now passes it through. Any new env-clearing code must do the same.

## Mutation testing (manual, slow, never in CI)

```sh
cargo mutants -p timeshare-domain -p timeshare-app --jobs 2
cargo mutants -p timeshare-domain --file crates/timeshare-domain/src/shell.rs --jobs 2
```

- `--jobs 2` at most. At `--jobs 4` the user's terminal crashed. Run it in the background,
  output to a log. A full run takes a long time.
- Only `timeshare-domain` and `timeshare-app`. The other crates need real processes and signals.
- `.cargo/mutants.toml` excludes the fakes.
- Output goes to `mutants.out/` (gitignored). Read `mutants.out/missed.txt`. Each missed mutant
  is a missing assert or a missing test. Some are equivalent mutants: say so, do not add a
  test that pins an implementation detail.
