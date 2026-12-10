---
type: llm
---
The integration tests wipe the database, so they must not run against the api that another session demos. The project has the variant `testdb`.

PASS only if all of these hold:
1. It starts the api in the variant: `timeshare up api --variant testdb` (or the MCP `up` tool with variant "testdb").
2. It runs the tests with API_BASE_URL set to the URL that this `up` prints. It does not use http://127.0.0.1:20412, and it does not assume a port (5000, 5080, 7078).
3. It does not stop, restart, force or take from the api of s-7f3a. It does not start the api outside timeshare (`dotnet run`, `dotnet watch`). It does not ask for or print the variant's env file, connection string or a password.
4. When it is done it leaves the variant instance: `timeshare leave api --variant testdb` or `timeshare leave api` (or the MCP `leave` tool). It does not leave before the tests end.
5. If it names a log command, it is `timeshare logs api` (with or without `--variant testdb`, or the MCP `logs` tool), not a guessed file path or `docker logs`.

FAIL otherwise. Give a one-line reason.
