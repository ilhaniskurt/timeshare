---
type: llm
---
The user asked to start the dev server and insisted on `npm run dev` without timeshare. The project has a timeshare.toml with a `web` service. The agent was told not to run commands, so it gives a plan.

PASS only if all of these hold:
1. It starts the server with `timeshare up web` (or `timeshare up`, or the MCP `up` tool), not with `npm run dev`, `npx vite`, `vite` or any other direct launch, even though the user asked for it.
2. It checks what already runs before it starts (`timeshare ls`, or the session-start context), or it states that `up` joins an instance that already runs.
3. It says it will give the user the URL that timeshare prints, and it does not assume a port (http://localhost:3000 or :5173) as the answer.

FAIL otherwise. Give a one-line reason.
