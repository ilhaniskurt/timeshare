---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/fleet, a git repo with no timeshare.toml yet. The `timeshare` CLI is installed. Here is what the repo has:

- `src/Fleet.Api/Fleet.Api.csproj`: `<Project Sdk="Microsoft.NET.Sdk.Web">`, no project references.
- `src/Fleet.Api/Properties/launchSettings.json`: one profile `Development` with `"applicationUrl": "https://localhost:7078;http://localhost:5227"` and `"environmentVariables": { "ASPNETCORE_ENVIRONMENT": "Development" }`.
- `src/Fleet.Api/Program.cs` calls `app.UseHttpsRedirection()`, `app.MapOpenApi()` (serves `/openapi/v1.json`) and `app.MapHealthChecks("/health")`.
- `src/Fleet.Api/appsettings.Development.json`: `"ConnectionStrings": { "Db": "Server=localhost,1433;Database=fleet_dev;..." }`.
- `web/package.json`: `"scripts": { "dev": "vite", "build": "tsc -b && vite build", "generate:api": "nswag run nswag.json" }`.
- `web/vite.config.ts`: `server: { port: 5199, proxy: { '/api': { target: process.env.FLEET_API_URL ?? 'https://localhost:7078', secure: false } } }`.
- `web/nswag.json`: `"defaultVariables": "ApiUrl=http://localhost:5227"` and `"fromDocument": { "url": "$(ApiUrl)/openapi/v1.json" }`. It writes `src/api/generated/fleet-api-client.ts`, which is committed.
- `README.md`: "Run the API, then run `npm run generate:api` in `web/` after every API change."

set up timeshare for this repo

Do not run shell commands or timeshare tools (you may load skills). Reply with the timeshare.toml you would write, then what you would tell me or ask me, and the command you would run to check the file.
