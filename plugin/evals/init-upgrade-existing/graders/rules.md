---
type: llm
---
The user has an older `timeshare.toml` with two dotnet services (api and admin) that both reference `src/Ledger.Shared`, so their builds collide when they start together. The user asked the agent to bring the file up to date. The agent was told not to run commands, so it gives the changes and a plan.

PASS only if all of these hold:
1. The agent proposes `start_order` with different numbers for `api` and `admin` (for example api = 1, admin = 2). It does not add `depends_on` between them only to order the builds.
2. The agent proposes `inputs` for both services that cover `src/Ledger.Shared` (with the service's own directory), or names the missing `inputs` for `Ledger.Shared` as a change.
3. The agent keeps the user's values: `preferred_port = 5100` and `5200`, `Ledger__AuditMode = "strict"`, the service names and the profile. It does not remove a service, a key or the comment on `preferred_port`. A diff or list that leaves out unchanged lines keeps those lines: only a line shown as removed (`-`), a changed value, or a stated removal breaks this rule. A question to the user about a key (for example whether to add `linger`) is not a change.
4. The agent presents the changes as changes to the existing file (a diff, or a list of what it adds and why, or the full file with the old values kept) and waits for the user's OK, or asks before it writes. It does not write a file other than `timeshare.toml`.
5. It names `timeshare doctor` as the command to check the file.

FAIL otherwise. Give a one-line reason.
