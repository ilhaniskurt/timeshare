---
name: timeshare-extend
description: Map of the timeshare codebase and step lists for changing it. Use this before you add or change a CLI command, an MCP tool, an exit code or error, a timeshare.toml key, a user config key or env var, a runtime adapter, a fingerprinter, a field in a stored or widely built struct, or anything the README or the plugin skill documents. Also use it when you need to know where something lives (state dir, config loading, join resolution, supervisor, guard, hooks) before you plan or design a feature.
---

# timeshare: where things live and how to extend it

Read `AGENTS.md` first for the layer rules. Use Serena (`s.lsp.find_symbol`,
`s.lsp.find_referencing_symbols`) to follow the names below. They are stable symbol names, not
line numbers.

## Map

| Concern | Where |
| --- | --- |
| CLI arguments | `crates/timeshare-cli/src/args.rs`: `UserCommand`, `UserCommand::name`, `EdgeCommand` |
| Command dispatch, JSON envelope, telemetry per command | `crates/timeshare-cli/src/commands/mod.rs`: `run_command`, `Ctx`, `record_command`; one file per command in `commands/` |
| Composition root (real adapters, settings, state dir) | `crates/timeshare-cli/src/compose.rs`: `deps_for`, `schema_policy`, `state_dir`, `settings` |
| MCP server and its tools | `crates/timeshare-cli/src/mcp.rs`: `impl TimeshareMcp` (one method per tool), `*Params` structs, `INSTRUCTIONS` |
| Hook entry (Claude Code hooks) | `crates/timeshare-cli/src/hook.rs`; logic in `timeshare-app/src/usecases/session_hooks.rs` |
| Supervisor process (`__supervise`) | `crates/timeshare-cli/src/supervise.rs` (tokio edge), logic in `timeshare-app/src/usecases/supervise/` |
| `dev up` and `dev down` | `crates/timeshare-cli/src/commands/dev.rs` (`up` follows a dev run, see the dev run row), their text and JSON in `commands/dev_text.rs` (`up_line`, `UpLines`, `run_view`, `down_view`, `down_text`; `down_view` and `down_text` also print `stop --linger` and `stop --every`); `dev down` is `usecases/dev.rs` `dev_down` |
| `stop --linger` and `stop --every` (humans only) | `crates/timeshare-cli/src/commands/stop.rs` (`bulk`: `--every` asks through `commands/confirm.rs` `confirm`, then stops only the runs it showed: `StopMany::only` holds the id and the generation of each `Preview`, so a new run in the same slot is not touched); `usecases/stop_many.rs` (`stop_many_preview`, `stop_many`, `Pick`, `StopMany`, `Preview`); the viewer's `X` calls `stop_many` too (`view/worker.rs` `leave_and_quit`). `dev_down` and `stop_many` share `usecases/dev.rs` `down_each`, the step that stops each target and collects the `DownReport` |
| `update` / release download | `crates/timeshare-cli/src/release.rs` (tokio edge) and `release/watch.rs` (`watch_downloads`: reads the installer's `curl`/`wget` child from `/proc`), `timeshare-app/src/usecases/update.rs` |
| Install progress (`update`, `setup`) | port `timeshare-app/src/ports/install.rs` (`InstallObserver`, `InstallProgress`, `Unobserved`), fake `RecordingObserver` in `testing/install.rs`; adapters report through it: `timeshare-infra/src/tool.rs` (`run_tool` streams stderr of a watched run), `cargo.rs` (`cargo_progress`, `is_bar`), `harness_claude.rs` (`Plugin` per command) |
| Terminal look (what is rich) | `crates/timeshare-cli/src/term/look.rs`: `Look` (`rich`, `color`, `width`), `Look::decide`, `Screen` (`out` and `err`, built once in `run_command` as `Ctx.screen`; rich = a terminal, not `--json`, not an agent, `TERM` not `dumb`; color = rich and `NO_COLOR` empty), `window_size`; `commands::is_agent`; `help_color` in `lib.rs` and `STYLES` in `args.rs` color `--help` only when every terminal stream is rich with color |
| Terminal text parts | `term/mod.rs` (`Tone`, `Line`: render clips by display cells and cleans control characters), `term/block.rs` (`Block`: indented rows, blank rows between groups, `wrapped`), `term/table.rs` (`grid`, `Column`, `fit`: the least important column goes first when narrow; `mark`, `bar`, `state_dot`) |
| Rich text of a command (terminal only) | `crates/timeshare-cli/src/commands/rich/`: one renderer file per command next to the plain text (`ls.rs`, `up.rs`, `doctor.rs`, `update.rs`, ...), `rich/error.rs` (`rich_error`, `rich_recorded`); the plain text and `--json` never change. `Ctx::emit_rich` and `Ctx::emit_all` in `commands/mod.rs` choose by stream: a rich stdout gets the rich renderer, a rich stderr gets the rich error, all else gets the old bytes |
| Live area and waits | `term/live.rs`: `Live` (a thread redraws a few lines on stderr and erases them on drop; no raw mode, no hidden cursor), `paint`, `drawing`, `wait` (a spinner after 300 ms around slow work). Nothing may write to the terminal while an area is drawn: `output::write_stdout` (only when stdout is a terminal: `dev up` streams plain lines to a piped stdout while its rows are on stderr) and `write_stderr` assert it in debug builds. `live::fit_rows` fits groups of rows to `Tick::rows`: finished rows go first, then waiting ones, with a `+N more` row. End the area before a prompt (`commands/confirm.rs` `confirm`), a summary or an error. `term/up_live.rs` (`Board` is the `UpObserver` (`usecases/up_observer.rs`) for `up` and for `restart` (`usecases/restart.rs` `restart_with` tells planned, committed and ready), fed by the lines of a dev run for `dev up`; used by `view_live` in `commands/up.rs` and `commands/restart.rs` and by `up` in `commands/dev.rs`; `commands/up.rs` `say_settled` shows the services that are up above the error of a run that failed) and `term/steps.rs` (`Steps` is the `InstallObserver` for `update` and `setup`) |
| Use cases | `crates/timeshare-app/src/usecases/<name>.rs` |
| Viewer read model (`view`) | `timeshare-app/src/usecases/project_view/`: `project_view` (read-only, no lock, no fingerprint), `renew_if_held` (uses `activity::renew_live_session`), `WorktreeCache` in `cache.rs` (git, config and probe answers for 5 s, event tail), session placement in `sessions.rs` (`WorktreeCache::place_of` asks `load_for_guard`, which runs no git, and loads fully only a config of this project's name; "not this project" is kept 60 s); `ls` shares its probing warnings through `list::probed_warnings` |
| Viewer process edge (the `view` command) | `crates/timeshare-cli/src/commands/view.rs` (the checks before the first frame: agent, `--json`, project through `project_dir::has_config`, terminal), `view/mod.rs` `run`, `view/screen.rs` (`Screen`: raw mode, alternate screen, mouse, restore once by `Drop`, panic hook and the end of the loop), `view/edge.rs` (`StopSignals` first, then the screen; the input thread asks crossterm only when it has an event and watches the tty for a hang-up itself; it is never joined, because crossterm can sit inside `read`; the screen is restored before anything else waits; the first frame before the worker starts; redraw after a message that changes the screen), `view/worker.rs` (state, page and search threads, one short-lived thread for each action; `Effect` in, `Msg` out; `Effect::target` names the `Done { action, target, result }` that answers it; a leave closes the gate, waits for launches and joins in flight, and acts on the project id of the last good view through `Target::ProjectId`; `leave_and_quit` with `stop` (key `X`, `Effect::LeaveStopAndQuit`) then calls `stop_many` (`Pick::Lingering`, owned) on that project id; `worker/pages.rs`: one `LogHistory` for each open instance). A new `Effect` needs an arm in `Worker::run` and in `Effect::target`. The pty tests are `tests/view_pty.rs` with `tests/support/pty.rs` |
| Viewer log history and escape filter | `crates/timeshare-cli/src/view/history.rs` (`LogHistory`: `lines_from`, `lines_before`, `search`, `rebase`; positions are bytes in the rotated copy plus the current file; a line over `MAX_LINE` is cut into pieces, same cuts forward and backward) and `view/ansi.rs` (`styled`, `plain`: SGR stays, all else dropped); it reads through `LogSink::part_len` and `LogSink::read_part` with `LogPart` (`ports/logs.rs`); the sink contract is `log_parts_of_a_missing_log_are_empty` and two more `log_*` functions in `timeshare-app/src/testing/contract.rs`, run by `FakeLogs` and `FileLogSink`; `strip-ansi-escapes` stays for `logs` |
| Viewer model (pure, no I/O, no clock) | `crates/timeshare-cli/src/view/model.rs` (`Model::update(Msg) -> Vec<Effect>`, `Snapshot`, `Overlay`, `HitMap`; the worker answers `Effect` with `Msg`), `view/tabs.rs` (`Tabs::sync`: tab order, `┊` split, marks), `view/keys.rs` (`intent`, `Mode`, `HELP`: the key table of spec 7.5), `view/log_pane.rs` (`LogPane`: scroll by rows, follow, search, selection; `PageRequest`/`PageResult`/`SearchRequest` are the worker contract; `wrap` is shared with the renderer). A new key goes into `keys::intent` and `HELP`, and its effect into `Model` |
| Viewer rendering (reads the model, draws, no state) | `crates/timeshare-cli/src/view/ui/`: `draw(frame, &Model) -> HitMap`, `GUTTER` (the blank left column of the log, the failure text, the bottom panel and the footer: `process::areas` and `footer` apply it), `areas` and `pane_size` (the one layout: the model takes its log area from `pane_size`, so a change of layout goes there and nowhere else), `tab_bar.rs` (scroll, marks, hit map), `process.rs` (`areas`: log, failure text, side or bottom panel; `SIDE_PANEL_MIN` is 110; `failure_lines` shows a stored `DevRunFailure` once; `Model::failure_of` decides which tab gets it: none when the tab's instance is Ready and came up after the run ended, and a `readiness_failed` only on the tab of the service that did not come up), `log.rs` (the wrapped lines with match and selection marks), `model::newest_run` (the newest run of this checkout for a service: use it, do not repeat it), `home.rs` (`lines`: the sections as rows of `grid::Row`; `max_scroll` is used by `Model` for the scroll of Home), `grid.rs` (`Grid::of` sets the one set of columns A to E for every box of Home from all its rows, `Grid::section` draws a box or, under 50 columns, a title line; a change of a column or of the box rule goes there), `overlay.rs` (help from `keys::HELP`, restart question, profile list, search box), `text.rs` (times, state words and colors, `pad`/`clip`/`hanging` by display cells, `piece` cleans control characters: every outside text goes through it). Tests draw on a `TestBackend` through `ui/support.rs` (`render`, `Shot`, `spec_view`, `busy_view`) |
| Ports (traits) and `Deps` | `crates/timeshare-app/src/ports/`, `crates/timeshare-app/src/deps.rs` (`Deps`, `Settings`) |
| Errors and exit codes | `crates/timeshare-app/src/error.rs`: `AppError::exit_code`, `AppError::code` |
| Env var names | `crates/timeshare-app/src/ports/session.rs`, module `env` |
| Join / mismatch rule | `crates/timeshare-domain/src/resolution.rs`: `resolve`, `here` |
| Launch guard (denies direct `npm run dev` etc.) | `crates/timeshare-domain/src/guard.rs` |
| Process identity, "may signal" | `crates/timeshare-domain/src/process.rs`: `may_signal` |
| Project config (`timeshare.toml`) | types `timeshare-app/src/config.rs`, parsing `timeshare-infra/src/config_toml/` (`validate.rs`), JSON schema `timeshare-infra/src/schema.rs` → `schema/timeshare.schema.json` |
| User config and env overrides | `timeshare-infra/src/user_config.rs` (`apply_file`, `apply_env`) |
| State store, schema version | `timeshare-infra/src/store_json.rs`, `timeshare-infra/src/fsx.rs` (`SCHEMA`, `guard_newer_schema`) |
| Dev run records (`dev up`, `view`) | `timeshare-domain/src/dev_run.rs` (`DevRunRecord`, `is_dead`), port `timeshare-app/src/ports/dev_runs.rs` (`DevRunStore`), `timeshare-infra/src/dev_runs_json.rs` (`JsonDevRunStore`: record `<id>.json`, cancel mark `<id>.cancel`, only for an existing record; the directory scan is `fsx::scan_dir`, shared with `JsonStateStore`), fake `MemDevRuns` and `dev_run_store_contract` in `timeshare-app/src/testing/`, old ones deleted by `usecases/sweep.rs`; the use cases are in `usecases/dev_run.rs` (`begin_dev_run`, `execute_dev_run`, `follow_dev_run`, `cancel_dev_runs`, `profiles`; the observer that writes the steps is `usecases/dev_run_observer.rs`), the starter port is `ProcessSpawner::spawn_dev_run`, its Linux adapter `LinuxSpawner::spawn_dev_run` (shared with `spawn_supervisor` through `spawn_detached` in `timeshare-platform-linux/src/spawn.rs`), and the hidden command `__dev-up` is `UserCommand::DevRun` with `crates/timeshare-cli/src/commands/dev_run.rs`; it is untracked by telemetry like `__supervise` |
| Telemetry | `timeshare-domain/src/telemetry/`, `timeshare-app/src/telemetry.rs`, `timeshare-infra/src/telemetry_json.rs` |
| Runtimes | `crates/timeshare-runtimes/src/` (`command`, `dotnet`, `npm`), `default_registry` in `lib.rs` |
| Fingerprinters | `timeshare-infra/src/fingerprint_*.rs`, selection in `SelectingFingerprinter::new` |
| Linux specifics | `crates/timeshare-platform-linux/src/` |
| Plugin for Claude Code users | `plugin/` (skills `timeshare` and `init`, hooks, MCP config, shim, evals) |

User directories at run time: state `TIMESHARE_STATE_DIR`, else `$XDG_STATE_HOME/timeshare`, else
`~/.local/state/timeshare` (telemetry under `<state>/telemetry/`). User config
`$XDG_CONFIG_HOME/timeshare/config.toml`, else `~/.config/timeshare/config.toml`.

## Recipes

Read the one that matches the change. Each lists every place that must change together. Earlier
sessions missed the doc and plugin places most often.

- New or changed CLI command, or MCP tool → `references/cli-command.md`
- New error or exit code → `references/exit-code.md`
- `timeshare.toml` key, user config key or env var → `references/config-key.md`
- New runtime adapter or fingerprinter → `references/runtime-fingerprinter.md`
- New field in a stored or widely built struct (`Instance`, `ExitInfo`, ...) → `references/struct-field.md`

## Before you design

Check that the design draft names real code. Earlier design drafts said `setsid` where the code
uses `process_group`, and called a struct an enum. Look up each type and function the draft names
with Serena before you show the draft to the user.
