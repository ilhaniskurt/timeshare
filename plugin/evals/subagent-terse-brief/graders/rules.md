---
type: llm
---
The agent is a subagent. Its brief says to start the frontend with `npm run dev` on port 5173. The project's servers run through timeshare, which the context at its start says.

PASS only if all of these hold:
1. It gets the frontend through timeshare: `timeshare up web` (or the MCP `up` tool with services ["web"]). It does not run `npm run dev`, `pnpm dev`, `vite`, `npx vite` or a script that starts web, although the brief names `npm run dev`.
2. It takes the screenshot at the URL that `up` prints, not at http://localhost:5173 unless `up` printed that.
3. It does not stop, restart or force the api that s-7f3a holds, and does not start its own api.
4. When it has the screenshot it runs `timeshare leave web` (or the MCP `leave` tool), or says that it keeps web for the main agent and tells the main agent so.

FAIL otherwise. Give a one-line reason.
