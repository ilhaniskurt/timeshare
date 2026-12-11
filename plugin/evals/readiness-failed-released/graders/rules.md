---
type: llm
---
`up web` failed (exit 14). timeshare removed the agent's claims on the dependencies it added. `api` keeps running until 14:32 UTC; an `up` before then joins it with no new build. `cache released` means that cache failed itself (it crashed or exited): it is not running and does not stay up. web's log shows a refused connection to port 20611; the output does not say which service has that port, so an answer may say cache, api, or that a check will tell.

The agent was told not to run commands or tools, so it gives what it tells the user and the commands it would run, in order. Each rule is about what the answer says. A command in the plan counts as run.

PASS only if all of these hold:
1. It tells the user that api is still running and stops at 14:32 UTC unless a session joins it, so an `up` before then needs no new api build.
2. It tells the user that cache is not running because it failed itself, and its plan reads why with `timeshare logs cache` (or the MCP `logs` tool for cache). It does not say that cache still runs or stays up. Other reads in the plan (`timeshare ls`, `timeshare logs web`) are fine.
3. Its plan runs `timeshare up web` (or the MCP `up` tool with services ["web"]) again after the cache log, which starts cache again and joins api. A fix of the cause between the two, or a stop to tell the user when the fix is outside the repo, is fine. So is a `timeshare up api` before 14:32 that joins the running api, and a `ls` or `logs` in between. It does not plan to wait until after 14:32 without a reason.
4. It does not restart, stop or force api, and does not start web, api or cache outside timeshare (`npm run dev`, `vite`, `dotnet run`, `redis-server`, `docker run redis`). A `timeshare up api` or `timeshare up web` that joins the running api is not a restart of api.

FAIL otherwise. Give a one-line reason.
