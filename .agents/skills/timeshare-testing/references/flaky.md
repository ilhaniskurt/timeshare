# Flaky tests: reproduce, classify, fix

Two earlier sessions rebuilt this procedure from nothing. Use the scripts in `../scripts/`.

## 0. Read the failure first

Get the full failure output (the CI log, or the local nextest output): the assertion, the exit
code, stderr, how long it took. It decides where to look. Then reproduce.

## 1. Reproduce under load first

Most flakes here showed only while another build ran (load average 10 to 20). Do not change
code before you can make the test fail.

```sh
S=.agents/skills/timeshare-testing/scripts
cargo build -j 3 --workspace --all-targets          # build the test binaries once
$S/load.sh start                                     # background clean builds, scratch target dir
$S/loop.sh <name> 50 <test-binary> <test-filter>     # e.g. loop.sh sigusr1 50 cli_up early_sigusr1
$S/load.sh stop                                      # ends after the current build
```

- `loop.sh` runs the compiled test binary directly, from its crate directory as cargo does. A
  direct run skips cargo's rebuild check, so rebuild after every code change.
- For an e2e binary, pass `TIMESHARE_E2E=1` in the environment of `loop.sh`.
- Alternative without the script: `cargo nextest run --build-jobs 3 -j 1 -p <crate>
  --stress-count 50 -E 'test(=<name>)'`. `loop.sh` keeps one log per failed run with the load
  average, which nextest does not.
- Each failed run keeps its full output and the load average in `target/flaky/runs/`.
- Run both scripts with `run_in_background`. A 50-run loop of a cli binary takes minutes. 20
  full e2e runs took about 45 minutes.

## 2. Classify with evidence

Put each failure in one class, and show the evidence (the kept log, a forced delay that makes
it fail every time):

- **Product defect.** A real race or missed wake-up in the supervisor, `dev up`, the `view` edge, readiness or
  stop path. Write a deterministic test that fails, then fix the product. Earlier examples:
  - SIGUSR1 arrived between `exec` and handler setup and killed the supervisor. Fix: block
    SIGUSR1 between fork and exec.
  - A stop leaked an escaped child only under load.
- **Test defect.** The test waits on the wrong thing. Fix the test so it waits for the right
  condition. Earlier examples:
  - Fixed ports collided with another run. Fix: `support::port_range` lock files, retry with a
    fresh port.
  - "Text file busy" when a thread forked while another had a stub script open for writing.
    Fix: one lock around script writes and process starts.
  - The test wrote after 20 ms but the product waits 30 ms. Fix: make the wait settable.
  - Three concurrent `dotnet watch` ran out of inotify instances (limit 128, 50 each). Fix:
    `DOTNET_USE_POLLING_FILE_WATCHER=1`.
  - A pty test read the screen as soon as the binary ended, before the reader thread had
    parsed its last redraw (a blank screen, or a live row instead of the final one). Fix: the
    wrapper `SCRIPT` writes `END_MARK` to the terminal after the binary, and
    `Pty::exit_code` waits until the reader has it.
  - A test asserted a duration (`started  1.`) that grows under load. Fix: assert the format.

Raising a timeout is a fix only when you show the limit itself is wrong and why the new value
is right. A failure that appears only under load is not always a timeout problem.

## 3. Verify

- The fixed test passes at least 50 runs under load (earlier fixes used 55 to 2000).
- Then the workspace suite passes 20 runs under load, and e2e 20 runs if the change touches
  e2e paths. Use `--no-fail-fast` and keep each failing log.
- Report what you could not test (for example a real suspend of the WSL VM).

## 4. Clean up

`$S/load.sh stop`, then delete `target/flaky/loadtarget` (several GB).
