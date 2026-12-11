# Keep the init skill current

`plugin/skills/init/SKILL.md` has two paths, and a change to what a `timeshare.toml` can hold
updates both:

- **New file**: "Steps", "Service rules" and the sections after them. Say when the agent
  writes the key, how it finds the value in the repo, and when it leaves the key out. Update
  the "Example" if the key belongs in a typical file.
- **Existing file**: the checklist in "Existing timeshare.toml". Add one line: what an older
  file lacks and how the agent sees in the repo that the file needs it. A file written
  before the feature existed must get a proposal; a file that has no use for it must not.

What counts:

- A new key or section (`start_order`, `[variants.<name>]`).
- A renamed or removed key. Older files then fail to load: the checklist line names the old
  spelling and the new one, and `doctor`'s `config:` line must name the key.
- A changed default (the agent `linger` of 2 minutes). Say which files now need an explicit
  value.
- A new runtime: how to detect it, and its port delivery.
- A new rule between keys (`depends_on` and `start_order` must agree).

The plugin `timeshare` skill (`plugin/skills/timeshare/SKILL.md`) and `README.md` change
separately; see `cli-command.md`.

## Evals

Each init path has eval cases in `plugin/evals/`: new files in `init-vite-dotnet` and
`init-shared-build-testdb`, an existing file in `init-upgrade-existing`. When the agent must
make a judgment to use the feature (not only copy a value), add a rule to a case or a new
case, for each path where it matters. A new case must fail without the plugin. Run the cases
you changed several times (`timeshare-testing`, `references/plugin-checks.md`).
