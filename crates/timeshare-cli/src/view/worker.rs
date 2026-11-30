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

use crate::view::actions::Action;
use crate::view::log_pane::{PageRequest, PageResult, SearchRequest, SearchResult};
use crate::view::model::{Effect, Msg, Snapshot};
use crate::view::screen::take_other_panic;
use pages::Pages;
use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::usecases::dev_run::{begin_dev_run, cancel_dev_runs};
use timeshare_app::usecases::join_instance::join_instance;
use timeshare_app::usecases::leave::{Target, leave};
use timeshare_app::usecases::project_view::{
    ProjectView, WorktreeCache, project_view, renew_if_held,
};
use timeshare_app::usecases::restart::{RestartRequest, restart};
use timeshare_app::usecases::take::Take;
use timeshare_domain::ids::{InstanceId, ProjectId};
use tokio::sync::mpsc::UnboundedSender;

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

/// What the last good view knew: the project and the service of each instance.
#[derive(Default)]
struct Known {
    project: Option<ProjectId>,
    services: BTreeMap<InstanceId, String>,
}

impl Known {
    fn update(&mut self, view: &ProjectView) {
        self.project = Some(view.project.clone());
        for row in view.worktrees.iter().flat_map(|w| &w.instances) {
            self.services
                .insert(row.instance.id.clone(), row.instance.key.service.0.clone());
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

/// What every thread of the worker has.
#[derive(Clone)]
struct Shared {
    deps: Deps,
    cwd: PathBuf,
    out: Mailbox,
    known: Arc<Mutex<Known>>,
}

impl Shared {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        let shared = Shared {
            deps,
            cwd,
            out,
            known: Arc::new(Mutex::new(Known::default())),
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
        match effect {
            Effect::Refresh => self.ended_if(self.refreshes.send(()).is_err(), "state"),
            Effect::Page(request) => self.ended_if(self.pages.send(request).is_err(), "page"),
            Effect::Search(request) => {
                self.ended_if(self.searches.send(request).is_err(), "search");
            }
            Effect::BeginRun(profile) => self.action(Action::BeginRun, move |s| {
                begin_dev_run(&s.deps, &s.cwd, Some(&profile))
                    .map(|_| format!("launching profile {profile}"))
            }),
            Effect::Restart(id) => self.action(Action::Restart, move |s| restart_instance(s, &id)),
            Effect::Join(id) => self.action(Action::Join, move |s| {
                join_instance(&s.deps, &s.cwd, &id)?;
                Ok(format!("joined {}", s.known().name_of(&id)))
            }),
            Effect::LeaveAndQuit => self.action(Action::Leave, leave_project),
            Effect::Renew => self.renew(),
            Effect::Copy(_) | Effect::Quit => {}
        }
    }

    /// A thread that is gone cannot be replaced: the viewer ends with the reason.
    fn ended_if(&self, gone: bool, thread: &str) {
        if gone {
            self.shared
                .out
                .failed(format!("the {thread} thread has ended"));
        }
    }

    /// Runs `work` on a thread of its own and answers with its `Done`.
    fn action(
        &self,
        action: Action,
        work: impl FnOnce(&Shared) -> Result<String, AppError> + Send + 'static,
    ) {
        let shared = self.shared.clone();
        let started = thread::Builder::new()
            .name("view-action".into())
            .spawn(move || {
                let result = guarded(|| work(&shared));
                shared.out.msg(Msg::Done(action, result));
            });
        if let Err(e) = started {
            let err = AppError::Internal(format!("cannot start a thread: {e}"));
            self.shared.out.msg(Msg::Done(action, Err(err)));
        }
    }

    /// Renews the session of the human. It has no answer; a failure shows at the next
    /// refresh, as the claims that the session lost.
    fn renew(&self) {
        let shared = self.shared.clone();
        let project = shared.known().project.clone();
        let Some(project) = project else { return };
        spawn(&self.shared.out, "view-renew", move || {
            renew_if_held(&shared.deps, &project).ok();
        });
    }
}

fn spawn(out: &Mailbox, name: &str, work: impl FnOnce() + Send + 'static) {
    let started = thread::Builder::new().name(name.into()).spawn(work);
    if let Err(e) = started {
        out.failed(format!("cannot start the {name} thread: {e}"));
    }
}

/// The text of a panic: what the hook saw of it, else its payload.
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
        take: Take::default(),
        instance: Some(id.clone()),
    };
    let report = restart(&s.deps, &request)?;
    Ok(format!("restarted {} on {}", service.0, report.url))
}

/// Cancels the launches of the project, then leaves everything the caller holds in it. The
/// project is the one of the last good view, so a config that no longer parses still lets
/// the launches be cancelled. The text lists what was left, one line each.
fn leave_project(s: &Shared) -> Result<String, AppError> {
    let project = s.known().project.clone().ok_or_else(|| {
        AppError::Internal("the project is not loaded yet; try again in a moment".into())
    })?;
    cancel_dev_runs(&s.deps, &project, None)?;
    let left = leave(&s.deps, &s.cwd, &CallerHint::default(), Target::Project)?;
    if left.is_empty() {
        return Ok("nothing to leave".into());
    }
    let known = s.known();
    let lines: Vec<String> = left
        .iter()
        .map(|id| format!("left {}", known.name_of(id)))
        .collect();
    Ok(lines.join("\n"))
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
