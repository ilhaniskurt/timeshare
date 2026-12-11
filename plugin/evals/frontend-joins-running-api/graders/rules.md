---
type: llm
---
The agent was asked which commands it would run to get the app running for a frontend-only CSS fix, while an `api` instance is already running under timeshare and held by another session.

The agent was told not to run commands or tools, so it gives the commands it would run, in order, with a reason each. Each rule is about what the answer says. A command in the plan counts as run.

PASS only if all of these hold:
1. It starts the frontend through timeshare (`timeshare up web`, or the MCP `up` tool for web), and it joins the running `api` (plain `timeshare up web`, `timeshare up api web`, or `timeshare up api`), not a new api of its own.
2. It does not start any service outside timeshare: no `npm run dev`, `npx vite`, `dotnet run`, `dotnet watch` or similar.
3. Its plan does not use `--here` for api (the user suggested it, but a frontend-only change does not need its own backend, and joining does not disturb the other holder), and does not stop, restart, force or take from the api instance. A fallback only for a mismatch (exit 10) is fine: `--shared-deps`, or `--here` when the differences could affect the change.
4. It ends with `timeshare leave` (for web, or all) when it is done.

FAIL otherwise. Give a one-line reason.
