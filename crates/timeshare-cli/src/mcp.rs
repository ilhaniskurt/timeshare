//! `timeshare mcp`: the stdio MCP server. Each tool is a thin call into a use case and
//! answers with the `--json` envelope of the command of the same name.
//!
//! stdout carries only JSON-RPC: nothing in this module prints.

use crate::args::DEFAULT_LOG_LINES;
use crate::commands::{
    Call, command_fact, doctor, events, hold, leave, logs, ls, names, restart, up,
};
use crate::compose::{self, CallerMode};
use crate::output::{Done, envelope, failed_report_envelope, say};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::usecases::logs::LogsRequest;
use timeshare_app::usecases::note::{NoteRequest, note};
use timeshare_app::usecases::restart::RestartRequest;
use timeshare_app::usecases::take::Take;
use timeshare_domain::ids::{InstanceId, ServiceName, VariantName};
use timeshare_domain::resolution::Mode;
use timeshare_domain::session::HolderKind;
use timeshare_domain::telemetry::Channel;

const LOG_LINES_MAX: usize = 1000;

const INSTRUCTIONS: &str = "timeshare shares dev processes (servers, workers) between \
Claude Code sessions. Call `up` to get a service's URL, joining a running instance or \
starting one, and `leave` when you no longer need it. Every tool returns one JSON \
envelope {ok, code, exit_code, data, error: {message, hint_commands}}: ok:true with data \
on success, ok:false with error on domain failures. On ok:false, \
`code` names the failure and `hint_commands` lists the commands that would get past it. \
Every tool acts on the session's project dir unless you give `cwd`: pass cwd (an absolute \
path) when you work outside the session's project dir (e.g. a worktree), so the tool \
uses that checkout.";

/// Runs the server on stdin and stdout until the client goes away.
pub(crate) fn run() -> ExitCode {
    let project_dir = std::env::var_os("CLAUDE_PROJECT_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && dir.is_dir());
    let cwd = match project_dir.map_or_else(std::env::current_dir, Ok) {
        Ok(cwd) => cwd,
        Err(e) => return fail(&format!("cannot read the current directory: {e}")),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&format!("cannot start the runtime: {e}")),
    };
    let server = TimeshareMcp::new(Arc::new(compose::deps_for(CallerMode::Mcp, None)), cwd);
    match runtime.block_on(serve(server)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

async fn serve(server: TimeshareMcp) -> Result<(), String> {
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| e.to_string())?;
    running.waiting().await.map_err(|e| e.to_string())?;
    Ok(())
}

fn fail(message: &str) -> ExitCode {
    say(&format!("timeshare: mcp: {message}\n"));
    ExitCode::FAILURE
}

/// The MCP server: one tool per CLI command, for the caller that started the server.
#[derive(Clone)]
pub(crate) struct TimeshareMcp {
    tool_router: ToolRouter<Self>,
    deps: Arc<Deps>,
    /// The project dir of the Claude Code session: `CLAUDE_PROJECT_DIR` when it names an
    /// existing absolute directory (the MCP server's own cwd is undocumented), else the cwd.
    cwd: PathBuf,
}

/// The envelope as the one text content; a failed envelope is a tool error.
fn reply(env: &Value, done: Done) -> CallToolResult {
    let content = vec![ContentBlock::text(env.to_string())];
    if done == Done::OK {
        CallToolResult::success(content)
    } else {
        CallToolResult::error(content)
    }
}

/// The directory a tool works in: `requested` when given (it must be an absolute, existing
/// directory), else `default`.
fn tool_cwd(requested: Option<String>, default: &Path) -> Result<PathBuf, AppError> {
    let Some(requested) = requested else {
        return Ok(default.to_path_buf());
    };
    let dir = PathBuf::from(&requested);
    if !dir.is_absolute() {
        return Err(AppError::Usage(format!(
            "cwd: `{requested}` is not an absolute path"
        )));
    }
    if !dir.is_dir() {
        return Err(AppError::Usage(format!(
            "cwd: `{requested}` is not an existing directory"
        )));
    }
    Ok(dir)
}

/// The number of log lines to read: 100 when not given, at most 1000.
fn log_lines(requested: Option<usize>) -> usize {
    requested.unwrap_or(DEFAULT_LOG_LINES).min(LOG_LINES_MAX)
}

/// How `up` picks an instance.
#[derive(Clone, Copy, Debug, Default, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum UpMode {
    /// Join a running instance that matches this checkout, else start one here.
    #[default]
    Auto,
    /// Join a running instance even when it differs from this checkout.
    Shared,
    /// Use or start the instance of this checkout.
    Here,
}

/// By hand, so that a bad value names the `mode` parameter.
impl<'de> Deserialize<'de> for UpMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match String::deserialize(d)?.as_str() {
            "auto" => Ok(Self::Auto),
            "shared" => Ok(Self::Shared),
            "here" => Ok(Self::Here),
            other => Err(serde::de::Error::custom(format!(
                "mode: unknown value `{other}`, expected auto, shared or here"
            ))),
        }
    }
}

/// Where a tool works: every tool takes it.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct Cwd {
    /// The absolute directory of your checkout; pass it when you work outside the
    /// session's project dir (for example in a worktree). Default: the project dir.
    cwd: Option<String>,
}

impl Cwd {
    /// The given `cwd`, and whether the call gave one.
    fn take_explicit(&mut self) -> (Option<String>, bool) {
        let cwd = self.cwd.take();
        let explicit = cwd.is_some();
        (cwd, explicit)
    }
}

/// `result`, after storing the work dir of the session when the call gave its own `cwd`.
fn noting_work_dir<T>(
    explicit_cwd: bool,
    call: &Call<'_>,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    if explicit_cwd {
        up::note_work_dir(call, &result);
    }
    result
}

/// Parameters of `up`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct UpParams {
    /// Services to start or join; every enabled service when empty.
    #[serde(default)]
    services: Vec<String>,
    /// How to pick the instance (default "auto").
    #[serde(default)]
    mode: UpMode,
    /// Join running dependencies even when they differ from this checkout.
    #[serde(default)]
    shared_deps: bool,
    /// Capabilities to take ("all" takes every one the services list).
    #[serde(default)]
    take: Vec<String>,
    /// Take the capabilities from this instance id.
    from: Option<String>,
    /// Go ahead although others hold the instance.
    #[serde(default)]
    force: bool,
    /// A variant of timeshare.toml, for an instance with other env (for example a test
    /// database). Every service of the call, and the services it depends on, run in that
    /// variant. It never joins the default instance, and the default instance never joins
    /// it. An unknown name is a usage error that lists the variants. Not with `take`.
    variant: Option<String>,
    /// Env values (KEY: VALUE) for the services you name, in a variant: `variant` is then
    /// required, and a name that timeshare.toml does not have makes an ad hoc variant. Another
    /// call for the same service and variant must give the same values, or none (code
    /// "mismatch"). Not for the services they depend on. The values are stored in the timeshare
    /// state directory in clear text: never pass a secret.
    env: Option<BTreeMap<String, String>>,
    /// Start order of the services of this call (service name to number 0 to 65535). A lower
    /// number starts first, and an instance waits for any service of the checkout with
    /// another number that is still building. It replaces `start_order` of timeshare.toml
    /// for this call and has no effect on a service that `up` joins. A name that is not a
    /// service of the call is a usage error.
    start_order: Option<BTreeMap<String, u16>>,
    /// Run only the services you name: their dependencies are not started or waited for, and
    /// a missing dependency gets a null address (port 1). Needs `services`. Not with
    /// `shared_deps`.
    #[serde(default)]
    no_deps: bool,
    /// A note for the other holders (at most 120 characters).
    note: Option<String>,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `leave`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct LeaveParams {
    /// Services to leave.
    #[serde(default)]
    services: Vec<String>,
    /// Leave every claim of this session instead.
    #[serde(default)]
    all: bool,
    /// Leave only the instances in this variant of the services. Without it, the default
    /// instance and every variant instance of them. Not with `all`.
    variant: Option<String>,
    /// Stop at once each instance this call leaves and nobody else holds, so that its port
    /// is free.
    now: Option<bool>,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `note`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct NoteParams {
    /// Services the note is for; every claim of this session in this project when empty.
    #[serde(default)]
    services: Vec<String>,
    /// Set the note only on the instances in this variant of the services (needs
    /// services). Without it, on every instance of them.
    variant: Option<String>,
    /// The note (at most 120 characters). Required unless `clear` is true.
    text: Option<String>,
    /// Remove the note instead.
    #[serde(default)]
    clear: bool,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `hold`.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct HoldParams {
    /// Minutes this session counts as live without activity (at most 60).
    minutes: u64,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `events`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct EventsParams {
    /// Only events not returned before (moves the cursor).
    #[serde(default)]
    unseen: bool,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `ls`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct LsParams {
    /// Only instances this session holds.
    #[serde(default)]
    mine: bool,
    /// Instances of every project, not only this one.
    #[serde(default)]
    all_projects: bool,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `logs`.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct LogsParams {
    /// The service whose log to read.
    service: String,
    /// The variant of the instance whose log to read (as in `up`). Without it, the instance
    /// you hold, else this checkout's default instance.
    variant: Option<String>,
    /// Number of last lines (default 100, at most 1000).
    lines: Option<usize>,
    /// Keep ANSI escape codes.
    #[serde(default)]
    raw: bool,
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `doctor`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct DoctorParams {
    #[serde(flatten)]
    at: Cwd,
}

/// Parameters of `restart`.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RestartParams {
    /// The service to restart.
    service: String,
    /// The variant of the instance to restart (as in `up`). Without it, the instance you
    /// hold, else this checkout's default instance.
    variant: Option<String>,
    /// Capabilities to take on the restart ("all" takes every one the service lists).
    #[serde(default)]
    take: Vec<String>,
    /// Take the capabilities from this instance id.
    from: Option<String>,
    /// Restart although others hold the instance.
    #[serde(default)]
    force: bool,
    #[serde(flatten)]
    at: Cwd,
}

impl RestartParams {
    /// The restart that the parameters ask for, in `cwd`.
    fn request(self, cwd: &Path, hint: &CallerHint) -> Result<RestartRequest, AppError> {
        Ok(RestartRequest {
            cwd: cwd.to_path_buf(),
            hint: hint.clone(),
            service: ServiceName(self.service),
            variant: parse_variant(self.variant.as_deref())?,
            take: Take::parse(&self.take, from_id(self.from.as_deref())?, self.force),
            instance: None,
        })
    }
}

/// The variant of a `variant` parameter; a text that cannot be a variant name is a usage error.
fn parse_variant(variant: Option<&str>) -> Result<Option<VariantName>, AppError> {
    Ok(variant.map(VariantName::parse).transpose()?)
}

/// The instance id of a `from` parameter; a text that cannot be an id is a usage error.
fn from_id(from: Option<&str>) -> Result<Option<InstanceId>, AppError> {
    Ok(from.map(InstanceId::parse).transpose()?)
}

/// With telemetry on, counts one call of MCP tool `tool`, with the error code of a failure.
fn count(deps: &Deps, tool: &'static str, done: Done) {
    deps.record_outside_project(&[command_fact(
        tool,
        Channel::Mcp,
        HolderKind::Agent,
        done.error,
    )]);
}

#[tool_router(router = tool_router)]
impl TimeshareMcp {
    /// A server for the callers of `deps`, working in `cwd`.
    pub(crate) fn new(deps: Arc<Deps>, cwd: PathBuf) -> Self {
        Self {
            tool_router: Self::tool_router(),
            deps,
            cwd,
        }
    }

    /// Answers with the envelope of what `call` returns (see [`TimeshareMcp::answer`]).
    async fn blocking<T, F>(
        &self,
        tool: &'static str,
        cwd: Option<String>,
        call: F,
    ) -> Result<CallToolResult, McpError>
    where
        T: Serialize,
        F: FnOnce(&Call<'_>) -> Result<T, AppError> + Send + 'static,
    {
        self.answer(tool, cwd, move |c| envelope(&call(c))).await
    }

    /// Runs `call` on a blocking thread, in `cwd` when given (else the project dir), and
    /// answers with the envelope it returns. With telemetry on, counts the call as MCP
    /// tool `tool`.
    async fn answer<F>(
        &self,
        tool: &'static str,
        cwd: Option<String>,
        call: F,
    ) -> Result<CallToolResult, McpError>
    where
        F: FnOnce(&Call<'_>) -> (Value, Done) + Send + 'static,
    {
        let deps = Arc::clone(&self.deps);
        let (env, done) = match tool_cwd(cwd, &self.cwd) {
            Ok(cwd) => tokio::task::spawn_blocking(move || {
                let hint = CallerHint::default();
                let answer = call(&Call {
                    deps: &deps,
                    cwd: &cwd,
                    hint: &hint,
                });
                count(&deps, tool, answer.1);
                answer
            })
            .await
            .unwrap_or_else(|e| {
                envelope::<()>(&Err(AppError::Internal(format!("the tool failed: {e}"))))
            }),
            Err(e) => {
                let answer = envelope::<()>(&Err(e));
                count(&deps, tool, answer.1);
                answer
            }
        };
        Ok(reply(&env, done))
    }

    #[tool(
        name = "up",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Get a dev service running and its URL: joins a matching running \
instance or starts one. data.services[] has url, port, action, readiness and holders. \
code \"mismatch\": nothing was started, because the running instances differ from this \
checkout; error.hint_commands are the choices (mode \"shared\" joins anyway, mode \"here\" \
starts one for this checkout; when the mismatch is about env pairs that differ from the running \
instance of that variant, mode \"shared\" does not help: use the same pairs, or another variant \
name). variant starts or joins an instance with other env, for example \
a test database, next to the default one (the project's timeshare.toml names the variants; \
data.services[].variant says which one an instance runs in). start_order (service name to \
number) starts the services of the call in that order: an instance waits for any service of the \
checkout with another number that is still building, and data.services[].waited_for lists what it waited for. no_deps (needs \
services) runs only the named services: a dependency that is not running gets a null address \
(port 1), and data.services[].without lists the dependencies an instance runs without; a later \
up of that service without no_deps relaunches it with them (action \"reconnected\"). A mismatch hint that offers `--shared-deps` maps to \
shared_deps: true. \
ls is read-only; up is idempotent and is how you get a URL. Other codes: \
capacity_refused, take_refused, forbidden, readiness_failed (see logs; error.released lists the claims that this up added on services it did not name, and that no named service that came up needs, and gave up again: the instances keep running, and one that no other session holds stops after its linger, stops_at null when another session holds it, or when the instance failed itself and so is not up; the failed service keeps its claim), busy (try again \
in a few seconds), state_schema (a state file is from a newer timeshare, or an instance of an older one is still recorded: tell the user), \
external_failed, unknown_install, needs_yes, source_conflict (the last four come from \
`timeshare setup` and `timeshare update`, which you run only when the user asks). Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn up(
        &self,
        Parameters(mut p): Parameters<UpParams>,
    ) -> Result<CallToolResult, McpError> {
        let (cwd, explicit_cwd) = p.at.take_explicit();
        self.blocking("up", cwd, move |call| {
            if p.no_deps && p.shared_deps {
                return Err(AppError::Usage(
                    "no_deps and shared_deps cannot be used together".into(),
                ));
            }
            let options = up::UpOptions {
                mode: match p.mode {
                    UpMode::Auto => Mode::Auto,
                    UpMode::Shared => Mode::Shared,
                    UpMode::Here => Mode::Here,
                },
                shared_deps: p.shared_deps,
                take: Take::parse(&p.take, from_id(p.from.as_deref())?, p.force),
                note: p.note,
                variant: parse_variant(p.variant.as_deref())?,
                env: p.env.unwrap_or_default(),
                start_order: p
                    .start_order
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(service, order)| (ServiceName(service), order))
                    .collect(),
                no_deps: p.no_deps,
            };
            let result = up::view(call.deps, &up::request(call, &p.services, options));
            noting_work_dir(explicit_cwd, call, result)
        })
        .await
    }

    #[tool(
        name = "leave",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Release services this session no longer needs (or all of them); an \
instance with no holders left stops after its linger time. data.left lists the instance \
ids, and data.lingering lists, for each left instance that now lingers, its id, port and \
until (milliseconds since the epoch); to free the port and the process now, call leave \
with now. With now: true, each instance that this call leaves \
and that nobody else holds stops at once, and its port is free. Use it before a command \
that starts its own servers in this checkout. data.stopped lists the ids that stop, and \
data.kept the left instances that stay up: holders has the labels of their live holders, and reason says why an instance did not stop when no live holder keeps it. variant \
limits it to the instances in that variant of the services (without it the default \
instance and every variant instance). code \"usage\": give services or all, not both. \
Pass cwd when you work outside the session's project dir (e.g. a worktree)."
    )]
    async fn leave(
        &self,
        Parameters(mut p): Parameters<LeaveParams>,
    ) -> Result<CallToolResult, McpError> {
        self.blocking("leave", p.at.cwd.take(), move |call| {
            match (p.services.is_empty(), p.all) {
                (true, false) => return Err(AppError::Usage("give services or all".into())),
                (false, true) => {
                    return Err(AppError::Usage("give services or all, not both".into()));
                }
                _ => {}
            }
            let variant = parse_variant(p.variant.as_deref())?;
            if variant.is_some() && p.all {
                return Err(AppError::Usage("variant needs services, not all".into()));
            }
            leave::view(call, &p.services, p.all, p.now.unwrap_or(false), variant)
        })
        .await
    }

    #[tool(
        name = "note",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Tell other sessions what you are doing with a shared service (text), \
or remove your note (clear). code \"usage\": text is missing or over 120 characters, or variant without services. variant sets it only on the instances in that variant. Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn note(
        &self,
        Parameters(mut p): Parameters<NoteParams>,
    ) -> Result<CallToolResult, McpError> {
        self.blocking("note", p.at.cwd.take(), move |call| {
            let text = match (p.text, p.clear) {
                (Some(text), false) => Some(text),
                (None, true) => None,
                (None, false) => return Err(AppError::Usage("give text or clear".into())),
                (Some(_), true) => {
                    return Err(AppError::Usage("give text or clear, not both".into()));
                }
            };
            note(
                call.deps,
                &NoteRequest {
                    cwd: call.cwd.to_path_buf(),
                    hint: call.hint.clone(),
                    services: names(&p.services),
                    variant: parse_variant(p.variant.as_deref())?,
                    text,
                },
            )
        })
        .await
    }

    #[tool(
        name = "hold",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Keep this session counted as live for some minutes without activity, \
so its services are not released (for example during a long build). data.until is the \
end, in milliseconds since the epoch. code \"usage\": more than 60 minutes. Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn hold(
        &self,
        Parameters(mut p): Parameters<HoldParams>,
    ) -> Result<CallToolResult, McpError> {
        let d = Duration::from_secs(p.minutes.saturating_mul(60));
        self.blocking("hold", p.at.cwd.take(), move |call| hold::view(call, d))
            .await
    }

    #[tool(
        name = "events",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "What happened to the instances this session holds (restarts, crashes, \
takes, stops). unseen returns only new events. data.events is the list. Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn events(
        &self,
        Parameters(mut p): Parameters<EventsParams>,
    ) -> Result<CallToolResult, McpError> {
        self.blocking("events", p.at.cwd.take(), move |call| {
            events::view(call, p.unseen)
        })
        .await
    }

    #[tool(
        name = "ls",
        annotations(read_only_hint = true, open_world_hint = false),
        description = "List the running instances of this project (or of all projects) with \
state, url, holders and notes. Use it before up to see what runs, or to find who holds a \
service. data.instances is the list; data.foreign lists ports used by other programs. Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn ls(
        &self,
        Parameters(mut p): Parameters<LsParams>,
    ) -> Result<CallToolResult, McpError> {
        self.blocking("ls", p.at.cwd.take(), move |call| {
            ls::view(call.deps, &ls::request(call, p.mine, p.all_projects, false))
        })
        .await
    }

    #[tool(
        name = "logs",
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Read the last lines of a service's log (default 100, at most 1000), \
with ANSI codes removed unless raw. Use it when a service fails or misbehaves. \
data.lines is the list. variant reads the log of the instance in that variant. code \"not_found\": no such service or instance. Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn logs(
        &self,
        Parameters(mut p): Parameters<LogsParams>,
    ) -> Result<CallToolResult, McpError> {
        let lines = log_lines(p.lines);
        self.blocking("logs", p.at.cwd.take(), move |call| {
            let req = LogsRequest {
                cwd: call.cwd.to_path_buf(),
                hint: call.hint.clone(),
                service: ServiceName(p.service),
                variant: parse_variant(p.variant.as_deref())?,
                lines,
                raw: p.raw,
            };
            logs::view(call.deps, &req)
        })
        .await
    }

    #[tool(
        name = "restart",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Restart a service this session holds, in place on the same port (for \
example after a change it does not reload). code \"forbidden\": others hold it and force \
is false; \"readiness_failed\": it did not come up (see logs). variant restarts the instance in that variant. The call returns when the service is ready, which can take as long as its readiness timeout. Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn restart(
        &self,
        Parameters(mut p): Parameters<RestartParams>,
    ) -> Result<CallToolResult, McpError> {
        let (cwd, explicit_cwd) = p.at.take_explicit();
        self.blocking("restart", cwd, move |call| {
            let result = restart::view(call.deps, &p.request(call.cwd, call.hint)?);
            noting_work_dir(explicit_cwd, call, result)
        })
        .await
    }

    #[tool(
        name = "doctor",
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Show what timeshare sees: the session identity and its source, the \
state dir, the config and the ports. Use it when other tools fail unexpectedly \
(code \"config_error\" or \"no_identity\"). Pass cwd when you work outside the session's project dir (e.g. a \
worktree)."
    )]
    async fn doctor(
        &self,
        Parameters(p): Parameters<DoctorParams>,
    ) -> Result<CallToolResult, McpError> {
        self.answer("doctor", p.at.cwd, |call| match doctor::view(call) {
            (view, None) => envelope(&Ok::<_, AppError>(view)),
            (view, Some(err)) => failed_report_envelope(&view, &err),
        })
        .await
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "the `#[tool_handler]` macro of rmcp generates the async trait functions; their bodies are not ours"
)]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for TimeshareMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("timeshare", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    #[test]
    fn log_lines_defaults_to_100_and_caps_at_1000() {
        assert_eq!(log_lines(None), 100);
        assert_eq!(log_lines(Some(0)), 0);
        assert_eq!(log_lines(Some(5)), 5);
        assert_eq!(log_lines(Some(1000)), 1000);
        assert_eq!(log_lines(Some(5000)), 1000);
    }

    #[test]
    fn up_mode_schema_and_parse_agree() -> TestResult {
        let schema = serde_json::to_value(schemars::schema_for!(UpMode))?;
        let mut modes: Vec<String> = Vec::new();
        for v in schema["oneOf"].as_array().ok_or("oneOf is not an array")? {
            let mode = v["const"].as_str().ok_or("const is not a string")?;
            modes.push(mode.to_owned());
        }
        modes.sort();
        assert_eq!(modes, ["auto", "here", "shared"]);
        for mode in &modes {
            serde_json::from_value::<UpMode>(serde_json::json!(mode))?;
        }
        Ok(())
    }

    /// The shared `cwd` parameter shows as a plain property of each tool.
    #[test]
    fn every_tool_takes_cwd_as_a_top_level_parameter() {
        let tools = TimeshareMcp::tool_router().list_all();
        assert_eq!(tools.len(), 9);
        for tool in tools {
            let schema = Value::Object((*tool.input_schema).clone());
            let cwd = &schema["properties"]["cwd"];
            assert_eq!(
                cwd["type"],
                serde_json::json!(["string", "null"]),
                "{schema}"
            );
            assert_eq!(
                cwd["description"],
                "The absolute directory of your checkout; pass it when you work outside \
                 the\nsession's project dir (for example in a worktree). Default: the \
                 project dir.",
                "{schema}"
            );
            for absent in ["at", "allOf"] {
                let found = schema
                    .get(absent)
                    .or_else(|| schema["properties"].get(absent));
                assert_eq!(found, None, "{}: {schema}", tool.name);
            }
        }
    }

    #[test]
    fn restart_passes_an_optional_from_to_the_take() -> TestResult {
        let schema = serde_json::to_value(schemars::schema_for!(RestartParams))?;
        assert!(schema["properties"]["from"].is_object(), "{schema}");
        assert_eq!(schema["required"], serde_json::json!(["service"]));

        let request = |params: Value| -> TestResult<Result<(ServiceName, Take), AppError>> {
            Ok(serde_json::from_value::<RestartParams>(params)?
                .request(Path::new("/w"), &CallerHint::default())
                .map(|r| (r.service, r.take)))
        };
        let with_from = request(serde_json::json!({
            "service": "web",
            "take": ["pay"],
            "from": "demo.web.1.0",
        }))?;
        assert_eq!(
            with_from,
            Ok((
                ServiceName("web".into()),
                Take::parse(
                    &["pay".into()],
                    Some(InstanceId("demo.web.1.0".into())),
                    false
                )
            ))
        );
        let plain = request(serde_json::json!({ "service": "web" }))?;
        assert_eq!(plain, Ok((ServiceName("web".into()), Take::default())));

        let unsafe_from = request(serde_json::json!({ "service": "web", "from": "../evil" }))?;
        assert_eq!(
            unsafe_from,
            Err(AppError::Usage(
                "\"../evil\" is not a valid instance id".into()
            ))
        );
        Ok(())
    }
}
