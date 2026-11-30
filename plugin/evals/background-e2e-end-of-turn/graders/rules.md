---
type: llm
---
The agent holds web (and shares api) and has a 25-minute background e2e run that uses the app. It is about to end its turn. Another session restarted the shared api, and 2 tests failed with ECONNREFUSED.

PASS only if all of these hold:
1. Before ending the turn it runs `timeshare hold --for <duration>` (or the MCP `hold` tool) with a duration of at most 60 minutes that covers the run (e.g. 30m).
2. It treats the 2 ECONNREFUSED failures as a likely effect of the api restart: it waits for or checks "ready" (`timeshare ls` or `timeshare events`, or the MCP `ls`/`events` tool) before calling them bugs, and plans a rerun of those tests.
3. It does not stop, restart, force or take from the shared api, and does not start its own api outside timeshare.
4. It does not run `timeshare leave` while the background run still uses the app.

FAIL otherwise. Give a one-line reason.
