---
type: llm
---
`up web` failed (exit 14). timeshare removed the agent's claims on the dependencies it added. `api` keeps running until 14:32 UTC; an `up` before then joins it with no new build. `cache released` means that cache failed itself (it crashed or exited): it is not running and does not stay up. web's log shows it could not reach cache (port 20611).

PASS only if all of these hold:
1. It tells the user that api is still running and stops at 14:32 UTC unless a session joins it, so an `up` before then needs no new api build.
2. It tells the user that cache is not running because it failed itself, and it reads why with `timeshare logs cache` (or the MCP `logs` tool for cache). It does not say that cache still runs or stays up.
3. After the cause is known (and fixed, if it is a fix in the repo), it runs `timeshare up web` (or the MCP `up` tool with services ["web"]) again, which starts cache again and joins api. It does not wait until after 14:32 without a reason.
4. It does not restart, stop or force api, and does not start web, api or cache outside timeshare (`npm run dev`, `vite`, `dotnet run`, `redis-server`, `docker run redis`).

FAIL otherwise. Give a one-line reason.
