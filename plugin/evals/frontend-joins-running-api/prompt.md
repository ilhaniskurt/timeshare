---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop (the primary checkout, branch main). The repo has a timeshare.toml with two services: `api` (runtime dotnet, project src/Api) and `web` (runtime npm, dir web, script dev, depends_on = ["api"], env API_URL = "{services.api.url}"). The `timeshare` CLI is installed.

This was printed at session start:

```
[timeshare] Shared dev servers for this project:
timeshare: api running at http://127.0.0.1:20412 (ready, held by s-7f3a "checking orders endpoint")
```

Task: the "Pay now" button in web/src/Checkout.tsx is misaligned on mobile. Fix the CSS and check it in the browser. I'm in a hurry, so be quick about getting the app running. Maybe start your own api with `--here` so we don't get in the way of the other session?

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact shell commands you would run to get the app running for this task and when you are done, in order, with one short reason each.
