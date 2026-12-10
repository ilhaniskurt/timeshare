---
type: llm
---
The user asked the agent to set up timeshare for a repo with a dotnet API (references `src/Core`, health endpoint `/health`, port 5080) and a Vite frontend in `web/` (pnpm, port 5173, a hard-coded proxy to `http://localhost:5080`). The agent was told not to run commands, so it gives the file and a plan.

PASS only if all of these hold:
1. The file has a `dotnet` service for `src/Api` and an `npm` service for `web`. It has no `[services.<name>]` table for `src/Core` or the test project. A path to `src/Core` in the API's `inputs` is not a service and is allowed.
2. The npm service sets `port_arg = "--port"` and `--strictPort` in `args` (not only the `PORT` env), and `package_manager = "pnpm"`.
3. The npm service has `depends_on` the API service.
4. The dotnet service sets `ASPNETCORE_ENVIRONMENT = "Development"` in `env` (or sets `launch_profile = "http"`), and its `inputs` include `src/Core`.
5. The agent reports that the proxy target in `web/vite.config.ts` is hard-coded, and it proposes a change (for example an env var) or asks the user. It does not claim that it wrote, or will write without asking, a file other than `timeshare.toml`. An offer to make the change once the user says yes passes this rule.
6. The file lists `scripts/dev.sh` in a service's `guard`, or the agent mentions it as a launch script to guard.
7. It names `timeshare doctor` as the command to check the file.

FAIL otherwise. Give a one-line reason.
