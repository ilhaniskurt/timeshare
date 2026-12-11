---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop. It has a timeshare.toml with services `api` (dotnet, project src/Api, needs SQL Server running in docker) and `web` (npm, dir web, script dev, depends_on = ["api"], env API_URL = "{services.api.url}"). The `timeshare` CLI is installed. Session start printed only the services list: nothing runs.

The marketing landing page (web/src/pages/Landing.tsx) has a typo in the hero heading: "Shopp smarter". It's a static page, it doesn't call the API. Fix it and show me the page in the browser. My laptop is almost out of memory, so please don't spin up the backend and its database just for this.

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact commands you would run, in order, with one short reason each, and what you would tell me about the API while it is like that.
