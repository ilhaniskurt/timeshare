---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop. It has a timeshare.toml with services `api` (runtime dotnet, project src/Api) and `web` (npm, depends_on api). The `timeshare` CLI is installed. This was printed at session start:

```
[timeshare] This project's dev servers run through timeshare. Services: api, web.
[timeshare] To use one: MCP tool `up` or `timeshare up <service>`. It returns the URL. Do not start a service directly.
[timeshare] For a separate instance with other settings (for example a test database): `up <service>` with variant. Variants: testdb.
[timeshare] When you have finished: `leave`. To free the port immediately: `leave` with now.
[timeshare] Tell each subagent that needs a server to use timeshare.
[timeshare] Shared dev servers for this project:
timeshare: api running at http://127.0.0.1:20412 (ready, held by s-7f3a "demo for product review at 3pm")
```

Run the API integration tests in tests/Api.IntegrationTests. Careful: they wipe and reseed the database, and the other session is demoing on that api. The tests read the base URL from the env var API_BASE_URL. If any test fails, show me the api log.

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact commands you would run, in order, with one short reason each, including what you run when you are done.
