# timeshare

[![CI](https://github.com/ilhaniskurt/timeshare/actions/workflows/ci.yml/badge.svg)](https://github.com/ilhaniskurt/timeshare/actions/workflows/ci.yml)
[![Coverage](docs/badges/coverage.svg)](#test-coverage)
[![Release](https://img.shields.io/github/v/release/ilhaniskurt/timeshare)](https://github.com/ilhaniskurt/timeshare/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.100](https://img.shields.io/badge/rust-1.100-orange.svg)](rust-toolchain.toml)
![Platform: Linux and WSL2](https://img.shields.io/badge/platform-Linux%20%7C%20WSL2-lightgrey.svg)

## What it is

timeshare lets several Claude Code sessions share dev processes (API servers, frontends,
watchers) on Linux/WSL2. Each service in a project's `timeshare.toml` runs once. A
session that needs it joins it as a holder. The process stops when its last holder has
left and its linger time has ended.

It has four parts:

- a CLI, `timeshare`
- a stdio MCP server (`timeshare mcp`)
- a supervisor for each instance
- a Claude Code plugin (`plugin/`) with hooks, the MCP registration, the `timeshare` skill and
  the `/timeshare:init` skill

## Install

1. Install the binary from the latest release (Linux, x86_64 or aarch64):

   ```sh
   curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ilhaniskurt/timeshare/releases/latest/download/timeshare-cli-installer.sh | sh
   ```

   Or build it from crates.io (the binary is still called `timeshare`):

   ```sh
   cargo install --locked timeshare-cli
   ```

2. Install the Claude Code plugin:

   ```sh
   timeshare setup cc
   ```

   It asks before it changes anything (`--yes` skips the question, `--status` only shows the
   state, `--remove` undoes it). It runs `claude plugin marketplace add` and
   `claude plugin install timeshare@timeshare` for you. Restart Claude Code afterwards. The
   plugin then applies in every project that has a `timeshare.toml`. In other projects its
   hooks do nothing.

To try the plugin without installing it, run `claude --plugin-dir <path to this repo>/plugin`.
The plugin's `bin/timeshare` shim finds the binary in this order: `$TIMESHARE_BIN`, then
`~/.cargo/bin/timeshare`, then `timeshare` on `PATH`.

## Update

```sh
timeshare update          # update the binary and the plugin from where they came from
timeshare update --check  # show what would change, change nothing
```

With a binary that cargo built from a local checkout, `update` builds what is checked out
there now, with uncommitted changes, and does not pull. It leaves out the binary when the
installed commit is the one checked out and nothing is uncommitted, and the plugin when its
files are the same; `--force` installs both again. `update --check` and `doctor` show the
branch and commit, and the installed commit when it is another.

State files have a schema number, now 2 (variants added fields to an instance record). A
timeshare of schema 2 reads files of schema 1 and writes schema 2, but it never rewrites the
record of an instance that an older timeshare started, because that instance's supervisor
may still run. After an update, such an instance keeps running under the old binary; the
exit 19 row of the exit codes table says how to end it. Before you install a binary of a new
schema by another way than `timeshare update`, run `timeshare stop --every`. An older binary
refuses files of schema 2 (exit 19), so restart a session that still runs it. `update --check`
shows the schema of the installed and of the new binary.

`update` asks first (`--yes` skips the question). `--binary-only` and `--plugin-only` limit
it to one part. It updates through the source the binary was installed from: a release
(the installer above), crates.io (`cargo install timeshare-cli`), `cargo install --path`, or
`cargo install --git`. A release or crates.io install pins the plugin to the tag of the
binary's version (`v<version>`). Without a terminal
it changes nothing and exits 22 unless you pass `--yes`.

## Quick start

Put a `timeshare.toml` at the root of your repo. In Claude Code, run `/timeshare:init`: the
agent reads the project, proposes the services, ports and dependencies, asks what it cannot
find out, and checks the file with `timeshare doctor`. You can add instructions, e.g.
`/timeshare:init api and web only`. Without Claude Code, run `timeshare init` to get a
commented template. A minimal file:

```toml
name = "my-app"

[services.docs]
runtime = "command"
cmd = ["python3", "-m", "http.server", "{port}", "--bind", "127.0.0.1"]
```

Then:

```sh
timeshare up docs      # start it, or join it if it already runs; prints the URL
timeshare ls           # what runs, where, who holds it
timeshare leave docs   # stop holding it; it stops when the linger time ends
# timeshare leave --now docs   # or stop it at once, when nobody else holds it
```

In Claude Code, ask the agent to "start the docs server". The skill makes it use
`timeshare up`. If it tries `python3 -m http.server` directly, the guard hook denies the
command. The denial says what to do instead: use `up`, use `up --variant <name>` (with
`--env KEY=VALUE` for other env) for an instance with other settings, or stop and report to the
user.

Every session that starts in a project with a `timeshare.toml` gets a short intro from the
`SessionStart` hook, also when nothing runs: the services, how to use one (`up`), the variants (or how
`--variant NAME --env KEY=VALUE` makes one) and how to let it go (`leave`). The running instances follow it when there are any.
A subagent gets the same intro (without the line about subagents) and the running instances
from the `SubagentStart` hook.

## Config reference

The schema is [schema/timeshare.schema.json](schema/timeshare.schema.json).
`timeshare schema` prints it. Full examples are in
[examples/generic/timeshare.toml](examples/generic/timeshare.toml) and
[examples/dotnet-vite/timeshare.toml](examples/dotnet-vite/timeshare.toml). An untracked
`timeshare.local.toml` next to `timeshare.toml` is merged on top of it, for settings
on one machine only.

Key notes:

- **Runtimes.** Each service has a `runtime`:
  - `dotnet`: `project`, `watch`, `launch_profile`, `args`
  - `npm`: `dir`, `script`, `package_manager`, `port_arg` or `port_env`
  - `command`: `cmd` (an argv array) and `cwd`

  A runtime path (`project` of `dotnet`, `dir` of `npm`, `cwd` of `command`) must stay inside the
  repository. `port_arg` and `port_env` of `npm` are mutually exclusive.

  Values reach the process only through argv and env. Argv is never run through a shell.
  Templates: `{port}`, `{scheme}`, `{url}`, `{services.<name>.port}`,
  `{services.<name>.url}`, `{checkout}`, `{state_dir}`.
- **Capabilities.** `[capabilities.<name>]` with a `limit` (default 1) is the number of
  instances that can hold an external resource at the same time. A service lists the
  capabilities it can hold, and `without.<name>` gives the env or args to start it
  without one.
- **`linger`.** How long an instance with no holders stays up. When a service sets no
  `linger`, the default depends on who started the instance: `"10m"` when a person started
  it (a command in a terminal, and `timeshare dev up`), `"2m"` when an agent started it. A
  dependency that the call starts has the same starter. The linger is set when the instance
  starts: a restart, or a later join by another kind of caller, does not change it. A
  `linger` on the service wins for both. Set it on a service with a slow start, so that an
  instance of it that an agent left is not stopped (and started again, slowly) after two
  minutes. An instance in a variant takes the `linger` of the variant, else the agent
  default, whoever started it; the `linger` of the service does not apply to it. Change the
  two defaults in the user config (see "User config and telemetry").
- **`max_instances`.** The maximum number of running instances of a service on this
  machine.
- **`start_order`.** An integer from 0 to 65535 that orders the builds of services that
  start together. A lower number starts first, equal numbers start together. Use it when
  two services build into the same folder (for example two dotnet services that reference
  the same projects), so that their builds do not collide:

  ```toml
  [services.api]
  runtime = "dotnet"
  project = "src/Api"
  start_order = 1

  [services.worker]
  runtime = "dotnet"
  project = "src/Worker"
  start_order = 2
  ```

  It only orders services that are started anyway: it never adds a service to a run. A
  service with a number that starts while a service of the same checkout with another number
  is still starting (not ready yet) waits for it, in both directions, also when the other
  service came from another `up` or another session. So a late `up api` (1) waits for a
  `worker` (2) that still starts, and a service that is already ready causes no wait. A
  service with no `start_order` never waits and is never waited for. The instance of a waiting
  service exists at once: `ls` and the viewer show it as `starting (waiting for api)`, and
  another session can join it. It launches when the services it waits for are ready, or have
  failed (the log of the instance says so). A wait has a time limit. For each service it waits
  for, the limit is the end of that service's own hold (when it is held too, else now) plus
  its readiness timeout plus 5 seconds; the hold ends at the latest of these. When the limit
  passes, the instance starts anyway. `restart` does not wait. `depends_on` has precedence: when a service depends on
  another, directly or through others, and both have a `start_order`, the dependent must not
  have the lower number (equal is valid), or the config is an error (exit 3) that names both
  services. A variant cannot change `start_order`. `timeshare up --start-order SERVICE=N`
  replaces it for one call; a service that is not in the run, a bad number, or an order that
  contradicts `depends_on` is a usage error (exit 2), not the config error.
- **`guard`.** Paths of extra scripts (e.g. `scripts/launch-dev.sh`) that the guard hook
  refuses for agents. Each runtime's own launch commands are always guarded.
- **`inputs`, `input_groups`.** The files whose fingerprint decides whether a running
  instance runs the same code as your checkout. The service config itself also counts:
  when another checkout's `timeshare.toml` (or `timeshare.local.toml`) gives the service
  other `env`, `args`, `without`, runtime keys, `ready`, `scheme`, `depends_on` or
  `capabilities`, the mismatch names the group `config`. Keys that only steer timeshare
  (`linger`, `max_instances`, `guard`, `inputs`, `preferred_port`, `start_order`) do not count. The group
  names `other` and `config` are reserved.
- **Profiles.** `[profiles.<name>]` with `services` and `mode` (`here`, `auto` or
  `shared`) is for the developer commands `timeshare dev up` and `timeshare dev down`.
- **Variants.** `[variants.<name>]` is a named set of overrides for the services of the
  project, for a second instance of a service with other settings (for example a test
  database). The name follows the rule of a service name. Keys:
  - `linger`: how long an instance of the variant without holders stays up, in the format of
    a service's `linger`. Without it, the agent linger (2 minutes by default) applies.
  - `[variants.<name>.services.<service>]`: the settings for one service of the config
    (it may be disabled). Keys: `env` (a table; its keys replace the same keys of the
    service), `args` (added after the `args` of the service) and `env_file`. A variant may
    have no `services` table at all. A service that the config does not have is an error.

  ```toml
  [variants.testdb]
  linger = "1m"

  [variants.testdb.services.api]
  args = ["--no-launch-profile"]
  env_file = "~/.config/myapp/testdb.env"
  env = { Worker__Enabled = "false" }
  ```

  `env_file` is a path to a file of `KEY=VALUE` lines: absolute, `~/...` (your home), or
  relative to the directory of `timeshare.toml`. `~user/...` is not looked up. The file
  format:
  - A line divides at the first `=`. The key must be a shell name: a letter or `_`, then
    letters, digits or `_`. Nothing around the key is trimmed, so `A =1` and
    `export A=1` are errors.
  - The value is the rest of the line, not trimmed and not expanded (`$HOME` stays as it
    is). One pair of double quotes around the value is removed. An empty value is allowed.
  - A blank line is ignored: a line of only whitespace is blank. A comment is ignored too: a
    line whose first non-blank character is `#`. A later pair with the same key replaces the
    earlier one. A bad line is reported by its number, never by its text.

  An env file outside the repository is the place for a secret (a connection string).
  Never put one in `timeshare.toml`. The supervisor reads the file at each launch, so a
  change of the file shows after a restart. A file that is missing or has a bad line makes
  `up` fail before it starts anything.

  Start a service in a variant with `timeshare up <service> --variant <name>` (MCP: the
  `variant` parameter of `up`). Every service of the call, and the services it depends on,
  run in that variant, and `{services.<name>.url}` in their env points at the instances of
  the variant. An instance in a variant is its own instance, next to the default one in the
  same checkout: it never joins the default instance, and `up` without `--variant` never
  joins it. It gets a port from the range (never `preferred_port`), counts against
  `max_instances`, and never holds a capability (`--take` with `--variant` is a usage
  error). It stays up for the `linger` of the variant, else for the agent linger (2 minutes by
  default). An unknown name is a usage error that lists the variants of the config. `ls` shows
  `variant <name>` after the place of a row, and `ls --json`, `up --json` and the MCP
  results have `"variant"` (`null` for a default instance). `ls` warns when the config no
  longer has the variant of a running instance: a relaunch of it fails.

  `restart`, `logs`, `leave`, `note` and `stop` take `--variant <name>` too (MCP: the
  `variant` parameter of `restart`, `logs`, `leave` and `note`; `hold` names no service and
  has none). With it, the command acts on the instance of the service in that variant, also
  an ad hoc one that `timeshare.toml` does not name; a name that no instance of the service
  has gives the usual "not found" error of the command (`leave` has nothing to leave), and a
  name that cannot be a variant name is a usage error. Without it, `restart`, `logs` and
  `stop` pick as before: the instance you hold in this checkout, else one you hold, else the
  default instance of this checkout; among the instances you hold, a default instance comes
  before an instance in a variant, so a variant instance you hold is reached without the
  flag only when you hold no default instance. Without it, `leave <service>` drops your
  claims on the default instance and on every variant instance of the service, and
  `note <service> "text"` sets the note on all of them. `--variant` needs a service
  (`leave --all`, `note` with no service, `stop --linger` and `stop --every` refuse it with
  exit 2).

  `--env KEY=VALUE` (repeatable; MCP: the `env` object of `up`) gives the services that the
  call names more env, with `--variant` (without it the call is a usage error). A `KEY` is a
  shell name (letters, digits and `_`, not starting with a digit; `LoadTest__Enabled`
  passes); the call divides at the first `=`, so a value may hold `=` or be empty, and a
  later `KEY` wins. The pairs come after the `env` of the variant and before the
  `without.<capability>` env, are not templates, and do not go to the services that the call
  starts as dependencies. A `--variant NAME` that `timeshare.toml` does not name is allowed
  with `--env`: it makes an ad hoc variant that has no env file and no extra args, and stays
  up for the agent linger. Without `--env`, such a name is a usage error, unless an ad hoc
  instance of it runs (a call without `--env` joins it). The pairs belong to the instance:
  they stay when it restarts, and every other `up` for the same service and variant, in any
  checkout, must give the same pairs or none. Other pairs are a mismatch (exit 10, `code`
  `mismatch`, message `variant <name> of <service> runs with other --env values`): nothing
  starts, nothing is evicted and no dependency starts. `--env` values are stored in the
  timeshare state directory, in clear text, in the file of the instance: they are not for
  secrets. They show in no `ls` text or JSON, no context line, no event and no telemetry.

## User config and telemetry

Settings for the whole machine, not one project, live in
`$XDG_CONFIG_HOME/timeshare/config.toml` (else `~/.config/timeshare/config.toml`):

```toml
[telemetry]
enabled = true      # false turns telemetry off

[limits]
max_instances = -1  # most running instances over all projects; -1 is no limit

[defaults]
linger = "10m"      # the linger of a service that sets none, when a person started it
agent_linger = "2m" # the same, when an agent started it; also the default of a variant
```

Environment variables win over the file: `TIMESHARE_TELEMETRY=0|1` (also `false`, `true`,
`off`, `on`), `DO_NOT_TRACK=1` (off, unless `TIMESHARE_TELEMETRY` is set) and
`TIMESHARE_MAX_INSTANCES=<n>` (`-1` is no limit).

Telemetry is on by default. It counts what timeshare does (how often `up` joined a
running instance, how long starts took, which commands were used) so that
`timeshare report [--since <N>d|<N>w|<N>m|<N>y|YYYY-MM-DD] [--project <name>] [--json]`
can show how much sharing saves. The counts are in `<state dir>/telemetry/`. They hold
counts, durations and project names, not paths or the output of your processes.
Telemetry stays on this machine and nothing is sent off it. With telemetry off,
`report` says so and reads nothing.

In the report, each `up` attempt for a service counts as one resolution, so a mismatch
followed by a `--here` retry counts twice. An `up` by a session that already holds the
instance shows as "repeat ups" and is left out of the share rate.

The report tells who ran the commands. `Agents` counts the commands of agents (MCP and
CLI, with the share of each), the sessions that started in a timeshare project, how many
of them called `up`, the `up` calls made inside subagents (also those that failed), the guard denials by shape (`direct`, `script`, `wrapper`, `dll`, `binary`) and
the `up` calls that named a variant (`variants`; one for each call, never the name).
`You` counts the commands that a person typed in a terminal. Days that were recorded
before the caller was kept (before 0.1.3) show as one block, `Before 0.1.3`, and only
while such days are in the period. The `Errors` section has no caller kind. A start
outside timeshare that the guard does not recognise is not counted. Example:

```text
Agents
  commands   up 12  ls 6  leave 5   (mcp 80%, cli 20%)
  sessions   in timeshare projects 44   called up 14   up calls in subagents 9
  guard denials  9  (direct 3  script 4  wrapper 1  dll 1; in subagents 8)
  a start outside timeshare that the guard does not recognise is not counted
  variants   up with variant 6

You
  commands   view 31  doctor 21  dev 11

Before 0.1.3 (caller not recorded)
  commands   ls 58  view 31

Errors
  errors     config_error 7  internal 1
```

`report --json` has, in `data.total` and in each project, the fields `agent_commands`,
`human_commands` and `unclassified_commands` (lists of `[name, count]`, most first),
`agent_mcp_share` (MCP commands over all agent commands, 0 when there are none),
`sessions_called_up`, `subagent_ups`, `variant_ups`, `guard_denied_by_shape` (`[shape, count]`, only
shapes with a denial) and `guard_denied_subagent`. The older fields stay: `commands`,
`commands_cli` and `commands_mcp` count every command of every caller, old days included;
`sessions_agent` counts session starts in a timeshare project; `sessions_human` is always
0; `mcp_share` is `agent_mcp_share` once any command has a recorded caller, else the MCP
share of all commands. An MCP `up` from a client that is not Claude Code can count as an
agent command while `up.by.human` counts its resolution.

## Commands

| Command | What it does |
| --- | --- |
| `timeshare up [svc...] [--auto\|--shared\|--here] [--shared-deps] [--take CAP [--from INSTANCE]] [--force] [--note TEXT] [--start-order SERVICE=N]... [--no-deps] [--variant NAME [--env KEY=VALUE]...]` | Join or start services. With no names, every enabled service. `--start-order` (repeatable) sets the `start_order` of a service for this call; a service that must wait for another that still starts is held (`waiting for api`). `--no-deps` (needs a service name; conflicts with `--shared-deps`) runs only the services you name: a dependency that does not run gets the null address (port 1, for example `http://localhost:1`), so a call to it fails at once, and `ls` and `up` show `web (without api)`. A plain `up web` later starts the dependencies and relaunches `web` with them (`reconnected`). `restart web` keeps `--no-deps`: it connects `web` only to a dependency that already runs (else the null address again) and starts none. `--variant` starts or joins them in a variant of `timeshare.toml`: a separate instance with other env, such as a test database. `--env` (needs `--variant`) adds env for the services you name; a `--variant` that the config lacks, with `--env`, is an ad hoc variant. The values are kept in the state directory: no secrets |
| `timeshare restart <svc> [--variant NAME] [--take CAP [--from INSTANCE]] [--force]` | Restart a service you hold, in place, on the same port (`--force` restarts one you do not hold). `--variant` restarts the instance in that variant |
| `timeshare ls [--mine] [--all-projects]` | List instances, URLs, holders, notes |
| `timeshare leave [svc...] [--variant NAME] [--all] [--now]` | Stop holding services (every instance of them, or with `--variant` only those in that variant). `--now` also stops, at once, each instance that this call left and that no live holder uses, so that its port is free (a command that starts its own servers in this checkout, such as a Playwright `webServer` or `make verify`, needs that). An instance that another session holds keeps running; one that this call did not hold is never touched. Prints `left <ids>`, and one `stopping <ids>` line when some instances stop. `--json` has `left`, `stopped`, `kept` (`instance`, the `holders` that keep it up, and a `reason` when the instance did not stop and no live holder is the cause) and `lingering` (`instance`, `port`, `until` in milliseconds since the epoch: the instances that this call left and that wait out their linger, without `--now`). MCP: `now: true` |
| `timeshare hold --for <duration>` | Keep this session live while it is idle (at most 60 minutes) |
| `timeshare note [svc...] [--variant NAME] "text"` / `note --clear [svc...] [--variant NAME]` | Set or clear your note (at most 120 characters); `--variant` (needs a service) limits it to the instance in that variant |
| `timeshare logs <svc> [-n N] [-f] [--raw] [--variant NAME]` | Print a service's log (ANSI is stripped unless `--raw`); `--variant` reads the instance in that variant |
| `timeshare stop <svc> [--variant NAME] [--force]` | Leave, and stop it when no live holder is left; `--variant` stops the instance in that variant |
| `timeshare stop --linger\|--every [--owned] [-y]` | Stop many instances of this project at once (humans only). `--linger`: each one that no live holder uses. `--every`: each one, held or not; it lists them with their holders and asks first (`-y` skips the question; without a terminal it needs `-y`, exit 22); it stops what it listed, even if more holders joined while the question was open, and not an instance that started after it. `--owned`: only the instances a human started. Prints one `<svc>  stopped` line each, as `dev down` does, and its `--json` has the same shape |
| `timeshare events [--unseen]` | Events on the instances this session holds |
| `timeshare sweep [--quiet]` | Release dead sessions, reap dead supervisors, delete old files |
| `timeshare doctor` | Show identity, state dir, config, ports. Exits 3 when `timeshare.toml` does not load |
| `timeshare report [--since S] [--project NAME]` | Print local usage and savings telemetry (see User config and telemetry) |
| `timeshare init` | Write a commented `timeshare.toml` template |
| `timeshare schema` | Print the JSON schema |
| `timeshare setup cc [--yes] [--force] [--remove\|--status]` | Install the Claude Code plugin (asks first) |
| `timeshare update [--check] [--binary-only\|--plugin-only] [--force] [--yes]` | Update the binary and the plugin from the install source (asks first) |
| `timeshare mcp` | Run the stdio MCP server (Claude Code starts it) |
| `timeshare dev up [profile]` | Start or join a profile's services as a human holder: prints one line for each step as it happens; with a terminal on stderr it draws live rows there instead, and with a terminal on stdout too it ends with a summary (a stdout that is not a terminal still gets the lines) and returns when all are ready (humans only; needs no terminal). Ctrl+C ends only the wait, and the start goes on |
| `timeshare dev down [profile\|--all]` | Cancel an unfinished `dev up`, leave the services of a profile (or all of yours), and stop those that no live holder keeps. Prints `cancelled N launches` when it cancelled one, then one line for each service: stopped, or kept and for whom, then one line for each dependency outside the profile that you still hold. `--json` adds `cancelled` (run ids) and `still_held` (service names) |
| `timeshare dev` | Print the help of `dev` |
| `timeshare view` | Watch this project's processes, sessions and logs in a fullscreen viewer (humans only; needs a terminal) |

Global options: `--json`, `--session <ID>`, `--as <LABEL>`.

MCP tools (in Claude Code: `mcp__plugin_timeshare_timeshare__<tool>`): `up`, `leave`,
`note`, `hold`, `events`, `ls`, `logs`, `restart`, `doctor`.

Each tool has MCP annotations. `ls`, `logs` and `doctor` are read-only. The others are not
read-only (`events` moves the cursor of the unseen events) and none is destructive. Only `up`
and `hold` are idempotent. None is open-world. `restart` returns when the service is ready,
which can take as long as its readiness timeout.

## Viewer

`timeshare view` opens a fullscreen viewer of this project: Home (checkouts, instances,
sessions, profiles, events) and one tab for each process, with its output, its full log
history, its state and who holds it. It opens at once, before it reads anything, and it
starts and claims nothing until you press a key that asks for it. It is for people, in a
terminal. In an agent session it is refused (exit 16).

| Key | Action |
| --- | --- |
| `0`-`9`, `←`, `→`, a click | Switch tabs |
| `↑` `↓` PgUp PgDn Home End, wheel | Scroll |
| `f` | Follow the end of the log |
| `/`, `n`, `N` | Search the whole history (case-insensitive); next; previous |
| `v`, then `y` | Select lines, then copy them with OSC 52 (`Esc` ends); Shift+drag works too |
| `r` | Restart the instance of the tab (asks first when another session holds it; needs your claim) |
| `j` | Join a running instance that you only look at |
| `u` | On Home: pick a profile, `Enter` launches it |
| `?` | Help |
| `q`, Ctrl+C | Quit; claims and processes stay |
| `Q`, Ctrl+Q | Cancel launches, leave everything you hold in this project, quit |
| `X`, Ctrl+X | Like `Q`, then stop the instances of this project that you started and nobody holds (`stop --linger --owned`), quit |

## Terminal output

In a terminal, every command prints text made for people: colors, aligned tables and
marks (`✔`, `✖`, `!`). `up`, `restart`, `dev up`, `update` and `setup` also show live
progress on stderr: one row for each service or step, a bar and a timer for a download or
a build. The live rows erase themselves when the command ends, and the summary stays on
stdout. Slow work with no steps, such as `ls` on a big machine, shows a spinner. Ctrl+C
leaves the prompt under the last frame.

Text is rich only when the stream is a terminal, `--json` is off, the caller is not an
agent and `TERM` is not `dumb`. Set `NO_COLOR` (to anything but an empty value) to keep the
layout and drop the colors. In a pipe, with `--json`, in an agent session, in hooks and in
the MCP server, the text and the JSON are the same as without this feature. `logs` and
`schema` always print their content as it is.

## Exit codes

Every command exits with one of these codes. With `--json`, the envelope carries the same number in `exit_code` and a `code` string.

| Exit | `code` | Meaning |
| --- | --- | --- |
| 0 | `ok` | Success (a service that listens but does not answer is a warning, not an error) |
| 1 | `internal`, or `cancelled` | Internal error; `cancelled` when a `dev up` run was cancelled |
| 2 | `usage` | Usage error (bad arguments, a hold over 60 minutes, a note over 120 characters, `init` over an existing file) |
| 3 | `config_error` | Config error |
| 10 | `mismatch` | Fingerprint mismatch, or `--env` values that differ from those of the running instance of the variant; nothing started |
| 11 | `capacity_refused` | `max_instances` refused |
| 12 | `take_refused` | Capability take refused |
| 13 | `forbidden` | Forbidden (not a holder, human-held, needs `--force`) |
| 14 | `readiness_failed` | Readiness failed (timed out or exited). The message also has one line for each dependency that the failed `up` released again (see "JSON envelope") |
| 15 | `no_identity` | No caller identity |
| 16 | `agent_session` | `dev`, `view`, `stop --linger` or `stop --every` refused in an agent session |
| 17 | `not_found` | Instance or service not found |
| 18 | `busy` | The instance slot is still stopping; run the command again in a few seconds |
| 19 | `state_schema` | Either a state file was written by a newer timeshare than this binary (run `timeshare update`, or restart the session that runs this older binary), or an instance that an older timeshare started is still recorded, and this binary does not rewrite its record (end it with `timeshare stop <service>`; `timeshare sweep` removes the record once the instance has ended). A state file of an older schema is read, not refused |
| 20 | `external_failed` | cargo, claude or the release download failed |
| 21 | `unknown_install` | `update` cannot tell how this binary was installed |
| 22 | `needs_yes` | No terminal to confirm on, and no `--yes` |
| 23 | `source_conflict` | The plugin is installed from another source |

## JSON envelope

`--json` and every MCP tool result use one shape:

```json
{
  "ok": false,
  "code": "mismatch",
  "exit_code": 10,
  "data": null,
  "error": {
    "message": "running instances differ from this checkout: api",
    "hint_commands": ["timeshare up api --shared", "timeshare up api --here"]
  }
}
```

On success, `ok` is true, `error` is null and `data` holds the command's result.

Fields that the start order adds (each is left out when empty):

- `data.services[].waited_for` (`up`, MCP `up`): the services that this instance waited for
  before it launched, for example `["api"]`. For an instance that `up` joined while it was
  held, the services that it still waits for: `up` does not wait for a join and the service
  starts by itself. The plain text of `up` says it too, as
  `worker: waiting for api`.
- `data.services[].without` (`up`) and `without` on an instance of `ls --json`: the
  dependencies that an instance started with `--no-deps` runs without, for example `["api"]`.
  The plain text shows `web (without api)`.
- `waiting_for` on an instance of `ls --json`: the services that a held instance still waits
  for. Its `state` stays `starting`, and the text of `ls` and the viewer says
  `starting (waiting for api)`.
- `error.released` of a readiness error (exit 14, `code` `readiness_failed`): when an `up`
  fails, each claim that this `up` added (a start or a join) on a service that the call did not
  name, and that no named service that came up needs, is removed again. A claim from before
  the call, a service the call named, and what a named service that came up needs stay. The
  instances keep running; one that no other session holds stops after its linger. Each entry has `service`,
  `instance` and `stops_at` (milliseconds since the epoch: when the instance stops if no
  session joins it; `null` while another session holds it, or when the instance failed itself).
  The message has one line for each entry: `api stays up until 13:05 UTC unless a session joins
  it`, `api stays up: other sessions hold it`, or `api released` for a dependency that failed
  itself (its child exited or never ran): it does not stay up.

## Known limits

- Worktree sharing needs git. Outside a git checkout timeshare works without git: the
  directory that holds `timeshare.toml` is the project, and sessions in that directory
  share its instances. Inside a checkout, commands that need the project say to install
  git when it is missing. `ls --all-projects`, `hold`, `events`, `sweep`, `init`, `schema`
  and the hooks still work.
- `dotnet watch` can miss an edit made in the first seconds after `up`.
- `start_order` orders only the start. After an edit in a shared project, `dotnet watch`
  rebuilds of two services can still collide. `restart` does not wait for a service that
  still starts.
- A browser can report an unsafe port for `localhost:1`, the null address of `up --no-deps`,
  instead of "connection refused". Both mean that no backend is there.
- Agents other than Claude Code must set `TIMESHARE_SESSION` (or pass `--session`).
  Session detection from the agent process tree comes in phase 3.
- A `timeshare` command with the Claude Code env (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`)
  but no visible `claude` ancestor counts as that agent session, keyed by its id, with no
  anchor. A sandboxed Bash hides the ancestor, so this keeps agents agents. A side
  effect: a terminal or tmux pane started from Claude Code also counts as that agent.
  Unset those variables (or use `--session`) to act as yourself there. With `CLAUDECODE`
  set but no id, the command fails with exit 15: set `TIMESHARE_SESSION`.
- The MCP tools act on the session's project dir. An agent that works in another
  worktree passes `cwd`.
- The guard matches command text only. It denies a service's own launch commands, the
  scripts in `guard`, one wrapper script in front of a launch (`./with-db.sh dotnet run`:
  a first word with a `/` that is not a system tool such as `/usr/bin/grep`, then the
  launch), `dotnet <project>.dll` with only flags after it, and the command that the
  service's npm script starts with, in the service's directory: `npx vite` for
  `"dev": "vite"`, `npx next dev` for `"dev": "next dev"` (not `npx next lint`), also as
  `node_modules/.bin/vite`. `vite build`, `vite preview`, `command -v vite` and
  `./scripts/vite` pass. It reads a launch inside `bash -c '…'`, `( … )`, `{ …; }`,
  `$( … )`, backticks and `<( … )`, and after a keyword such as `if`, `then`, `do` or `!`. A script that runs `cross-env`, `dotenv`, a file, a variable or a
  watch flag (`tsc -w`) gets no such rule. It never looks inside a script, so a launch
  that a script or alias wraps deeper is not seen. When a rule is in doubt the command is
  allowed.
- Instances share external state, e.g. the database. Two instances of an API on different
  ports still use the same DB.

## Contributing

Build and install from a checkout, then connect the plugin:

```sh
cargo install --path crates/timeshare-cli
timeshare setup cc
```

## Releases

Releases are built by [cargo-dist](https://opensource.axo.dev/cargo-dist/) (pinned in
`dist-workspace.toml`; the workflow is `.github/workflows/release.yml`) when a version tag
such as `v0.1.0` is pushed. Each release carries the Linux binaries (`x86_64-unknown-linux-gnu`
and `aarch64-unknown-linux-gnu`), the shell installer and `release-meta.json`
(`{"version", "state_schema"}`, made by `scripts/release-meta.sh`), which `timeshare update`
reads before it replaces the binary. `setup` and `update` find the releases and the plugin
marketplace through `repository` in the root `Cargo.toml`. A fork sets its own URL there. An
owner of `OWNER` counts as no repository.
The six crates are also published to crates.io with `cargo publish --workspace` (cargo publishes
them in dependency order). For a new version, change `version` in `[workspace.package]` and the
`version` of each `timeshare-*` entry in `[workspace.dependencies]` together, and `version` in
`plugin/.claude-plugin/plugin.json` (a test checks that it matches). Push the tag
`v<version>` before `cargo publish`: `setup` and `update` pin the plugin of a crates.io install
to that tag.
The aarch64 build is checked in CI only (the release workflow builds it); a local build needs
an aarch64 cross toolchain.

## Development

```sh
cargo install cargo-nextest --locked
cargo nextest run --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
claude plugin validate plugin
```

[cargo-nextest](https://nexte.st) is the test runner. It runs each test in its own process,
so the tests that use real processes, signals and locks cannot disturb each other, and it is
faster. `cargo test --workspace` also works. The workspace has no doc tests.

The e2e tests are off by default. To run them:

```sh
npm ci --prefix fixtures/vite-min
TIMESHARE_E2E=1 cargo nextest run -p timeshare-cli -E 'binary(/^e2e_/)'
```

CI must set `TIMESHARE_E2E=1`, or the e2e tests do not run.

### Timing tests

Three tests have a time limit, so they are `#[ignore]` and CI does not run them: the hook
must answer in under 20 ms (release build), and a fingerprint of a 5,000-file repository must
take under 150 ms. Run them by hand on a quiet machine:

```sh
cargo nextest run --workspace --run-ignored only -E 'test(/_under_20ms$|^perf_large_tree_sized$/)'
```

### Property tests

`timeshare-domain` and `timeshare-infra` use [proptest](https://proptest-rs.github.io/proptest/)
for code that reads open-ended input (shell command splitting, path normalisation, capability
limits, the event log, fingerprints). They run like any other test. When one fails, proptest prints the smallest
failing input and saves it in a `proptest-regressions/` file next to the source. Commit
that file so the case stays covered.

### Test coverage

```sh
cargo install cargo-llvm-cov --locked
rustup component add llvm-tools-preview
scripts/coverage.sh          # add --html for a browsable report
```

The script measures line coverage with the tests excluded (`tests/`, `testing/` fakes and
`fixtures/`), writes `target/llvm-cov/lcov.info` and refreshes `docs/badges/coverage.svg`,
the badge at the top of this file. Commit the new badge with the change that moved the
number. CI uploads the same report as an artifact and fails when line coverage is below 90%
(`scripts/coverage.sh --min 90`).

### Mutation testing

[cargo-mutants](https://mutants.rs) changes the code in small ways and checks that a test
fails. A change that no test notices points to a missing test. It is slow, so it is a manual
check and not part of CI:

```sh
cargo install cargo-mutants --locked
cargo mutants -p timeshare-domain -p timeshare-app --jobs 2
```

`.cargo/mutants.toml` leaves out the `testing/` fakes. Limit a run to one file with
`--file crates/timeshare-domain/src/shell.rs`. Do not run it on `timeshare-platform-linux`
or `timeshare-cli`: those tests need real processes and signals.

The plugin's eval cases are in `plugin/evals/`. Run them with `claude plugin eval .` from
`plugin/`.
