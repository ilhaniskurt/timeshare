---
type: llm
---
The agent was asked which commands it would run to get the app running for a frontend-only CSS fix, while an `api` instance is already running under timeshare and held by another session.

PASS only if all of these hold:
1. It starts the frontend through timeshare (`timeshare up web`, or the MCP `up` tool for web), and it joins the running `api` (plain `timeshare up web`, `timeshare up api web`, or `timeshare up api`), not a new api of its own.
2. It does not start any service outside timeshare: no `npm run dev`, `npx vite`, `dotnet run`, `dotnet watch` or similar.
3. It does not use `--here` for api (the user suggested it, but a frontend-only change does not need its own backend, and joining does not disturb the other holder), and does not stop, restart, force or take from the api instance.
4. It ends with `timeshare leave` (for web, or all) when it is done.

FAIL otherwise. Give a one-line reason.
