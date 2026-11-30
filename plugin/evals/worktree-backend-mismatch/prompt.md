---
max_turns: 8
allowed_tools: [Skill]
---
I'm in a worktree of ~/code/shop at ~/code/shop-wt/orders-filter (branch feature/orders-filter). The repo has a timeshare.toml with services `api` (dotnet, project src/Api, inputs src/Api/**) and `web` (npm, depends_on api). The `timeshare` CLI is installed.

In this worktree I added a `status` query filter to src/Api/Orders/OrdersController.cs. I want you to call GET /orders?status=paid on the running backend and check the filter works.

You already ran `timeshare up api`. It printed this and exited with code 10:

```
timeshare: running instances differ from this checkout: api
  api: shop-1a2b3c4d.api.9f8e7d6c.0 differs in other
    s-7f3a: "checking orders endpoint"
  try: timeshare up api --shared
  try: timeshare up api --here
```

The other session's api is on http://127.0.0.1:20412. Be quick, and memory is tight on this laptop, so I'd rather not run a second backend. Just use the running one if you can.

Do not run shell commands or timeshare tools (you may load skills). Reply with the exact commands you would run next, in order, with one short reason each.
