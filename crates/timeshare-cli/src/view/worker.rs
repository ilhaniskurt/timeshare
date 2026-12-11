//! The threads that do the slow work of the viewer, and the one place where an [`Effect`]
//! becomes work and its answer a [`Msg`].
//!
//! - The state thread reads the state (`Refresh`): a slow `git` holds up only this.
//! - The page thread reads the pages of the log, one history for each open instance.
//! - The search has a thread of its own: it can read a log of tens of megabytes.
//! - Each action (launch, restart, join, leave) has a short-lived thread, because a restart
//!   waits for readiness and a join computes fingerprints.
//!
//! A panic on any of these threads is an error message to the model, never a hang. Nothing
//! waits for a thread at the end of the viewer: a restart in flight completes on its own,
//! through its supervisor.

mod pages;
#[cfg(test)]
mod tests;

use crate::commands::warning_lines;
use crate::view::actions::Action;
use crate::view::log_pane::{PageRequest, PageResult, SearchRequest, SearchResult};
use crate::view::model::{Effect, Msg, Snapshot};
use crate::view::screen::{mark_viewer_thread, take_other_panic};
use pages::Pages;
use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::usecases::dev::DownReport;
use timeshare_app::usecases::dev_run::{begin_dev_run, cancel_dev_runs};
use timeshare_app::usecases::join_instance::join_instance;
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_app::usecases::project_view::{
    ProjectView, WorktreeCache, project_view, renew_if_held,
};
use timeshare_app::usecases::restart::{RestartRequest, restart};
use timeshare_app::usecases::stop_many::{Pick, StopMany, stop_many};
use timeshare_app::usecases::take::Take;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::instance::Instance;
use tokio::sync::mpsc::UnboundedSender;

/// How long a leave waits for the launches and joins in flight.
const LEAVE_WAIT: Duration = Duration::from_secs(10);

/// What the threads send to the loop of the edge.
#[derive(Debug)]
pub(crate) enum Inbox {
    Msg(Box<Msg>),
    /// The viewer cannot go on: the reason is for stderr.
    Failed(String),
}

/// Where the threads put what they have to say.
#[derive(Clone)]
pub(crate) struct Mailbox(UnboundedSender<Inbox>);

impl Mailbox {
    pub(crate) fn new(sender: UnboundedSender<Inbox>) -> Self {
        Self(sender)
    }

    /// A closed mailbox means the viewer has ended: there is no one to tell.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the loop dropped its end of the mailbox: the viewer is over and no one is left to tell"
    )]
    fn send(&self, inbox: Inbox) {
        let _ = self.0.send(inbox);
    }

    pub(crate) fn msg(&self, msg: Msg) {
        self.send(Inbox::Msg(Box::new(msg)));
    }

    pub(crate) fn failed(&self, reason: String) {
        self.send(Inbox::Failed(reason));
    }
}

/// The service of `inst`, and `(variant)` after it for an instance in a variant: the name
/// in the lines of the viewer.
fn display_name(inst: &Instance) -> String {
    match &inst.key.variant {
        Some(variant) => format!("{} ({})", inst.key.service.0, variant.0),
        None => inst.key.service.0.clone(),
    }
}

/// What the last good view knew: the project and the service of each instance, and why the
/// last read of the state failed, if it did.
#[derive(Default)]
struct Known {
    project: Option<ProjectId>,
    services: BTreeMap<InstanceId, String>,
    failure: Option<AppError>,
}

impl Known {
    fn update(&mut self, view: &ProjectView) {
        self.project = Some(view.project.clone());
        self.failure = None;
        for row in view.worktrees.iter().flat_map(|w| &w.instances) {
            self.services
                .insert(row.instance.id.clone(), display_name(&row.instance));
        }
    }

    /// The name that the lines of the viewer use for `id`.
    fn name_of(&self, id: &InstanceId) -> String {
        self.services
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.0.clone())
    }
}

/// The actions in flight. A leave closes the gate: no new action starts until it fails.
#[derive(Default)]
struct Flight {
    closing: bool,
    /// Launches and joins: they can make a claim, so a leave waits for them.
    claiming: usize,
    /// Launches: a quit waits a moment for them, so that a launch that was asked for is
    /// not lost.
    launching: usize,
}

#[derive(Default)]
struct Gate {
    flight: Mutex<Flight>,
    changed: Condvar,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, Flight> {
        self.flight.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts `action` as started. False when a leave has closed the gate.
    fn enter(&self, action: Action) -> bool {
        let mut flight = self.lock();
        if flight.closing && action != Action::Leave {
            return false;
        }
        match action {
            Action::BeginRun => {
                flight.claiming += 1;
                flight.launching += 1;
            }
            Action::Join => flight.claiming += 1,
            Action::Restart | Action::Leave => {}
        }
        true
    }

    fn exit(&self, action: Action) {
        let mut flight = self.lock();
        match action {
            Action::BeginRun => {
                flight.claiming = flight.claiming.saturating_sub(1);
                flight.launching = flight.launching.saturating_sub(1);
            }
            Action::Join => flight.claiming = flight.claiming.saturating_sub(1),
            Action::Restart | Action::Leave => {}
        }
        self.changed.notify_all();
    }

    /// Closes the gate; false when it was closed already.
    fn close(&self) -> bool {
        !std::mem::replace(&mut self.lock().closing, true)
    }

    fn open(&self) {
        self.lock().closing = false;
    }

    /// Waits until `busy` is false of the flight, for `limit` or without end. False when
    /// the time ran out first.
    fn wait(&self, limit: Option<Duration>, busy: impl Fn(&Flight) -> bool) -> bool {
        let flight = self.lock();
        match limit {
            Some(limit) => self
                .changed
                .wait_timeout_while(flight, limit, |f| busy(f))
                .is_ok_and(|(_, timeout)| !timeout.timed_out()),
            None => self.changed.wait_while(flight, |f| busy(f)).is_ok(),
        }
    }
}

/// What every thread of the worker has.
#[derive(Clone)]
struct Shared {
    deps: Deps,
    cwd: PathBuf,
    out: Mailbox,
    known: Arc<Mutex<Known>>,
    gate: Arc<Gate>,
    /// The instances that a leave left and that no answer has named yet: a second pass can
    /// fail after the first one worked, and a retry still names them.
    left: Arc<Mutex<Vec<InstanceId>>>,
    /// How long a leave waits for the launches and joins in flight.
    leave_wait: Duration,
}

impl Shared {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct Worker {
    shared: Shared,
    refreshes: Sender<()>,
    pages: Sender<PageRequest>,
    searches: Sender<SearchRequest>,
}

impl Worker {
    /// Starts the state, page and search threads. A thread that cannot start ends the viewer
    /// through the mailbox.
    pub(crate) fn start(deps: Deps, cwd: PathBuf, out: Mailbox) -> Self {
        Self::start_waiting(deps, cwd, out, LEAVE_WAIT)
    }

    fn start_waiting(deps: Deps, cwd: PathBuf, out: Mailbox, leave_wait: Duration) -> Self {
        let shared = Shared {
            deps,
            cwd,
            out,
            known: Arc::new(Mutex::new(Known::default())),
            gate: Arc::new(Gate::default()),
            left: Arc::new(Mutex::new(Vec::new())),
            leave_wait,
        };
        let (refreshes, refresh_rx) = channel();
        let (pages, page_rx) = channel();
        let (searches, search_rx) = channel();
        let state = shared.clone();
        spawn(&shared.out, "view-state", move || {
            state_loop(&state, &refresh_rx);
        });
        let page = shared.clone();
        spawn(&shared.out, "view-pages", move || {
            page_loop(&page, &page_rx);
        });
        let search = shared.clone();
        spawn(&shared.out, "view-search", move || {
            search_loop(&search, &search_rx);
        });
        Self {
            shared,
            refreshes,
            pages,
            searches,
        }
    }

    /// Does what `effect` asks, and answers with a `Msg` where the model expects one. The
    /// effects of the edge itself (`Copy`, `Quit`) are not the worker's.
    pub(crate) fn run(&self, effect: Effect) {
        if let Some((action, target)) = effect.target() {
            self.action(action, target, move |s| do_action(s, effect));
            return;
        }
        match effect {
            Effect::Refresh => self.ended_if(self.refreshes.send(()).is_err(), "state"),
            Effect::Page(request) => self.ended_if(self.pages.send(request).is_err(), "page"),
            Effect::Search(request) => {
                self.ended_if(self.searches.send(request).is_err(), "search");
            }
            Effect::Renew => self.renew(),
            Effect::BeginRun(_)
            | Effect::Restart(_)
            | Effect::Join(_)
            | Effect::LeaveAndQuit
            | Effect::LeaveStopAndQuit
            | Effect::Copy(_)
            | Effect::Quit => {}
        }
    }

    /// Waits up to `limit` for the launches in flight to be written, so that a quit does not
    /// lose a launch that was asked for. False when the time ran out.
    pub(crate) fn settle_launches(&self, limit: Duration) -> bool {
        self.shared.gate.wait(Some(limit), |f| f.launching > 0)
    }

    /// A thread that is gone cannot be replaced: the viewer ends with the reason.
    fn ended_if(&self, gone: bool, thread: &str) {
        if gone {
            self.shared
                .out
                .failed(format!("the {thread} thread has ended"));
        }
    }

    /// Runs `work` on a thread of its own and answers with its `Done`. While a leave runs,
    /// no other action starts: it is answered with `Busy` at once.
    fn action(
        &self,
        action: Action,
        target: String,
        work: impl FnOnce(&Shared) -> Result<String, AppError> + Send + 'static,
    ) {
        let shared = self.shared.clone();
        let done = move |shared: &Shared, target: String, result| {
            shared.out.msg(Msg::Done {
                action,
                target,
                result,
            });
        };
        if !shared.gate.enter(action) {
            let busy = AppError::Busy("the viewer is leaving the project".into());
            done(&shared, target, Err(busy));
            return;
        }
        let thread_shared = shared.clone();
        let thread_target = target.clone();
        let started = thread::Builder::new()
            .name("view-action".into())
            .spawn(move || {
                mark_viewer_thread();
                // Dropped last, after the answer was sent, also when `work` panics: a leave
                // that waited for this action must not answer before it.
                let _in_flight = InFlight {
                    gate: Arc::clone(&thread_shared.gate),
                    action,
                };
                let result = guarded(|| work(&thread_shared));
                done(&thread_shared, thread_target, result);
            });
        if let Err(e) = started {
            let err = AppError::Internal(format!("cannot start a thread: {e}"));
            done(&shared, target, Err(err));
            shared.gate.exit(action);
        }
    }

    /// Renews the session of the human. It has no answer: a failure shows at the next
    /// refresh, as the claims that the session lost.
    fn renew(&self) {
        let shared = self.shared.clone();
        let project = shared.known().project.clone();
        let Some(project) = project else { return };
        spawn(&self.shared.out, "view-renew", move || {
            renew_dropped(renew_if_held(&shared.deps, &project));
        });
    }
}

/// An action in flight, counted by the gate until this drops.
struct InFlight {
    gate: Arc<Gate>,
    action: Action,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.gate.exit(self.action);
    }
}

/// A leave that has closed the gate: the gate opens again when this drops, unless the leave
/// worked. A panic in the leave drops it too.
struct Closed<'a> {
    gate: &'a Gate,
    stay_closed: bool,
}

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        if !self.stay_closed {
            self.gate.open();
        }
    }
}

/// The result of a renew is for no one: the next refresh shows what a lost session cost.
#[expect(
    clippy::needless_pass_by_value,
    clippy::let_underscore_must_use,
    reason = "a renew has no answer; the next refresh shows the claims that the session lost"
)]
fn renew_dropped(result: Result<bool, AppError>) {
    let _ = result;
}

fn do_action(s: &Shared, effect: Effect) -> Result<String, AppError> {
    match effect {
        Effect::BeginRun(profile) => {
            begin_dev_run(&s.deps, &s.cwd, Some(&profile), &CallerHint::default())
                .map(|_| format!("launching profile {profile}"))
        }
        Effect::Restart(id) => restart_instance(s, &id),
        Effect::Join(id) => {
            join_instance(&s.deps, &s.cwd, &id)?;
            Ok(format!("joined {}", s.known().name_of(&id)))
        }
        Effect::LeaveAndQuit => leave_and_quit(s, false),
        Effect::LeaveStopAndQuit => leave_and_quit(s, true),
        Effect::Refresh
        | Effect::Page(_)
        | Effect::Search(_)
        | Effect::Renew
        | Effect::Copy(_)
        | Effect::Quit => Err(AppError::Internal("not an action".into())),
    }
}

/// Starts a thread. A panic on it ends the viewer with the message, restored, never a hang.
pub(crate) fn spawn(out: &Mailbox, name: &str, work: impl FnOnce() + Send + 'static) {
    let (failed, owned) = (out.clone(), name.to_owned());
    let started = thread::Builder::new().name(name.into()).spawn(move || {
        mark_viewer_thread();
        if let Err(payload) = catch_unwind(AssertUnwindSafe(work)) {
            failed.failed(format!(
                "the {owned} thread panicked: {}",
                panic_text(payload.as_ref())
            ));
        }
    });
    if let Err(e) = started {
        out.failed(format!("cannot start the {name} thread: {e}"));
    }
}

/// The text of a panic on this thread: what the hook saw of it, else its payload.
fn panic_text(payload: &(dyn Any + Send)) -> String {
    take_other_panic().unwrap_or_else(|| {
        payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no text".into())
    })
}

/// Runs `work`; a panic is the error that says so.
fn guarded<T>(work: impl FnOnce() -> Result<T, AppError>) -> Result<T, AppError> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|payload| {
        Err(AppError::Internal(format!(
            "the viewer's worker panicked: {}",
            panic_text(payload.as_ref())
        )))
    })
}

fn restart_instance(s: &Shared, id: &InstanceId) -> Result<String, AppError> {
    let instance = s
        .deps
        .store
        .instance(id)?
        .ok_or_else(|| AppError::NotFound(format!("instance {}", id.0)))?;
    let service = instance.key.service;
    let request = RestartRequest {
        cwd: s.cwd.clone(),
        hint: CallerHint::default(),
        service: service.clone(),
        variant: instance.key.variant,
        take: Take::default(),
        instance: Some(id.clone()),
    };
    let report = restart(&s.deps, &request)?;
    Ok(format!("restarted {} on {}", service.0, report.url))
}

/// Cancels the launches of the project, then leaves everything the caller holds in it, and
/// answers with one line for each instance left. With `stop` it then stops the instances of
/// the project that the human started and that no live session holds, with a line for each.
///
/// The project is the one of the last good view, for both steps: a `timeshare.toml` that
/// broke or changed its `name` since then does not change the target. With no view ever
/// loaded the answer is why (the config error). A launch or a join that is in flight can
/// still make a claim, so no new action starts, and the leave waits up to `leave_wait` for
/// them. When that runs out it cancels and leaves anyway, and again when the late ones end.
/// A restart in flight is not waited for: it keeps its holders. A stop that fails after a
/// good leave is the answer; the lines of the leave wait for the next one.
fn leave_and_quit(s: &Shared, stop: bool) -> Result<String, AppError> {
    let project = {
        let known = s.known();
        known.project.clone().ok_or_else(|| {
            known.failure.clone().unwrap_or_else(|| {
                AppError::Internal("the project is not loaded yet; try again in a moment".into())
            })
        })?
    };
    if !s.gate.close() {
        return Err(AppError::Busy("a leave is already running".into()));
    }
    let mut closed = Closed {
        gate: &s.gate,
        stay_closed: false,
    };
    leave_waiting(s, || cancel_and_leave(s, &project))?;
    let stopped = if stop {
        stop_many(
            &s.deps,
            &s.cwd,
            Some(&project),
            &StopMany {
                pick: Pick::Lingering,
                owned: true,
                only: None,
            },
        )
        .map_err(in_stop)?
    } else {
        DownReport::default()
    };
    closed.stay_closed = true;
    Ok(farewell(s, &stopped))
}

fn in_stop(e: AppError) -> AppError {
    let led = |m: String| format!("stop: {m}");
    match e {
        AppError::Usage(m) => AppError::Usage(led(m)),
        AppError::Forbidden(m) => AppError::Forbidden(led(m)),
        AppError::NoIdentity(m) => AppError::NoIdentity(led(m)),
        AppError::NotFound(m) => AppError::NotFound(led(m)),
        AppError::Busy(m) => AppError::Busy(led(m)),
        AppError::Internal(m) => AppError::Internal(led(m)),
        AppError::UnknownInstall(m) => AppError::UnknownInstall(led(m)),
        AppError::NeedsYes(m) => AppError::NeedsYes(led(m)),
        AppError::SourceConflict(m) => AppError::SourceConflict(led(m)),
        e @ (AppError::Config(_)
        | AppError::Unresolved { .. }
        | AppError::EnvMismatch { .. }
        | AppError::Capacity { .. }
        | AppError::TakeRefused { .. }
        | AppError::Readiness { .. }
        | AppError::AgentSession { .. }
        | AppError::Cancelled
        | AppError::StateSchema { .. }
        | AppError::External { .. }) => e,
    }
}

/// The lines of the leave, then one `stopped <service>` line for each instance stopped, or
/// "nothing to leave" when there are none; then one `  warning: …` line for each warning of
/// the stop.
fn farewell(s: &Shared, stopped: &DownReport) -> String {
    let mut lines = left_lines(s);
    lines.extend(
        stopped
            .stopped
            .iter()
            .map(|t| format!("stopped {}", t.service.0)),
    );
    if lines.is_empty() {
        lines.push("nothing to leave".to_owned());
    }
    let mut warnings = Vec::new();
    warning_lines(&mut warnings, &stopped.warnings);
    lines.extend(warnings.into_iter().map(|w| format!("  {w}")));
    lines.join("\n")
}

/// One line for each instance that the leaves left since the last answer, which it empties.
fn left_lines(s: &Shared) -> Vec<String> {
    let mut ids = std::mem::take(&mut *s.left.lock().unwrap_or_else(PoisonError::into_inner));
    ids.sort();
    ids.dedup();
    let known = s.known();
    ids.iter()
        .map(|id| format!("left {}", known.name_of(id)))
        .collect()
}

/// Runs `pass` (cancel and leave) after the launches and joins in flight, or after
/// `leave_wait`, and again when the late ones have ended. What a pass left is kept in
/// `s.left` as soon as it worked, so a failure of the second pass does not lose it. A failed
/// first pass is no failure when the second one works.
fn leave_waiting(
    s: &Shared,
    pass: impl Fn() -> Result<Vec<InstanceId>, AppError>,
) -> Result<(), AppError> {
    let keep = |ids: Vec<InstanceId>| {
        s.left
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(ids);
    };
    let in_time = s.gate.wait(Some(s.leave_wait), |f| f.claiming > 0);
    let first = pass();
    if in_time {
        return first.map(keep);
    }
    if let Ok(ids) = first {
        keep(ids);
    }
    s.gate.wait(None, |f| f.claiming > 0);
    pass().map(keep)
}

fn cancel_and_leave(s: &Shared, project: &ProjectId) -> Result<Vec<InstanceId>, AppError> {
    cancel_dev_runs(&s.deps, project, None)?;
    leave(
        &s.deps,
        &s.cwd,
        &CallerHint::default(),
        Target::ProjectId(project.clone()),
    )
}

/// One read of the state, with the end of every log.
fn read_state(s: &Shared, cache: &mut WorktreeCache) -> Result<Snapshot, AppError> {
    let view = project_view(&s.deps, &s.cwd, cache)?;
    let mut log_ends = BTreeMap::new();
    for row in view.worktrees.iter().flat_map(|w| &w.instances) {
        if let Ok(end) = s.deps.logs.end_offset(&row.instance.id) {
            log_ends.insert(row.instance.id.clone(), end);
        }
    }
    s.known().update(&view);
    Ok(Snapshot { view, log_ends })
}

fn state_loop(s: &Shared, refreshes: &Receiver<()>) {
    let mut cache = WorktreeCache::default();
    while refreshes.recv().is_ok() {
        let state = guarded(|| read_state(s, &mut cache));
        if let Err(e) = &state {
            s.known().failure = Some(e.clone());
        }
        s.out.msg(Msg::View(state));
    }
}

fn page_loop(s: &Shared, requests: &Receiver<PageRequest>) {
    let mut pages = Pages::new(s.deps.clone());
    while let Ok(request) = requests.recv() {
        pages.prune();
        let result = guarded(|| Ok(pages.serve(&request))).unwrap_or_else(|e| PageResult {
            id: request.id,
            page: Err(e),
        });
        s.out.msg(Msg::Page(request.instance, result));
    }
}

fn search_loop(s: &Shared, requests: &Receiver<SearchRequest>) {
    while let Ok(mut request) = requests.recv() {
        // The model ignores an answer for an old id: only the newest request is read.
        while let Ok(newer) = requests.try_recv() {
            request = newer;
        }
        let result =
            guarded(|| Ok(pages::search(&s.deps, &request))).unwrap_or_else(|e| SearchResult {
                id: request.id,
                instance: request.instance.clone(),
                found: Err(e),
            });
        s.out.msg(Msg::Found(result));
    }
}
