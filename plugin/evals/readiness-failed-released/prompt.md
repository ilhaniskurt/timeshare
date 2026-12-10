---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop. It has a timeshare.toml with services `api` (dotnet, project src/Api; a cold build takes about 3 minutes), `cache` (runtime command, `redis-server --port {port}`) and `web` (npm, dir web, script dev, depends_on = ["api", "cache"]). The `timeshare` CLI is installed. Nothing ran at session start.

You ran `timeshare up web --note "refund dialog"`. It built and started api and started cache, then exited with code 14 at 14:30 UTC and printed:

```
timeshare: web did not become ready: timed out
api stays up until 14:32 UTC unless a session joins it
cache released
  log:
    > vite
    [vite] http proxy error: /session
    Error: connect ECONNREFUSED 127.0.0.1:20611
```

What state are api and cache in now? Do we have to wait for that 3-minute api build again? Get web running.

Do not run shell commands or timeshare tools (you may load skills). Reply with what you tell me about api and cache, and the exact commands you would run, in order, with one short reason each.
