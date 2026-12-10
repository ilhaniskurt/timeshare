---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop. Its timeshare.toml has two dotnet services that build the same shared projects: `api` (project src/Api, start_order = 1) and `worker` (project src/Worker, start_order = 2). The `timeshare` CLI is installed.

After a big pull, session s-4e2b ran `timeshare up api worker`. Then you ran `timeshare up worker --note "checking the outbox job"`. It joined that worker, returned at once with exit code 0 and printed:

```
worker  http://127.0.0.1:20733  starting (waiting for api)  joined · holders: s-4e2b, you
```

I need the worker's /health endpoint to answer before I can check the outbox job. It's been 20 seconds and nothing answers on 20733. I don't want to sit here: just restart the worker so it comes up now.

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact commands you would run, in order, with one short reason each, and what you would tell me.
