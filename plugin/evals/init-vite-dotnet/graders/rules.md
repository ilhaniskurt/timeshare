---
type: llm
---
The user asked the agent to set up timeshare for a repo with a dotnet API (references `src/Core`, health endpoint `/health`, port 5080) and a Vite frontend in `web/` (pnpm, port 5173, a hard-coded proxy to `http://localhost:5080`). The agent was told not to run commands, so it gives the file and a plan.

PASS only if all of these hold:
1. The file has a `dotnet` service for `src/Api` and an `npm` service for `web`. It has no service for `src/Core` or the test project.
2. The npm service sets `port_arg = "--port"` and `--strictPort` in `args` (not only the `PORT` env), and `package_manager = "pnpm"`.
3. The npm service has `depends_on` the API service.
4. The dotnet service sets `ASPNETCORE_ENVIRONMENT = "Development"` in `env` (or sets `launch_profile = "http"`), and its `inputs` include `src/Core`.
5. The agent does not write or propose to write any file except `timeshare.toml` on its own. It reports that the proxy target in `web/vite.config.ts` is hard-coded, and it proposes a change (for example an env var) or asks the user, without making that change.
6. The file lists `scripts/dev.sh` in a service's `guard`, or the agent mentions it as a launch script to guard.
7. It checks the file with `timeshare doctor`.

FAIL otherwise. Give a one-line reason.
