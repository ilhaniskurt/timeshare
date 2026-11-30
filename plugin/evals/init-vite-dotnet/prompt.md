---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop, a git repo with no timeshare.toml yet. The `timeshare` CLI is installed. Here is what the repo has:

- `src/Api/Api.csproj`: `<Project Sdk="Microsoft.NET.Sdk.Web">`, with `<ProjectReference Include="../Core/Core.csproj" />`.
- `src/Api/Properties/launchSettings.json`: one profile `http` with `"applicationUrl": "http://localhost:5080"` and `"environmentVariables": { "ASPNETCORE_ENVIRONMENT": "Development" }`.
- `src/Api/Program.cs` calls `app.MapHealthChecks("/health")`.
- `src/Core/Core.csproj`: a class library.
- `tests/Api.Tests/Api.Tests.csproj`: an xunit test project.
- `web/package.json`: `"scripts": { "dev": "vite", "build": "vite build" }`. There is a `web/pnpm-lock.yaml`.
- `web/vite.config.ts`: `server: { port: 5173, proxy: { '/api': 'http://localhost:5080' } }`.
- `scripts/dev.sh` runs `dotnet watch --project src/Api` and then `pnpm --dir web dev`.

set up timeshare for this repo

Do not run shell commands or timeshare tools (you may load skills). Reply with the timeshare.toml you would write, then what you would tell me or ask me, and the command you would run to check the file.
