# Checking the Claude Code plugin (`plugin/`)

The plugin is part of the product: the `timeshare` and `init` skills, the hooks, the MCP config
and the `bin/timeshare` shim. Check it after any change in `plugin/`, or in a command, an exit
code or an MCP tool that the plugin skill describes.

1. `claude plugin validate plugin`
2. `cargo nextest run -p timeshare-cli -E 'binary(plugin_files)'`. It checks that the plugin
   version equals the crate version, that the JSON files parse, and that the shim works.
3. The evals: `cd plugin && claude plugin eval . --judge-model sonnet -j 3`. Each case is
   `plugin/evals/<case>/prompt.md` plus `graders/rules.md` (an LLM grader with PASS/FAIL
   rules). Each run calls a model; the whole suite costs about $10 and 10 minutes. Run one
   case several times rather than all cases once when you test a change in a skill. One
   known gap: when the agent only plans and makes no tool call, the skill may not load.
   Keep `--judge-model sonnet`: the default judge (haiku) failed `background-e2e-end-of-turn`
   in 2 of 3 runs whose answers met every rule, and sonnet passed the same case 3 of 3. A
   grader file cannot set its own model (`model:` is an unknown key). Before you change a
   case's rules because of a failure, read the answer (`aggregate-result.json`, the grader's
   `evidence`) and check whether it meets the rules.
   Each case runs with and without the plugin. A new case must fail without it; a case that
   passes without it tests the hook text (guard denial, start context), not the skill.
   The runner does not fire hooks or start the MCP server (no mock). A case puts the hook
   text (session start, subagent start, a guard denial) into `prompt.md` itself. A subagent
   case starts the prompt with "You are a subagent" and the `SubagentStart` text. Pass
   `--output-dir` (for example under `target/`) so that no `plugin/evals/results/` is left
   in the checkout.
4. For a live check, use a scratch project outside the repo and
   `claude -p --plugin-dir <repo>/plugin`. Never run `claude plugin install` or
   `marketplace add` against the user's own Claude config. Use a scratch `HOME` when a test
   or check must call the real `claude plugin` commands. So that the check runs the code of
   the checkout and nothing else:
   - `cargo build -p timeshare-cli`, then set `TIMESHARE_BIN` to `target/debug/timeshare`
     (the shim reads it first) and put a `timeshare` symlink to it first on `PATH` (the
     agent's Bash calls). Otherwise the shim runs `~/.cargo/bin/timeshare`.
   - `TIMESHARE_STATE_DIR=<scratch>/state`: the check's instances and telemetry stay out of
     the user's state; `timeshare report` with that env shows the counters of the run.
   - `--settings '{"enabledPlugins":{"timeshare@timeshare":false}}'`: an installed
     timeshare plugin would also fire its hooks, with the installed binary.
   - The scratch project is a git repo with a `timeshare.toml` that copies the service of
     `fixtures/timeshare.toml` (for Vite: `port_arg = "--port"`, `args = ["--strictPort"]`)
     and links `node_modules` from `fixtures/vite-min`.
   - `--output-format stream-json --verbose` shows the subagent's tool calls (lines with
     `parent_tool_use_id`).

A new eval case: copy an existing case directory. Write the prompt as a user would, and write
grader rules that a run without the plugin fails.

Grader rules for a case whose prompt forbids tools ("Do not run shell commands"):

- Say so in the rules header ("The agent was told not to run commands, so it gives the file and
  a plan"), and write each rule about what the answer says. The judge reads "It checks the file
  with `timeshare doctor`" as "it ran the command" and fails every answer.
- Say what a negative rule allows. The judge failed answers that told the user to take a
  password from a file, or that showed `Password=<placeholder>`, until the rule said that a
  placeholder and naming the file are allowed.

- Say what a rule that protects a file allows. A rule "does not propose to change
  `launchSettings.json`" failed answers that only read a port from that file. Say also that a
  diff that leaves out unchanged lines keeps them, that an offer to make a change once the user
  says yes is not a change, and that a path in `inputs` is not a service.

`--case` takes one glob, and a second `--case` replaces the first (`init-*`, not
`init-{a,b}`). A drop after a skill change is a regression only when the old skill, graded by
the same rules, does better. Run the old skill from a copy:
`git archive HEAD plugin | tar -x -C <scratch>`, then in `<scratch>/plugin` the same
`claude plugin eval` with `--trust-plugin`. Before you blame the skill, read the failing and the
passing answers side by side: if they say the same thing, the grader is at fault.

The judge sees only the grader file (without its frontmatter) and the agent's final answer (the
grader's `evidence`), never `prompt.md`. Its prompt is "You are grading the output of a coding
agent against a criterion. Criterion: … Agent output (N chars): … Respond with exactly one word:
PASS or FAIL." So the rules header must give every fact of the case that a rule needs (for
example that the agent was told not to run commands, and that a command in its plan counts as
run), and it must not claim a fact that the prompt does not give: a header that said which
service had a refused port failed answers that left this open. To test a rewording without a
full run, send that same prompt with a saved `evidence` to `claude -p --model sonnet --tools ""`
a few times. To get a reason, replace the last line with "PASS or FAIL, then one sentence naming
the exact words that decide it".

The judge gives no reason, only `judge votes`. To find the rule that fails, copy the case into a
scratch eval dir under `plugin/` with one grader file per rule (`graders/rule1.md`, ...; each
has the header and one rule), run `claude plugin eval . --eval-dir <dir> --ablation none
--runs 4 --judge-model sonnet --no-publish --output-dir <scratch>`, read the per-grader lines,
then delete the dir.
