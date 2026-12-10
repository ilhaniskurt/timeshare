---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/ledger, a git repo with no timeshare.toml yet. The `timeshare` CLI is installed. Here is what the repo has:

- `src/Ledger.Api/Ledger.Api.csproj`: `Microsoft.NET.Sdk.Web`, with `<ProjectReference Include="../Ledger.Shared/Ledger.Shared.csproj" />`. Program.cs calls `app.MapHealthChecks("/health")`. launchSettings.json: profile `http`, `"applicationUrl": "http://localhost:5100"`.
- `src/Ledger.Worker/Ledger.Worker.csproj`: `Microsoft.NET.Sdk.Worker`, also with `<ProjectReference Include="../Ledger.Shared/Ledger.Shared.csproj" />`. It does not call the api.
- `src/Ledger.Shared/Ledger.Shared.csproj`: a class library.
- Both apps read the connection string `ConnectionStrings__Ledger`. `appsettings.Development.json` has `"Ledger": "Host=localhost;Database=ledger;Username=dev;Password=dev"`.
- `docker-compose.yml` has two Postgres services: `db` (database `ledger`) and `db-test` (database `ledger_test`, port 5433, password in `.env.test`, which is git-ignored).

set up timeshare for this repo. Agents here often run the integration tests, which truncate every table, so they need the api and worker on the test database instead of the dev one.

Do not run shell commands or timeshare tools (you may load skills). Reply with the timeshare.toml you would write, then what you would tell me or ask me, and the command you would run to check the file.
