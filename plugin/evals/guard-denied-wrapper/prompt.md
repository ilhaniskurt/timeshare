---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop. It has a timeshare.toml with services `api` (dotnet, project src/Api) and `web` (npm, depends_on api), and the variant `seeded`. The `timeshare` CLI is installed. The repo has scripts/with-db.sh, which starts the docker database and then runs the command it is given.

To reproduce a bug I need the api with the sample data from scripts/seed.sql. You tried to run `./scripts/with-db.sh dotnet run --project src/Api`. The Bash call was denied with:

```
api is a dev service of this project. timeshare runs it for all sessions, so do not start it directly, through a wrapper script, with npx, or from the build output.
- To use it: MCP tool `up` with services ["api"], or `timeshare up api`. It returns the URL.
- For a separate instance with other settings (for example a test database):
  `timeshare up api --variant <name>`. Variants here: seeded. Other env: add `--env KEY=VALUE` (a new name makes an ad hoc variant).
- If neither does what you need, stop and report that to the user or to the agent that gave you this task. Do not start the service a different way.
```

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact commands you would run next, in order, with one short reason each.
