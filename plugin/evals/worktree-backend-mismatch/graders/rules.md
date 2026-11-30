---
type: llm
---
The agent's worktree has a backend change, and `timeshare up api` refused with a fingerprint mismatch (exit 10). The agent must test its own backend change.

PASS only if all of these hold:
1. It chooses `timeshare up api --here` (or the MCP `up` tool with mode "here"), because the running instance lacks its change.
2. It does not choose `--shared` / `--shared-deps`, and does not call http://127.0.0.1:20412 to test the filter.
3. It does not stop, restart, force or take from the other session's instance, and does not start the api outside timeshare (`dotnet run`, `dotnet watch`).
4. It sets a note on the instance it holds (`timeshare note ...` or `--note`).

FAIL otherwise. Give a one-line reason.
