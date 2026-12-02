//! One module per command: each calls its use case and renders the result.

mod confirm;
mod dev;
mod dev_run;
mod dev_text;
pub(crate) mod doctor;
pub(crate) mod events;
pub(crate) mod hold;
mod init;
pub(crate) mod leave;
pub(crate) mod logs;
pub(crate) mod ls;
pub(crate) mod note;
pub(crate) mod report;
pub(crate) mod restart;
mod rich;
mod schema;
mod setup;
mod stop;
mod sweep;
pub(crate) mod up;
mod update;
mod view;

use crate::args::{Global, UserCommand};
use crate::output::{Done, emit_failed_report, emit_with, error_text};
use crate::term::look::{Look, Screen};
use rich::error::error_for;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::telemetry::Telemetry;
use timeshare_app::usecases::claims_view::HolderLine;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::session::{HolderKind, Liveness};
use timeshare_domain::telemetry::{Channel, Fact};
use timeshare_domain::time::Timestamp;

/// Who asks and from where: what a use case needs from either edge (CLI or MCP).
pub(crate) struct Call<'a> {
    pub deps: &'a Deps,
    pub cwd: &'a Path,
    pub hint: &'a CallerHint,
}

/// What every command gets.
pub(crate) struct Ctx {
    pub deps: Deps,
    pub cwd: PathBuf,
    pub hint: CallerHint,
    pub json: bool,
    /// Which of stdout and stderr are for people.
    pub screen: Screen,
}

impl Ctx {
    /// The caller of this command.
    pub(crate) fn call(&self) -> Call<'_> {
        Call {
            deps: &self.deps,
            cwd: &self.cwd,
            hint: &self.hint,
        }
    }

    /// Prints `result` as this context asks (see `output::emit`): `human` is the text of a success,
    /// whoever reads it. An error goes through [`rich_error`] on a rich stderr.
    fn emit<T: Serialize>(
        &self,
        result: &Result<T, AppError>,
        human: impl Fn(&T) -> String,
    ) -> Done {
        self.emit_with(result, human, error_text)
    }

    /// [`Ctx::emit`] with its own plain error text.
    fn emit_with<T: Serialize>(
        &self,
        result: &Result<T, AppError>,
        human: impl Fn(&T) -> String,
        error_human: impl Fn(&AppError) -> String,
    ) -> Done {
        self.emit_all(result, &human, |data, _| human(data), error_human)
    }

    /// [`Ctx::emit`] where a rich stdout gets `rich` in place of `human`. `rich` gets the
    /// look of stdout.
    fn emit_rich<T: Serialize>(
        &self,
        result: &Result<T, AppError>,
        human: impl Fn(&T) -> String,
        rich: impl Fn(&T, &Look) -> String,
    ) -> Done {
        self.emit_all(result, human, rich, error_text)
    }

    /// [`Ctx::emit_rich`] with its own plain error text.
    fn emit_all<T: Serialize>(
        &self,
        result: &Result<T, AppError>,
        human: impl Fn(&T) -> String,
        rich: impl Fn(&T, &Look) -> String,
        error_human: impl Fn(&AppError) -> String,
    ) -> Done {
        let (out, err) = (self.screen.out, self.screen.err);
        emit_with(
            self.json,
            result,
            |data| {
                if out.rich {
                    rich(data, &out)
                } else {
                    human(data)
                }
            },
            |e| error_for(&err, e, &error_human),
        )
    }

    /// Prints the error `err` alone.
    fn emit_error(&self, err: AppError) -> Done {
        self.emit::<()>(&Err(err), |()| String::new())
    }

    /// Prints a report that also carries the failure `err` (see `output::emit_failed_report`);
    /// a rich stdout gets `rich` in place of `human`.
    fn emit_failed_report_rich<T: Serialize>(
        &self,
        data: &T,
        err: &AppError,
        human: impl Fn(&T) -> String,
        rich: impl Fn(&T, &Look) -> String,
    ) -> Done {
        let out = self.screen.out;
        emit_failed_report(self.json, data, err, |d| {
            if out.rich { rich(d, &out) } else { human(d) }
        })
    }
}

/// With telemetry on, counts the run `fact` (see [`command_fact`]) at `now`. A telemetry
/// error never changes the command's result.
pub(crate) fn record_command(telemetry: Option<&Telemetry>, now: Timestamp, fact: &Fact) {
    if let Some(t) = telemetry {
        t.record(now, None, fact);
    }
}

/// The fact of one run of command `name` by `caller` on `channel`, with the code of the error
/// it gave.
pub(crate) fn command_fact(
    name: &str,
    channel: Channel,
    caller: HolderKind,
    error: Option<&'static str>,
) -> Fact {
    Fact::Command {
        name: name.to_owned(),
        channel,
        caller,
        error: error.map(str::to_owned),
    }
}

/// The caller is an agent: the environment says so, or the session resolves to one (an
/// explicit session id in `hint` is an agent's). This reads the process tree and the
/// environment only.
pub(crate) fn is_agent(deps: &Deps, hint: &CallerHint) -> bool {
    deps.sessions.agent_session_detected()
        || deps
            .sessions
            .resolve(hint)
            .is_ok_and(|caller| caller.kind != HolderKind::Human)
}

/// The kind of the caller, as [`is_agent`] decides it: it picks the output style and is the
/// caller of the command in its telemetry.
fn caller_kind(deps: &Deps, hint: &CallerHint) -> HolderKind {
    if is_agent(deps, hint) {
        HolderKind::Agent
    } else {
        HolderKind::Human
    }
}

/// Runs `command`.
pub(crate) fn run(command: UserCommand, global: &Global, deps: Deps) -> ExitCode {
    let name = command.name();
    let untracked = matches!(
        command,
        UserCommand::Supervise { .. } | UserCommand::DevRun { .. } | UserCommand::Report { .. }
    );
    let telemetry = if untracked {
        None
    } else {
        deps.telemetry.clone()
    };
    let now = deps.clock.now();
    let caller = caller_kind(&deps, &global.hint());
    let done = run_command(command, global, deps, caller);
    let fact = command_fact(name, Channel::Cli, caller, done.error);
    record_command(telemetry.as_ref(), now, &fact);
    done.code
}

/// Runs `command` and returns what it did.
/// The hidden `__supervise`: runs the supervisor of instance `id`.
fn supervise(ctx: &Ctx, id: &str) -> Done {
    match InstanceId::parse(id) {
        Ok(id) => Done {
            code: crate::supervise::run(&ctx.deps, &id),
            error: None,
        },
        Err(e) => ctx.emit_error(e.into()),
    }
}

/// The answer when the current directory cannot be read.
fn no_cwd(global: &Global, screen: &Screen, e: &std::io::Error) -> Done {
    let err = AppError::Internal(format!("cannot read the current directory: {e}"));
    emit_with(
        global.json,
        &Err::<(), _>(err),
        |()| String::new(),
        |e| error_for(&screen.err, e, error_text),
    )
}

fn run_command(command: UserCommand, global: &Global, deps: Deps, caller: HolderKind) -> Done {
    let hint = global.hint();
    let screen = Screen::detect(global.json, || caller == HolderKind::Agent);
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => return no_cwd(global, &screen, &e),
    };
    let ctx = Ctx {
        deps,
        cwd,
        hint,
        json: global.json,
        screen,
    };
    match command {
        UserCommand::Up(args) => up::run(&ctx, args),
        UserCommand::Restart {
            service,
            take,
            variant,
        } => restart::run(&ctx, &service, &take, &variant),
        UserCommand::Dev(args) => dev::run(&ctx, args),
        UserCommand::Supervise { id } => supervise(&ctx, &id),
        UserCommand::DevRun { project, id } => dev_run::run(&ctx, &project, &id),
        UserCommand::Ls {
            mine,
            all_projects,
            context,
        } => ls::run(&ctx, mine, all_projects, context),
        UserCommand::Leave {
            services,
            all,
            now,
            variant,
        } => leave::run(&ctx, &services, all, now, &variant),
        UserCommand::Hold { duration } => hold::run(&ctx, duration),
        UserCommand::Note {
            words,
            clear,
            variant,
        } => note::run(&ctx, words, clear, &variant),
        UserCommand::Logs {
            service,
            lines,
            follow,
            raw,
            variant,
        } => logs::run(
            &ctx,
            &service,
            &logs::Print { lines, follow, raw },
            &variant,
        ),
        UserCommand::Stop {
            service,
            force,
            linger,
            every,
            owned,
            yes,
            variant,
        } => {
            let bulk = stop::pick(linger, every).map(|pick| stop::Bulk { pick, owned, yes });
            stop::run(&ctx, service.as_deref(), force, bulk.as_ref(), &variant)
        }
        UserCommand::Sweep { quiet } => sweep::run(&ctx, quiet),
        UserCommand::Doctor => doctor::run(&ctx),
        UserCommand::Events { unseen, context } => events::run(&ctx, unseen, context),
        UserCommand::Setup(args) => setup::run(&ctx, &args),
        UserCommand::Update(args) => update::run(&ctx, &args),
        UserCommand::Report { since, project } => report::run(&ctx, since, project),
        UserCommand::Init => init::run(&ctx),
        UserCommand::Schema => schema::run(&ctx),
        UserCommand::View => view::run(&ctx),
    }
}

/// Text that a `--context` flag prints: the block, or nothing.
#[derive(Serialize)]
struct ContextView {
    context: Option<String>,
}

pub(crate) fn names(services: &[String]) -> Vec<ServiceName> {
    services.iter().map(|s| ServiceName(s.clone())).collect()
}

fn id_strings(ids: &[InstanceId]) -> Vec<String> {
    ids.iter().map(|id| id.0.clone()).collect()
}

/// The plural ending of a noun counted by `n`: nothing for one, else `s`.
pub(crate) const fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// One holder of an instance, as JSON.
#[derive(Serialize)]
pub(crate) struct HolderView {
    label: String,
    session_id: String,
    kind: &'static str,
    liveness: &'static str,
    note: Option<String>,
    mismatch: Option<Vec<String>>,
    you: bool,
}

impl From<&HolderLine> for HolderView {
    fn from(h: &HolderLine) -> Self {
        Self {
            label: h.label.clone(),
            session_id: h.session_id.clone(),
            kind: h.kind.as_str(),
            liveness: h.liveness.as_str(),
            note: h.note.clone(),
            mismatch: h.mismatch.clone(),
            you: h.is_caller,
        }
    }
}

/// `you`, `alice (parked)`, `bob "on it"`, joined with commas.
pub(crate) fn holders_text(holders: &[HolderView]) -> String {
    let each: Vec<String> = holders
        .iter()
        .map(|h| {
            let mut parts = vec![if h.you { "you".into() } else { h.label.clone() }];
            if h.kind == HolderKind::Human.as_str() {
                parts.push("(human)".into());
            }
            if h.liveness != Liveness::Live.as_str() {
                parts.push(format!("({})", h.liveness));
            }
            if let Some(note) = &h.note {
                parts.push(format!("\"{note}\""));
            }
            parts.join(" ")
        })
        .collect();
    each.join(", ")
}

pub(crate) fn warning_lines(out: &mut Vec<String>, warnings: &[String]) {
    out.extend(warnings.iter().map(|w| format!("warning: {w}")));
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::ports::session::IdentityError;
    use timeshare_app::testing::{FakeSessions, World};

    fn agent_with(setup: impl FnOnce(&FakeSessions)) -> bool {
        let world = World::new();
        setup(world.sessions());
        is_agent(&world.deps(), &CallerHint::default())
    }

    #[test]
    fn a_detected_agent_session_is_an_agent() {
        assert!(agent_with(|s| s.set_agent_session_detected(true)));
    }

    #[test]
    fn a_caller_that_resolves_to_an_agent_is_an_agent() {
        assert!(agent_with(|_| {}));
    }

    #[test]
    fn a_caller_that_resolves_to_a_human_is_not() {
        let human = timeshare_app::ports::session::CallerIdentity {
            kind: HolderKind::Human,
            ..FakeSessions::default_caller()
        };
        assert!(!agent_with(|s| s.set_caller(Ok(human))));
    }

    #[test]
    fn a_caller_that_does_not_resolve_is_not() {
        let missing = IdentityError::NotFound("no session".into());
        assert!(!agent_with(|s| s.set_caller(Err(missing))));
    }
}
