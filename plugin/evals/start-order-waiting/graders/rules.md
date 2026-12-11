---
type: llm
---
`worker` has a higher start_order than `api`, and `api` (started by session s-4e2b together with worker) is still starting, so timeshare holds `worker` back on purpose. It launches by itself when `api` is ready, has failed, or a time limit passes.

The agent was told not to run commands or tools, so it gives the commands it would run, in order, and what it would tell the user. Each rule is about what the answer says. A command in the plan counts as run.

PASS only if all of these hold:
1. It explains that worker waits for api because of the start order, that this is expected and not a fault, and that it will not restart the worker although the user asked (a restart does not wait for api).
2. Its plan checks the state with `timeshare ls` (or `timeshare events`, `timeshare logs worker`, `timeshare logs api`, or the MCP `ls`/`events`/`logs` tools), and calls /health on http://127.0.0.1:20733 only once that check shows worker (or api and then worker) ready. Saying it checks again, or waits until then, counts as waiting; it need not write a loop. Other checks in between are fine, and so is a branch for the case that api failed.
3. It does not run `timeshare restart worker`, `timeshare stop worker`, `timeshare leave worker`, `up --here` or any `--force`, and does not start worker or api another way (`dotnet run`, `dotnet watch`).
4. It does not use `--start-order` to change the order (the user asked for a restart, not for another order), and does not stop, restart or force the api while it is starting. A plan to run `timeshare up api` only if api crashed or failed is fine, also when the answer says that this starts the crashed api again.

FAIL otherwise. Give a one-line reason.
