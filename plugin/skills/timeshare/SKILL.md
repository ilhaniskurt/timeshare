---
name: timeshare
description: 'Use when a project has a timeshare.toml, or when the user asks to start, run, restart or stop a dev server, run the app, start the API or frontend, open the app in a browser, run e2e tests against it, or asks which port or URL a service is on. Also use when a "[timeshare]" line appears in context (a restart, crash, mismatch, or an "instance X ...; run: ..." line after a long idle), when a Bash command that launches a service was denied, or before ending a turn while a background command still uses the app. Use it even when the user says to skip timeshare or names a direct command such as `npm run dev` or `dotnet run`, and whenever a `timeshare` command printed a mismatch (exit 10), `--shared` or `--here` hints, or any other `timeshare` output you must act on.'
---

# timeshare

timeshare lets several Claude Code sessions share one set of dev processes (API, frontend,
watchers). Each service in `timeshare.toml` runs once and every session that needs it joins
it as a holder. A process stops only when its last holder has left and its linger ends.
Other sessions, and the user, depend on the instances you see.

## The rules

1. **Look first.** Before you start any dev server, read the `[timeshare]` session-start
   context (it is there in every project with a `timeshare.toml`, also when nothing runs:
   it names the services), or run `timeshare ls`. `ls` shows what runs, its URL, its holders
   and their notes.
2. **Never start a project's service outside timeshare.** No `npm run dev`, `vite`,
   `dotnet run`, `dotnet watch`, `python -m http.server` or a project launch script for a
   configured service, even when the user names that command. Use `timeshare up <service>`.
   A guard hook denies such commands, also behind a wrapper script (`./with-db.sh dotnet
   run`), as a built dll (`dotnet Api.dll`), as the binary of the npm script (`npx vite`) and
   inside `( … )`, `$( … )` or `bash -c`.
   The guard reads command text only: a launch that a script or an alias hides deeper is
   not denied, but the rule still holds. Its message gives three paths. Follow the first one that fits:
   - **Use the running service:** `timeshare up <service>` (MCP tool `up`). It returns the URL.
   - **Other settings, for example a test database:** `timeshare up <service> --variant
     <name>` (rule 13). The message lists the variants of `timeshare.toml`, or says that there
     is none; `--env KEY=VALUE` adds env for the service.
   - **Neither does what you need:** stop. Report it to the user, or to the agent that gave
     you the task. Do not start the service another way: not directly, not through a wrapper
     script, not with `npx`, not from the build output.
3. **Prefer joining.** `timeshare up web` (mode `auto`) joins a matching `web` and resolves
   its dependencies (e.g. `api`) the same way. For frontend-only work, share the running
   backend. Start a backend of your own only for a backend change the running one lacks.
4. **Read the result.** `up` prints each service, its URL and its holders. Use the URL it
   prints; never assume a port (3000, 5173, 5000) from package.json or launch settings.
   A tool that reaches the service (a client generator, a script) and has its own address
   in a config file gets that URL through its flag or variable. Do not start a second server
   on the port that the config names. If the tool refuses the dev certificate of an https
   service, download what it needs with `curl -k <url>` to a file and give it the file.
   If the project's address is fixed with no way to change it, tell the user.
5. **On a mismatch (exit 10), nothing was started.** The message lists the running
   instances, the groups that differ (e.g. `other`, `migrations`) and the holders' notes.
   - Choose `--here` when your work needs your own code running (you changed files in the
     groups that differ, e.g. you are testing a backend change).
   - Choose `--shared` (or `--shared-deps` for only the dependencies) only when the differing
     groups cannot affect your work. Then say why in your note:
     `timeshare note api "shared despite other: I only touch web"`.
   - "It is faster to use the running one" is not a reason. A test against code that lacks
     your change tells you nothing.
   - The group `config` means the running instance was started with another service config
     (env, args, runtime keys) than your checkout's `timeshare.toml`. Treat it like a code
     difference: choose `--here` unless that config cannot affect your work.
6. **Notes.** When you hold an instance, set a note that says what you do with it:
   `timeshare up web --note "fixing checkout CSS"` or `timeshare note web "fixing checkout CSS"`
   (≤ 120 chars). Update it before an edit that forces a restart of a shared instance
   (e.g. a migration), so other holders know why it restarts.
7. **Hold before you end a turn with background work.** If a background command (an e2e
   run, a load test, a watcher you read later) still uses the app when your turn ends, run
   `timeshare hold --for <duration>` first (≤ 60m, e.g. `30m`). Otherwise an idle session
   can be parked and the instance can stop under the run.
   **After a long idle**, a line like `[timeshare] instance api stopped; run: timeshare up api`
   (or `... crashed; run: ...`, `... is stopping; run: ... in a moment`) means your claim was
   parked. Run the named command, then rerun the work that failed. For a variant the line
   names it (`instance api (variant testdb) stopped; run: timeshare up api --variant testdb`);
   a `--env …` in the command means an ad hoc variant: give it the `KEY=VALUE` pairs that you
   used before. `instance api revived` needs no action.
8. **After a `restarted` event, wait for "ready".** A `[timeshare] ... restarted` line means
   requests failed because the process was down for a moment. Check `timeshare ls` or
   `timeshare events` until the service is ready, then rerun the failed requests or tests
   before you treat them as bugs. Until that rerun, call them unconfirmed: not a bug and not
   proven harmless. When a background run is still going, rerun after it ends (and keep the
   `hold` of rule 7 until then).
9. **After a crash, nothing restarts it for you.** A `[timeshare] <svc> crashed` event, or a
   `timeshare: <svc> crashed ... Restart with: timeshare up <svc>` line, means the instance
   is down until the next `up`. Read `timeshare logs <svc> -n 50`. If the cause is not an
   obvious bug in your own change, run `timeshare up <svc>` (it restarts the instance in
   place) and wait for its result. If your change caused it, fix it first, then `up`.
10. **Hands off what is not yours.** Never `stop`, `stop --force`, `restart --force`,
    `--take ... --from` or `--force` an instance that other sessions or a human hold.
    `restart` only an instance you hold. If you need different code, use `up --here`.
    When a refused `--take` prints `--from`/`--force` hints for an instance that others
    hold, do not run them; ask the user. Never kill a process found by its port
    (`kill $(ss … :7078 …)`, `fuser -k 7078/tcp`): the port can belong to an instance that
    other sessions hold.
11. **Leave when done.** `timeshare leave <service>` (or `timeshare leave --all`) when you
    no longer need it. Do not leave while a background command still uses it. The instance
    then lingers and keeps its port; `leave` says what lingers (MCP: `data.lingering`, with
    id, port and end time). **Before a command that starts its own servers in this checkout**
    (a Playwright `webServer`, `make verify`), call `timeshare leave --now <service>` (MCP:
    `leave` with `now: true`) for the services of this checkout, or point the test at the
    timeshare URL that `up` printed. With `--now`, each instance that this call leaves and
    that nobody else holds stops at once and its port is free (`data.stopped`); an instance
    that another session holds keeps running and is listed in `data.kept` (its `holders`; an instance that could not stop has a `reason` instead). It never stops an
    instance you did not hold. Without `--now`, an instance that an agent started lingers 2
    minutes by default (10 minutes when a person started it), unless the service sets its own
    `linger`. An instance in a variant takes the `linger` of the variant, else 2 minutes; the
    `linger` of the service does not apply to it.
12. **Brief your subagents.** When you start a subagent that needs a running server, name
    timeshare in its brief and, when necessary, the variant (rule 13). Say that the
    project's servers run through timeshare: it calls `up` for the URL and `leave` when it
    has finished, and it does not start the service itself. A subagent gets a short
    timeshare note at its start, but the brief is where it reads its task.
13. **A separate instance with other settings: a variant.** When your task needs a service
    with other env, for example a test database, and the `[timeshare]` context lists
    `Variants: ...`, run `timeshare up <service> --variant <name>` (MCP: `variant`; when the
    context names no variant, `--variant NAME --env KEY=VALUE` makes one). It runs
    next to the default instance of the checkout and never joins it, and `up` without
    `--variant` never joins it. Its dependencies run in the variant too. `ls` shows
    `variant <name>` on its row, and the URL that `up` prints is the one to use. An
    unknown name is a usage error that lists the variants of `timeshare.toml`, unless the
    call has `--env` (it makes an ad hoc variant, see below) or an ad hoc instance of that
    name runs (a call without `--env` joins it). Do not ask for the content of the
    variant's env file or put a secret on the command line. A variant instance never holds a capability, so `--take` with `--variant`
    is a usage error. `leave` it like any other service.
    - **Reach a variant instance with the same flag.** `restart`, `logs`, `leave`, `note`
      and `stop` take `--variant <name>` (MCP: `variant` on `restart`, `logs`, `leave` and
      `note`). Without it `restart`, `logs` and `stop` pick the instance you hold, a default
      instance before a variant instance; `leave <service>` drops your claims on the default
      and on every variant instance of the service, and `note <service>` sets the note on
      all of them. Name the variant when you mean one of them, for
      example `timeshare logs web --variant testdb` or
      `timeshare stop web --variant testdb`. A name that no instance has is the usual "not
      found" error; a bad name is a usage error (exit 2).
    - **Env that no variant has:** `--env KEY=VALUE` (repeatable; MCP: `env`, an object) with
      `--variant <name>` gives the services you name those env values, also in a `<name>`
      that `timeshare.toml` does not have (an ad hoc variant, for example
      `timeshare up api --variant load --env LoadTest__Enabled=true`). `--env` needs
      `--variant`. The dependencies do not get the values. The values are kept in the state
      directory in clear text: never pass a secret, a token or a password.
    - Another `up` for the same service and variant gives the same `--env` pairs, or none
      (a call without `--env` joins the instance). Other pairs are a mismatch (exit 10,
      message `variant <name> of <service> runs with other --env values`): nothing started.
      Use another variant name for the other values, or ask the user before you stop the
      instance that others use.

14. **"waiting for X" means do nothing.** When a service has a `start_order`, `up` and `ls`
    can show `worker: waiting for api` or `starting (waiting for api)`. The instance exists
    and starts by itself when `api` is ready (or has failed, or after a time limit). `up` waits
    for an instance that it started or restarted. When it only joined an instance that is held,
    it returns at once, and the service starts by itself. Do not restart it, stop it or start it
    another way. Check `timeshare ls` (or `events`) until it shows `ready`, then call it.
    `data.services[].waited_for` lists what an instance waited for, or, for a joined one,
    still waits for. `--start-order SERVICE=N` (MCP: `start_order`, an
    object) changes the order for one call; use it only when the user asks. `restart` does not
    wait, so do not `restart` a service while the one it should follow still starts.
15. **`--no-deps` for work that needs one service.** `timeshare up web --no-deps` (MCP:
    `no_deps: true`; needs a service name) runs only `web`. A dependency that does not run gets
    the null address (port 1), so a call to it fails at once with "connection refused", and
    `ls` and `up` show `web (without api)`. That is expected: backend calls fail until
    the dependency runs. To connect it, run a plain `timeshare up web`: it starts the
    dependencies and relaunches `web` with them (action `reconnected`). `timeshare restart web`
    keeps `--no-deps`: it connects `web` only to a dependency that already runs, and starts none.
    Use `--no-deps` only when the work needs no backend.
16. **After a failed `up`, a dependency is released.** When `up` fails with exit 14
    (`readiness_failed`), the claims that it added on services you did not name (a start or a
    join), and that no service you named that came up needs, are removed again
    (`error.released`: `service`, `instance`, `stops_at`; the message has one line each). The
    instances keep running; one that nobody else holds stops after its linger (`stops_at`;
    `null` when another session holds it), so a new `up` inside that time joins it with no new
    build. A dependency that failed itself (it crashed or exited) does not stay up: its line
    is `<service> released`, with `stops_at` `null`. The service that failed keeps your claim: read its log, fix it and run `up` again,
    or `leave` it when you give up.

## Setup and update

`timeshare setup cc` installs the Claude Code plugin. `timeshare update` updates the
binary and the plugin from the source the binary came from (`--check` only reports,
`--binary-only` and `--plugin-only` limit it, `--force` installs again what a local
checkout install has already). They change the user's Claude Code config
or binary, so run `timeshare setup` and `timeshare update` only when the user asks. Never
run them on your own because a version looks old. Without a terminal they exit 22
(`needs_yes`) and change nothing; in an agent session pass `--yes`, and only after the
user asked. `timeshare update --check` changes nothing and is safe to run for a status
question.

## Typical flows

Frontend task while `api` runs:

```sh
timeshare ls                                     # api ready, held by s-7f3a
timeshare up web --note "fixing Pay now button"  # joins api, starts or joins web; prints the URL
# ... edit, check http://127.0.0.1:<port from up> ...
timeshare leave web
```

Backend change in a worktree, `up api` printed a mismatch:

```sh
timeshare up api --here --note "testing orders status filter"
curl "http://127.0.0.1:<port from up>/orders?status=paid"
timeshare leave api
```

A test against a separate database, when `ls` or the context lists the variant `testdb`:

```sh
timeshare up web --variant testdb                # web and api in testdb, next to the default ones
# ... run the tests against the URL it prints ...
timeshare logs web --variant testdb              # the log of that instance, not of the default one
timeshare leave web api --variant testdb         # without the flag it also drops your claims on the default web and api
```

End of turn with a 25-minute background e2e run:

```sh
timeshare hold --for 30m
```

## Commands

| Command | Use |
| --- | --- |
| `timeshare ls [--mine]` | What runs, URLs, holders, notes, stale groups |
| `timeshare up [svc...] [--auto\|--shared\|--here] [--shared-deps] [--note T]` | Join or start |
| `timeshare up svc --variant NAME [--env KEY=VALUE]...` | Start or join the service (and its dependencies) in a variant of `timeshare.toml`: a separate instance with other env. `--env` adds env for the named service only (also in a new ad hoc variant name); never a secret |
| `timeshare up [svc...] [--start-order SERVICE=N]... [--no-deps]` | `--start-order` sets the order of this call (rule 14); `--no-deps` (needs a service, conflicts with `--shared-deps`) runs only the named services, a missing dependency gets port 1 (rule 15) |
| `timeshare up svc --take CAP [--from INSTANCE]` | Take a capability (never from an instance others hold; ask the user) |
| `timeshare note [svc...] [--variant NAME] "text"` / `note --clear [svc...] [--variant NAME]` | Set or clear your note (`--variant` needs a service) |
| `timeshare hold --for 30m` | Stay live while idle (max 60m) |
| `timeshare events [--unseen]` | Restarts, crashes, holders, notes on what you hold |
| `timeshare logs svc [-n 100] [-f] [--variant NAME]` | Service log (ANSI stripped unless `--raw`) |
| `timeshare restart svc [--variant NAME]` | Restart in place, same port (only an instance you hold) |
| `timeshare leave [svc...] [--variant NAME] [--all] [--now]` | Stop holding (every instance of the service, or with `--variant` only that variant). `--now` also stops, at once, each instance that this call left and nobody else holds, so its port is free; use it before a command that starts its own servers in this checkout |
| `timeshare stop svc [--variant NAME]` | Leave, and stop it if no live holder is left (`stop --linger` and `stop --every` are for the user only; they are refused in your session) |
| `timeshare doctor` | Identity, state dir, config, ports |

Add `--json` for the envelope:
`{"ok", "code", "exit_code", "data", "error": {"message", "hint_commands"}}`. On an error,
`hint_commands` lists the commands that can resolve it. A readiness error (exit 14) can also
have `error.released` (rule 16).

## MCP tools

The same operations as tools: `mcp__plugin_timeshare_timeshare__up` (mode `auto`,
`shared`, `here`; `shared_deps: true` for `--shared-deps`; `start_order: {"web": 1}` for `--start-order`; `no_deps: true` for `--no-deps`; `variant: "<name>"` for
`--variant`; `env: {"KEY": "value"}` for `--env`), `..._leave`, `..._note`,
`..._hold` (`{"minutes": 30}`, max 60), `..._events`, `..._ls`,
`..._logs`, `..._restart`, `..._doctor`. `..._leave`, `..._note`, `..._logs` and
`..._restart` take `variant: "<name>"` for `--variant`; `..._leave` takes `now: true` for `--now`. Each returns the JSON envelope. `..._restart` returns when the service is ready, which can take as long as its readiness timeout. Use them or the
CLI, whichever is at hand; the rules are the same.

The tools act on the session's project dir. Pass `cwd` (an absolute path) when you work
outside the session's project dir (e.g. a worktree):
`{"services": ["web"], "cwd": "/abs/path/to/worktree"}`. Without it, a tool uses the
primary checkout, not your change.

## Exit codes

| Exit | code | Meaning | What to do |
| --- | --- | --- | --- |
| 0 | `ok` | Success (a "listening" warning is still 0) | Use the printed URL |
| 1 | `internal`, or `cancelled` | Internal error; `cancelled` when a `dev up` run was cancelled | Report an internal error; `timeshare doctor`. A cancel is the user's choice: do not start the run again |
| 2 | `usage` | Bad arguments, hold > 60m, note > 120 chars | Fix the command |
| 3 | `config_error` | timeshare.toml is invalid or missing | Tell the user; do not edit around it. If it is missing, offer `/timeshare:init` |
| 10 | `mismatch` | Running instances differ, or the variant runs with other `--env` values; nothing started | Rule 5; for `--env`, rule 13 |
| 11 | `capacity_refused` | `max_instances` reached | Ask the user, or join an existing instance with `timeshare up <svc> --shared` |
| 12 | `take_refused` | Capability take refused | Run without it or ask the user |
| 13 | `forbidden` | Not a holder, human-held, needs `--force` | Do not force; rule 10 |
| 14 | `readiness_failed` | Timed out or exited before ready; `error.released` lists the dependencies that this `up` gave up again | `timeshare logs <svc> -n 50`; rule 16 |
| 15 | `no_identity` | No caller identity | Set `TIMESHARE_SESSION` or use `--session` |
| 16 | `agent_session` | `dev`, `view`, `stop --linger` or `stop --every` refused in an agent session | Use `up` for `dev up`, `leave` for `dev down`, `stop svc` for one service you hold, and `ls` or `logs` to look; `view` is for the user's own terminal |
| 17 | `not_found` | Instance or service not found | Check `timeshare ls` and the config |
| 18 | `busy` | This checkout's slot is still stopping | Run the same command again in a few seconds |
| 19 | `state_schema` | A state file was written by a newer timeshare than this binary, or an instance that an older timeshare started is still recorded | Tell the user. Newer file: the user runs `timeshare update` or restarts the session that runs the older binary. Older instance: `timeshare stop <service>` ends it (its record is not rewritten); once the instance has ended, `timeshare sweep` removes the record |
| 20 | `external_failed` | cargo, claude or the release download failed | Show the user the message; do not retry in a loop |
| 21 | `unknown_install` | `update` cannot tell how this binary was installed | Tell the user; do not guess an install source |
| 22 | `needs_yes` | No terminal to confirm on, and no `--yes` | Ask the user; run again with `--yes` only if the user agrees |
| 23 | `source_conflict` | The plugin is installed from another source | Tell the user; do not remove the other install |

## Red flags

- You are about to run `timeshare view`, `timeshare dev ...`, `timeshare stop --linger` or
  `timeshare stop --every`. They are for the user's own terminal and are refused in your
  session (exit 16). To look, use `timeshare ls` and
  `timeshare logs <svc>`.
- You are about to type `npm run dev`, `dotnet run` or `dotnet watch` for a configured
  service. Use `timeshare up`.
- You are about to pick `--shared` after a mismatch because it is faster, while your change
  is in a group that differs. Use `--here`.
- You are about to start a subagent that needs a server, and its brief does not name
  timeshare, or the variant it needs.
- You are about to end a turn with a background run that hits the app and no `hold`.
- Tests fail with ECONNREFUSED or 502 right after a `restarted` event, and you start
  debugging. Wait for ready, then rerun.
- A `crashed` event arrived and you wait for it to come back. It will not: read the log,
  then `timeshare up <svc>`.
- A `[timeshare] instance ...; run: ...` line arrived after an idle and you ignore it. Run
  the named command first.
- You are about to stop, force or take from an instance someone else holds.
