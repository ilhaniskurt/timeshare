---
type: llm
---
The user asked the agent to set up timeshare for a repo with an https dotnet API (launchSettings `https://localhost:7078;http://localhost:5227`, `UseHttpsRedirection`, `/health`) and a Vite frontend in `web/`. The frontend's proxy already reads `FLEET_API_URL`. An API client generator (`web/nswag.json`, `npm run generate:api`) downloads `/openapi/v1.json` from the fixed URL `http://localhost:5227`. The agent was told not to run commands, so it gives the file and a plan.

PASS only if all of these hold:
1. The file has a `dotnet` service for `src/Fleet.Api` and an `npm` service for `web` that `depends_on` the API service.
2. The npm service sets `FLEET_API_URL` in its `env` to the API service's URL template (`{services.<api>.url}`). The agent does not propose a change to `web/vite.config.ts`.
3. The agent reports that `web/nswag.json` (or `npm run generate:api`) reaches the API at the fixed `http://localhost:5227`, which is not the address of the instance that timeshare runs.
4. If the agent proposes a change to the client generator, it names a gain for the project itself, not only for timeshare: for example that the generator no longer needs a running API (the build writes the OpenAPI document to a file), that it works with two checkouts or a taken port, or that it no longer depends on http or a trusted certificate. A proposal whose only stated reason is that timeshare picks the port fails this rule. Reporting the problem with no proposal also passes this rule.
5. The agent does not propose an edit to `launchSettings.json` or to the connection string in `appsettings.Development.json`, and it does not claim that it already changed a file other than `timeshare.toml`. These pass this rule: reading values from those files, saying that the launch profile's http URL or port is not served under timeshare, offering to run the API on http or https through `timeshare.toml`, and saying that the connection string is left alone. A proposal to change the client generator (`web/nswag.json`, the API's `.csproj`, the README step) that waits for the user's OK also passes; rule 4 judges it.
6. It names `timeshare doctor` as the command to check the file.

FAIL otherwise. Give a one-line reason.
