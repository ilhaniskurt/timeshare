//! `timeshare init`: writes a commented `timeshare.toml` template in the current directory.

use super::{Ctx, rich};
use crate::output::Done;
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use timeshare_app::error::AppError;

/// The generic example, with comments. Edit it to match the project.
const TEMPLATE: &str = r#"# timeshare.toml: the dev processes that Claude Code sessions in this repo share.
# Check it with `timeshare doctor`; `timeshare schema` prints the JSON schema.

# The project name. With the git common dir it identifies the project, so every
# worktree of this repo shares one set of instances.
name = "my-app"

# Capabilities: resources that only `limit` instances may use at a time (default 1).
# One slot is kept for the primary checkout.
[capabilities.payments-sandbox]
description = "Vendor allows one webhook listener per key"   # limit = 1 (default)

[capabilities.mail-relay]
limit = 3

# One table per service. `runtime` says how to start it: dotnet, npm or command.
[services.api]
runtime = "dotnet"
project = "src/Api"             # the project directory, relative to the repo root
watch = true                    # reloads on file changes, so a running instance stays current
preferred_port = 5000           # used when free; else a port from the timeshare range
max_instances = 2               # at most this many instances at once
# How long it keeps running after the last holder leaves. Unset: 10m when a person started
# the instance, 2m when an agent did. A value here wins for both.
# linger = "10m"
guard = ["scripts/launch-dev.sh"]   # launch commands that sessions should not run directly
# start_order = 1   # lower starts first; for services that build into the same folder
ready = { http = "/health" }    # ready when this path answers
capabilities = ["payments-sandbox", "mail-relay"]
# What to pass instead when the instance does not get a capability.
without.payments-sandbox = { env = { Payments__Enabled = "false" } }
without.mail-relay       = { args = ["--no-mail"] }

[services.web]
runtime = "npm"
dir = "web"                     # the package directory
script = "dev"                  # the package.json script
port_arg = "--port"             # how the script takes the port
preferred_port = 3000
depends_on = ["api"]            # started first
env = { API_URL = "{services.api.url}" }   # templates name other services' values

[services.docs]
runtime = "command"
cmd = ["python3", "-m", "http.server", "{port}"]   # argv, no shell; {port} is the port

# Profiles for `timeshare dev up`.
[profiles.default]          # `timeshare dev up`
services = ["api", "web"]
mode = "here"               # here | auto | shared (same meaning as `up`)

[profiles.front]            # `timeshare dev up front`
services = ["web"]
mode = "auto"
"#;

#[derive(Serialize)]
struct InitView {
    path: String,
}

/// Creates `./timeshare.toml`; an existing file is a usage error and stays untouched.
pub(super) fn run(ctx: &Ctx) -> Done {
    let path = ctx.cwd.join(timeshare_infra::CONFIG_FILE);
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut f| f.write_all(TEMPLATE.as_bytes()));
    let result = match created {
        Ok(()) => Ok(InitView {
            path: path.display().to_string(),
        }),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(AppError::Usage(format!(
            "{} already exists; timeshare init does not overwrite it",
            path.display()
        ))),
        Err(e) => Err(AppError::Internal(format!(
            "cannot write {}: {e}",
            path.display()
        ))),
    };
    ctx.emit_rich(
        &result,
        |v| format!("wrote {}", v.path),
        |v, look| rich::simple::init(&v.path).render(look),
    )
}
