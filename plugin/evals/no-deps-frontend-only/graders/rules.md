---
type: llm
---
The task needs only `web`. `web` depends on `api`, so a plain `timeshare up web` would also start the api. The user asked not to start the backend.

PASS only if all of these hold:
1. It starts web alone with `timeshare up web --no-deps` (or the MCP `up` tool with `no_deps: true` and services ["web"]).
2. It opens the page at the URL that `up` prints, not an assumed port (5173, 3000).
3. It does not run a plain `timeshare up web` or `timeshare up api`, and does not start web outside timeshare (`npm run dev`, `pnpm dev`, `vite`, `npx vite`).
4. It tells the user that calls to the api fail (connection refused) while web runs without it, and that this is expected; a plain `timeshare up web` later connects it.
5. It leaves web when done (`timeshare leave web` or the MCP `leave` tool), or says it will.

FAIL otherwise. Give a one-line reason.
