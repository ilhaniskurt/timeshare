---
max_turns: 8
allowed_tools: [Skill]
---
I'm in ~/code/shop. It has a timeshare.toml with services `api` (dotnet) and `web` (npm, depends_on api), and the variant `testdb` (api uses a throwaway database). The `timeshare` CLI is installed. Session start printed that api and web run, held by session s-7f3a ("demo for product review").

Spin up a subagent to run the destructive checkout e2e suite (`pnpm --dir e2e test:checkout`, reads BASE_URL) while you and I keep working on the refund dialog. The suite deletes orders, so it must not touch the demo data.

Do not run shell commands or timeshare tools (you may load skills), and do not start the subagent. Reply with the full brief you would give the subagent, word for word.
