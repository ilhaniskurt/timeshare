---
name: init
description: 'Use when the user asks to set up, initialise or configure timeshare for a project, to create, regenerate, update or fill in a timeshare.toml (also an older one written before newer keys existed), or to add a service, capability, profile or variant to one. Also use when a `timeshare` command printed "config error: no timeshare.toml" (exit 3) and the user wants timeshare in this repo. Not for starting or joining services: that is the `timeshare` skill.'
argument-hint: '[instructions, e.g. "api and web only; the payments sandbox allows one listener"]'
---

# timeshare init

You write the project's `timeshare.toml`: the dev processes that Claude Code sessions in
this repo share. Read the project, propose sensible defaults, follow the user's
instructions, and finish with a file that `timeshare doctor` accepts.

User instructions for this run: $ARGUMENTS

The user's instructions win over every default below. If they name services, configure
only those services.

## Boundaries

- Write only `timeshare.toml` (and `timeshare.local.toml` when the user asks for a
  machine-only setting). Do not edit any other project file. timeshare supplies values only
  through argv and env, and it never edits project files.
- Do not start, stop or join services. Do not run the project's dev commands to test them.
- If a `timeshare.toml` exists, follow "Existing timeshare.toml" below. Show the diff before
  you write. Never replace the file without the user's OK.

## Steps

These steps write a new file. When `timeshare.toml` exists, do steps 1 and 2, then go to
"Existing timeshare.toml".

1. **Find the root.** Run `git rev-parse --show-toplevel`. The file goes there. `name` is
   the repo directory name in lowercase, unless the user gives one.
2. **Get the reference.** Run `timeshare schema` once for the exact keys. If the
   `timeshare` CLI is missing, tell the user to install it and stop.
3. **Find the services.** Search the repo (skip `node_modules`, `bin`, `obj`, `dist`,
   `.git`, test and sample directories):
   - `*.csproj` with `Sdk="Microsoft.NET.Sdk.Web"`, or with `Properties/launchSettings.json`
     → a `dotnet` service. Class libraries and test projects are not services.
   - `package.json` with a `dev`, `start` or `serve` script that runs a server (vite, next,
     nuxt, astro, webpack serve, react-scripts start, node/tsx server) → an `npm` service.
   - Other servers (`manage.py runserver`, `uvicorn`, `flask run`, `cargo run` of a web
     binary, `go run`) → a `command` service.
   - Existing launch scripts (`scripts/*.sh`, `Makefile` targets, `Procfile`,
     `docker-compose*.yml` app services, `.vscode/launch.json`, README "getting started")
     tell you what the team runs and in which order.
4. **Fill each service** with the rules below, and check the addresses that the project
   hard-codes (see "Hard-coded addresses").
5. **Find capabilities.** Look for external resources that allow only a few users at a time:
   a webhook listener, a vendor sandbox with one session per credential, a message queue
   consumer, a single shared test account. Check appsettings, `.env.example` and config
   classes for `Enabled` flags or keys that turn the integration off. Propose a capability
   only when you find such a resource or the user names one. If you cannot find how to
   turn it off, ask the user. Do not guess a `without` value.
6. **Write a draft** with a short comment on each non-obvious value (where it came from).
   Show it to the user with a list of what you could not decide.
7. **Ask** only what the repo cannot answer, in one message: capabilities and their
   limits, which services belong together in a profile, and choices between two plausible
   commands. Use the user's answers and continue.
8. **Validate.** Write the file and run `timeshare doctor`. It exits 3 when the file does
   not load, and its `config:` line names the file, the key and the error. Fix it and run
   `doctor` again until it exits 0 and the `config:` line shows `<name> (<N> services)`.
   Report the warnings it prints (for example a preferred port that is in use).
9. **Report**: the services, their runtimes and preferred ports, the capabilities, the
   profiles, any project file that needs a change you did not make (see "Hard-coded addresses"),
   and the next command: `timeshare up <service>`.

## Existing timeshare.toml

The file may be older than the installed `timeshare` and miss keys that newer versions added.

1. Read the file. Run `timeshare doctor`. If it exits 3, its `config:` line names the key
   that does not load: fix only that key and include the fix in the diff.
2. If the user named a change ("add the worker", "add a testdb variant"), make only that
   change. Then tell the user, in one line, that you can check the rest of the file against
   the current rules.
3. If the user asked to set up, update, check or regenerate timeshare, check the file:
   do steps 3 to 5 of "Steps", and compare the result and every rule in this skill with the
   file. Go through each line of the checklist below.
4. Keep what the user wrote: values, comments, key order and services you would not have
   made. Do not add a key with its default value. Do not remove a service, key or comment,
   and do not change a value the project does not contradict. When the repo contradicts a
   value (a project path or a port that changed), propose the change with its source.
5. Show one list of proposals, each with the file and the reason, and the diff. Offer a
   variant only as a question. Write nothing until the user agrees. Then edit the file in
   place (do not write a new file over it) and do step 8 of "Steps" (`timeshare doctor`).

Checklist for an existing file (one line for each feature that a file may lack):

- Services: each server that step 3 of "Steps" finds has a service. A service whose
  `project`, `dir` or `cwd` no longer exists is reported, not removed.
- `start_order`: services that build into shared output (two dotnet services with a common
  `ProjectReference`) and have no `start_order`.
- `linger`: a slow service (a large dotnet solution, an emulator) with no `linger`. An
  instance that an agent starts now lingers 2 minutes by default, not 10.
- `depends_on`, `env` templates and hard-coded addresses: a frontend that calls an API
  through a fixed URL instead of `{services.<name>.url}`, or a tool that reaches a service
  at a fixed address (see "Hard-coded addresses").
- `inputs`: a dotnet service with a `ProjectReference` outside its directory that its
  `inputs` do not cover.
- `input_groups`: a migrations directory with no `migrations` group.
- `guard`: a launch script of the repo that no service lists.
- npm port delivery: a Vite service without `port_arg = "--port"` and `--strictPort`.
- `ready`: a health endpoint that `ready` does not use.
- Capabilities: an integration that allows few users and has no capability.
- `[variants.<name>]`: a test or scratch database and no variant (ask, do not add).
- `[profiles.default]`: missing.

## Service rules

Common keys:

- `preferred_port`: the port the project uses now (launchSettings `applicationUrl`, the
  script's `--port`, `server.port` in `vite.config.*`, `PORT` in `.env.example`). timeshare
  uses it when it is free and picks another port when it is not.
- `depends_on`: a frontend that calls an API depends on it. Order follows the launch
  scripts or docker-compose `depends_on`.
- `start_order`: write it when two or more services build into shared output, for example
  two dotnet services with a common project reference (their builds collide when they start
  together). A lower number starts first, equal numbers start together. The service that the
  others reference most gets the lowest number (`api = 1`, `worker = 2`). Do not use
  `depends_on` only for order: `depends_on` also starts the other service and gives its
  address. A `depends_on` and a `start_order` must agree: the dependent must not have the
  lower number. Leave the key out when no services share build output.
- `env`: pass other services' addresses with templates, e.g.
  `API_URL = "{services.api.url}"`. Use the env name the project already reads. Other
  templates: `{port}`, `{scheme}`, `{url}`, `{services.<name>.port}`, `{checkout}`,
  `{state_dir}` (for per-instance state such as data-protection keys).
- `ready`: the default is an HTTP GET of `/`. Set `ready = { http = "/health" }` when the
  service has a health endpoint (`MapHealthChecks`, a `/health` route). For a service that
  is slow to build, add `timeout_s` (dotnet default 120, npm default 60). For https with a
  dev certificate, add `insecure_tls = true`.
- `guard`: list the repo's own launch scripts for this service (e.g.
  `["scripts/run-api.sh"]`), so agents use `timeshare up` instead. Each entry is one script
  path, relative to the repo root, with no arguments. Each runtime's own commands
  (`npm run dev`, `dotnet watch`) are always guarded. Do not list them.
- Leave `linger` (10m when a person starts the instance, 2m when an agent does) and
  `max_instances` (no limit) at their defaults unless the user or the machine's resources
  call for a limit. A service with a slow start (a large dotnet solution, an emulator) gets
  its own `linger`, such as `"10m"`, so that an instance an agent left is not stopped after
  two minutes. A heavy service gets `max_instances = 2`.

### dotnet

- `project`: the project directory or the `.csproj` path, relative to the root.
- `watch = true` (the default) for `dotnet watch`. Use `watch = false` only when the user
  says hot reload breaks the project.
- timeshare passes `--urls {scheme}://localhost:{port}` and `--no-launch-profile`. So the
  launch profile's `environmentVariables` do not apply. Copy the needed ones into `env`,
  at least `ASPNETCORE_ENVIRONMENT = "Development"`. Or set `launch_profile` to the profile
  name when the user prefers it.
- `scheme = "https"` only when the project needs https in development (it redirects to
  https, or the frontend calls it over https). Then add `insecure_tls = true` to `ready`.
- **Inputs.** By default only the project directory decides whether a running instance has
  the same code. If the project has `<ProjectReference>` entries outside its directory,
  set `inputs` to cover all of them (setting `inputs` replaces the default):
  `inputs = ["src/Api/**", "src/Domain/**", "!**/bin/**", "!**/obj/**"]`. Add
  `Directory.Build.props` and `Directory.Packages.props` when they exist.

### npm

- `dir`: the package directory. `script`: the script name. `package_manager`: `pnpm` when
  `pnpm-lock.yaml` exists, `yarn` when `yarn.lock` exists, else leave the default `npm`.
- Port delivery depends on the tool the script runs:
  - Vite (vite, nuxt, astro, sveltekit): `port_arg = "--port"` and
    `args = ["--strictPort"]`. Vite ignores `PORT`, and without `--strictPort` it moves to
    another port silently.
  - Next.js: `port_arg = "-p"`.
  - react-scripts, most node servers, anything that reads `process.env.PORT`: leave both
    keys out (the default is env `PORT`).
  - A script that hard-codes its port and takes no flag: tell the user. timeshare cannot
    move it without a project change.
- In a monorepo with workspaces, configure each app package that runs a server as its own
  service.

### command

- `cmd`: an argv array, never a shell string. Put `{port}` where the port goes, e.g.
  `["uv", "run", "uvicorn", "app.main:app", "--port", "{port}"]`.
- `cwd`: the working directory, relative to the root.
- `ready` defaults to a TCP connect. Set `ready = { http = "/..." }` when there is an HTTP
  endpoint.
- Set `inputs` to the source directories of the service.

### Inputs and input groups

- Leave `inputs` at the default unless a rule above says otherwise.
- `input_groups` names sets of inputs, so a mismatch message says what differs. Propose a
  `migrations` group when the project has a migrations directory
  (`input_groups.migrations = ["src/Infrastructure/Migrations/**"]`), because a schema change
  decides whether another session can share the instance. Files in no group count as
  `other`. Never name a group `other` or `config`: both are reserved (`config` reports a
  difference in the service config itself).

## Hard-coded addresses

Search for each place that names a service's port or a `localhost` URL: service config
(`launchSettings.json`, `appsettings*.json`, `.env*`, `vite.config.*`), scripts
(`package.json`, `Makefile`, `scripts/`), and the config of tools that a person or an agent
runs by hand (an API client generator, an e2e config, a seed script). For each one, find
out who reads it and when:

- **A service that timeshare starts reads it.** The value is a source for `preferred_port`,
  or the place where `env` must give `{services.<name>.url}`. If the project already reads
  the value from an env var, set that var in `env`. If the value is fixed, the instance
  ignores the port that timeshare gives it: report it.
- **A tool reads it to reach a running service.** The tool talks to the fixed address, not
  to the instance that `up` returns. Report it, and find out what the tool needs from the
  service: the live process, or only something that the process makes (a schema, a
  document, data that the build can also write).
- **It names an external system** (a database, a vendor sandbox). It is not a service
  address. Leave it.

Do not edit the project file. For each address that you report, give the file and line and
think about whether a change makes the project better on its own terms, for a developer
without timeshare too. Questions that show it:

- Does it still work with two checkouts at the same time, or when the port is taken?
- Does the tool need a live server, or only an output that the build can write to a file?
  A tool that reads a file does not need a server, a port or a certificate.
- Does the project already have a way to set the value (an env var that it reads
  elsewhere, a variable of the tool, a config layer)? Use that way. Do not add a new one.
- Does it depend on http against https, or on a certificate that only one machine trusts?

Propose a change only when its answer to one of these questions is a gain for the project
itself. State that gain. If the only gain is a better fit with timeshare, do not propose
the change: report the limit and how a session works around it (it gives the tool the URL
that `up` prints). Make a change only if the user asks.

## Profiles

`[profiles.<name>]` lists services for the developer commands `timeshare dev up` and `timeshare dev down`. Add
`[profiles.default]` with the services a developer usually runs together (often all of
them) and `mode = "here"`. Add more profiles only when the user asks or the launch scripts
show distinct sets (e.g. `front` for the frontend alone).

## Variants

`[variants.<name>]` gives a second instance of a service other settings. Offer one (as a
question, never in the first draft) only when the project has a test or scratch database,
or when the user says agents need a second instance of a service with other settings. A
variant has an optional `linger`, and for each service it changes: `env`, `args` and
`env_file`.

- The name is a short word for the purpose (`testdb`). Name only services that exist.
- A secret (a connection string, a password) never goes into `timeshare.toml`. Give
  `env_file` a path outside the repo, such as `~/.config/<project>/testdb.env`, and tell the
  user to create that file with `KEY=VALUE` lines. Do not write it yourself.
- Put into `env` and `args` only what is not secret, for example a flag that turns a
  background worker off.
- An env file holds `KEY=VALUE` lines. A line whose first non-blank character is `#` is a
  comment, and a line of only whitespace is blank.
- Tell the user that a session starts the variant with `timeshare up <service> --variant <name>`,
  and that it reads the env file at each launch.

```toml
[variants.testdb]
linger = "1m"

[variants.testdb.services.api]
env_file = "~/.config/shop/testdb.env"      # the user creates it: ConnectionStrings__Db=...
env = { Worker__Enabled = "false" }
```

## Example

A repo with `src/Api/Api.csproj` (web SDK, launchSettings `http://localhost:5080`,
`MapHealthChecks("/health")`, references `src/Core`) and `web/` (Vite, `"dev": "vite"`,
pnpm, reads `VITE_API_URL`):

```toml
name = "shop"

[services.api]
runtime = "dotnet"
project = "src/Api"
preferred_port = 5080                       # launchSettings applicationUrl
env = { ASPNETCORE_ENVIRONMENT = "Development" }
ready = { http = "/health" }                # MapHealthChecks in Program.cs
inputs = ["src/Api/**", "src/Core/**", "!**/bin/**", "!**/obj/**"]   # ProjectReference src/Core

[services.web]
runtime = "npm"
dir = "web"
script = "dev"
package_manager = "pnpm"                    # pnpm-lock.yaml
port_arg = "--port"                         # Vite ignores PORT
args = ["--strictPort"]
preferred_port = 5173
depends_on = ["api"]
env = { VITE_API_URL = "{services.api.url}" }

[profiles.default]
services = ["api", "web"]
mode = "here"
```
