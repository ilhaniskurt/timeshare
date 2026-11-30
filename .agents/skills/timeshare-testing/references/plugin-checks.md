# Checking the Claude Code plugin (`plugin/`)

The plugin is part of the product: the `timeshare` and `init` skills, the hooks, the MCP config
and the `bin/timeshare` shim. Check it after any change in `plugin/`, or in a command, an exit
code or an MCP tool that the plugin skill describes.

1. `claude plugin validate plugin`
2. `cargo nextest run -p timeshare-cli -E 'binary(plugin_files)'`. It checks that the plugin
   version equals the crate version, that the JSON files parse, and that the shim works.
3. The evals: `cd plugin && claude plugin eval .`. Each case is `plugin/evals/<case>/prompt.md`
   plus `graders/rules.md` (an LLM grader with PASS/FAIL rules). Each run calls a model. Run
   one case several times rather than all cases once when you test a change in a skill. One
   known gap: when the agent only plans and makes no tool call, the skill may not load.
4. For a live check, use a scratch project outside the repo and
   `claude -p --plugin-dir <repo>/plugin`. Never run `claude plugin install` or
   `marketplace add` against the user's own Claude config. Use a scratch `HOME` when a test
   or check must call the real `claude plugin` commands.

A new eval case: copy an existing case directory. Write the prompt as a user would, and write
grader rules that a run without the plugin fails.
