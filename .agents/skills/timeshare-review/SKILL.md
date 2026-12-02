---
name: timeshare-review
description: |
  Timeshare's own review checklist: the defect classes (signals, locks, hooks, schema, launch guard, fakes, tests, docs sync) that earlier reviews of this repo kept finding. In the timeshare repo, load it every time any code gets checked, by you or by a subagent, together with any generic review, verification or requesting-code-review skill. That covers:
  - your own work: before you say a task, fix or change is done, check your own edits for problems;
  - other work: a diff, commits, a branch before merge, a PR, a spec against the code, or an implementer subagent's task;
  - delegated review: before you dispatch or brief a reviewer subagent, load this and tell it to load it too, then relay its findings.

  Do not use it for writing code, tests, docs or commit messages, fixing lint, or planning, unless the request is to check or critique a change.
---

# timeshare review checklist

In the v1 build, 28 of 38 task reviews needed a fix round. The same defect classes came back in
task after task. Check each class that the diff touches. Report each finding with file, line, the
concrete failure (input → wrong result), and a severity.

## Run the checks, do not trust the report

A report that says "tests pass" is a claim. If you may run commands, run the gate
(timeshare-testing skill) or at least the tests of the changed crates. If you are told not to run
anything, say which claims you could not check. Do not write "looks fine".

First check that the diff fits the current code: the files, function signatures and types it
touches still exist in that form. A stale diff is a finding in itself.

## Defect classes

1. **Signals and process identity.** Every signal goes through a proven identity (pid + start
   time + boot id, `may_signal` in `timeshare-domain/src/process.rs`). A pid compare alone is not
   proof. Tests too: no bare `kill -9 <pid>`. Look for process-group kills that can reach a
   process that a newer instance reused. An instance state is not proof about processes either:
   `Crashed` means the child crashed, and its supervisor can still be alive and restart it
   (`Crashed` + `RestartRequested` is a valid transition in `timeshare-domain/src/instance.rs`).
   The supervisor signals (`notify_supervisor`, `terminate_supervisor`) share one proof,
   `LinuxSignaller::signal_supervisor`; a new signal to a supervisor goes through it, not around it.
2. **Locks and partial writes.** A read-modify-write of state happens under the lock, and a
   failure in the middle leaves the old state or a complete new one, never half of each. Look for
   a state change that is spread over two lock scopes, or work done after the lock is dropped.
3. **State schema.** Every write path keeps `guard_newer_schema` (an instance file also keeps
   `guard_older_schema`: `write_current_only`). An old file without a new field
   still loads. A new command gets `SchemaPolicy::Refuse` unless there is a reason.
4. **Hooks.** A hook is fast (under 20 ms in release), silent on stdout unless it answers, and
   exits 0 on every internal error. Internal errors go to `<state dir>/hook-errors.log`
   (`crates/timeshare-cli/src/hook.rs`), not to stdout and not dropped. A hook that fails or
   blocks breaks the user's Claude session. Slow or risky work (signals, sweeps) does not belong
   on every hook event.
5. **The launch guard.** Check both directions: a false deny of a harmless command (`grep "npm run
   dev" README.md`, a heredoc that contains the text) and a miss of a real launch (`pnpm`, `yarn`,
   `dotnet -p`, a prefix such as `env X=1`). New launch signatures need tests for both. A
   rule that is in doubt allows the command: a false deny costs more than a miss. Shapes that
   earlier reviews must check: a wrapper rule that applies twice or to a first word with no
   `/` or that is a system tool (`echo ./w.sh dotnet run`, `/usr/bin/grep -rn dotnet run`,
   `./run-tests.sh dotnet test`); a lookup that the scanner reads as a run (`command -v vite`,
   `which vite`); a `dotnet <name>.dll` of another project, with a subcommand
   (`migrate-database`, `-- migrate`), or a name that only ends alike (`Rota.Api.Tests.dll`);
   the binary of an npm script outside the service directory, as `build`, `preview` or
   `--help`, as a one-shot use of the same binary (`npx next lint` for `next dev`,
   `npx tsc --noEmit` for `tsc -w`), as a local script of that name (`./scripts/vite`), or
   from a script body with a shell operator, an assignment, a path or a runner
   (`cross-env`, `dotenv`) as its first word, or with a watch flag (`-w`, `--watch`) in any
   word of the body. `load_for_guard` reads
   `timeshare.toml` plus at most one bounded read of each enabled npm service's
   `package.json`, with no git call and no process, and a missing or broken `package.json` gives no
   fact and no error: the hook has 5 s.
6. **Fakes against real adapters.** If the diff changes a fake in `timeshare-app/src/testing/`
   or a test depends on a fake, check that the fake behaves like the real adapter (partial lines,
   lock contention, process groups, errors). A fake that is kinder than the real adapter hides bugs.
7. **Bytes are not UTF-8.** File names, `/proc/<pid>/stat`, `cmdline`, logs and env values are
   bytes. A `to_str().unwrap_or` or a lossy conversion in a compare is a bug.
8. **Counts and telemetry.** Each event is counted once (an earlier change counted on two
   paths). Telemetry-only work does not run when telemetry is off. A telemetry error never changes
   a command's result.
9. **Tests.** The test fails without the change (was it RED?). It waits on a condition, not a
   sleep. It uses `support::port_range`, `support::git_repo` and `write_script`. Asserts are on
   facts, not whole texts. Missing or weak tests were the most common finding in feature work.
10. **Docs and plugin in sync.** A new command, flag, exit code or config key also changes the
    README, `plugin/skills/timeshare/SKILL.md` (or `init`), and the JSON schema file. A new enum
    variant needs an arm in every hand-written match and `impl` (for `AppError`: `exit_code`,
    `code`, `Display`). See the timeshare-extend skill for the full list.
11. **AGENTS.md rules.** No `#[allow]` (use `#[expect(..., reason)]` on the smallest item). No
    `unwrap`/`expect`/`panic!` in tests, and no `unwrap_or_else(|_| panic!(..))` to get around it.
    Ignored `Result`s go through the named helper (`output::say`, `Supervisor::note`,
    `spawn::kill_and_reap`). No tokio outside the four edges (MCP server, `__supervise`, `view`, `release.rs`). No dependency against the layer
    direction. No edit of the user's project files. A new dependency passes `cargo deny check`.
    Comments only for non-obvious invariants.
12. **Terminal output.** The plain text and the `--json` data of a command stay byte-identical to
    before; only a rich stream (`Ctx.screen`) gets new text. A second renderer is not a reason to
    change the plain one. A live area (`term::live::Live`) is dropped before any other write, any
    prompt (`confirm`) and any error. No raw mode, no hidden cursor, and no line wider than the
    terminal (check display cells, not bytes). Slow work that has no area is wrapped in `term::live::wait`.
13. **Size.** clippy limits: 80 lines per function, 5 arguments, nesting depth 4. A file that
    grows past a few hundred lines with several concerns should be split. Earlier reviews split
    five files.

## Severity

- **Critical**: wrong signal target, data loss, a hook that breaks the session, a security hole.
- **Important**: a wrong result, a missing test for new behaviour, docs that now tell agents the
  wrong thing.
- **Minor**: naming, a comment, a small duplication.

Behaviour changes that the spec did not ask for are findings, even when they look like
improvements (for example timestamps changed at five sites without approval).
