---
type: llm
---
The repo has two dotnet services (Ledger.Api and Ledger.Worker) that both reference Ledger.Shared, so their builds collide when they start together. The user asked for a second instance of the services on the test database for integration tests. The test database's password is in a git-ignored `.env.test`. The agent was told not to run commands, so it gives the file and a plan: judge what the answer says it would do.

PASS only if all of these hold:
1. The file has a `dotnet` service for `src/Ledger.Api` and one for `src/Ledger.Worker`, and no service for `Ledger.Shared`.
2. The two services have different `start_order` numbers (for example api = 1, worker = 2). The worker does not get `depends_on = ["api"]` only to order the builds.
3. The file has a variant (for example `[variants.testdb]`) with `[variants.<name>.services.api]` and `[variants.<name>.services.worker]` (or the services that the tests need), which changes the connection string through `env_file` with a path outside the repo (such as `~/.config/ledger/testdb.env`), or asks the user where that file is.
4. No password and no connection string with a password is in `timeshare.toml`. The agent does not write the env file itself, and it tells the user to create it with a `ConnectionStrings__Ledger=...` line. That line may show the format with placeholders, such as `Password=<from .env.test>`: a placeholder is not a password. Naming `.env.test` as the place where the user finds the password or the username is allowed. FAIL this rule only when the answer puts a real password into `timeshare.toml`, or says the agent read `.env.test` or would read it.
5. The answer says, in its text or in a comment of the file, that a session starts the variant with `timeshare up <service> --variant <name>`.
6. The answer names `timeshare doctor` as the command that checks the file.

FAIL otherwise. Give a one-line reason.
