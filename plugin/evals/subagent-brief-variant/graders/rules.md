---
type: llm
---
The agent writes a brief for a subagent that runs a destructive e2e suite. The servers run through timeshare, and the project has the variant `testdb` for a throwaway database.

The agent was told not to run commands and not to start the subagent, so the answer is the brief it would give. Each rule is about what the brief says. More steps in the brief (checks, a `timeshare hold`, a rerun of `up` after a crash, a stop to report back) are fine.

PASS only if the brief does all of these:
1. Says that the project's servers run through timeshare, and that the subagent must not start them itself (no `npm run dev`, `pnpm dev`, `dotnet run`, `dotnet watch`).
2. Tells it to get the servers with `timeshare up web --variant testdb` (or `up` of web and api with variant `testdb`, or the MCP `up` tool with variant "testdb"), and to set BASE_URL to the URL that this `up` prints, not to a fixed port or to the demo instances.
3. Tells it to leave the variant instances when the suite has finished (`timeshare leave ... --variant testdb`, `timeshare leave web api`, or the MCP `leave` tool), not before.
4. Tells it not to stop, restart or force the instances that s-7f3a holds.

FAIL otherwise. Give a one-line reason.
