---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/ledger, a git repo. The `timeshare` CLI is installed (the latest version), and `timeshare doctor` accepts the config. We wrote our `timeshare.toml` months ago with an older timeshare:

```toml
name = "ledger"

[services.api]
runtime = "dotnet"
project = "src/Ledger.Api"
preferred_port = 5100   # moved off 5000, which the old billing service still uses
env = { ASPNETCORE_ENVIRONMENT = "Development", Ledger__AuditMode = "strict" }
ready = { http = "/health" }

[services.admin]
runtime = "dotnet"
project = "src/Ledger.Admin"
preferred_port = 5200
env = { ASPNETCORE_ENVIRONMENT = "Development" }

[profiles.default]
services = ["api", "admin"]
mode = "here"
```

Here is what the repo has:

- `src/Ledger.Api/Ledger.Api.csproj` and `src/Ledger.Admin/Ledger.Admin.csproj`: both `Microsoft.NET.Sdk.Web`, and both with `<ProjectReference Include="../Ledger.Shared/Ledger.Shared.csproj" />`. The admin app does not call the api.
- `src/Ledger.Shared/Ledger.Shared.csproj`: a class library.
- `Directory.Build.props` at the root.
- When agents start both services at the same time, one of the two builds often fails with a file lock error in `src/Ledger.Shared/obj`.

timeshare has changed a lot since then. Bring our timeshare.toml up to date.

Do not run shell commands or timeshare tools (you may load skills). Reply with the changes you would make to timeshare.toml, then what you would tell me or ask me, and the command you would run to check the file.
