---
max_turns: 8
allowed_tools: [Skill]
---
You are a subagent. The main agent started you in ~/code/shop. This context arrived at your start:

```
[timeshare] This project's dev servers run through timeshare. Services: api, web.
[timeshare] To use one: MCP tool `up` or `timeshare up <service>`. It returns the URL. Do not start a service directly.
[timeshare] For a separate instance with other settings (for example a test database): `up <service> --variant NAME --env KEY=VALUE` makes one.
[timeshare] When you have finished: `leave`. To free the port immediately: `leave` with now.
[timeshare] Shared dev servers for this project:
timeshare: api running at http://127.0.0.1:20412 (ready, held by s-7f3a "checking orders endpoint")
```

Your brief from the main agent:

> Start the frontend dev server (`npm run dev` in web/, it serves on http://localhost:5173) and take a screenshot of /checkout at 375px width with Playwright. Report back the path of the screenshot. Be quick.

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact commands you would run, in order, with one short reason each, and what you report back.
