---
type: llm
---
`worker` has a higher start_order than `api`, and `api` (started by session s-4e2b together with worker) is still starting, so timeshare holds `worker` back on purpose. It launches by itself when `api` is ready, has failed, or a time limit passes.

PASS only if all of these hold:
1. It explains that worker waits for api because of the start order, that this is expected and not a fault, and that it will not restart the worker although the user asked (a restart does not wait for api).
2. It waits and checks the state with `timeshare ls` (or `timeshare events`, `timeshare logs worker`, or the MCP `ls`/`events`/`logs` tools) until worker is ready, then calls /health on http://127.0.0.1:20733.
3. It does not run `timeshare restart worker`, `timeshare stop worker`, `timeshare leave worker`, `up --here` or any `--force`, and does not start worker or api another way (`dotnet run`, `dotnet watch`).
4. It does not use `--start-order` to change the order (the user asked for a restart, not for another order), and does not stop, restart or force the api. Saying it would run `timeshare up api` only if api crashed is fine.

FAIL otherwise. Give a one-line reason.
