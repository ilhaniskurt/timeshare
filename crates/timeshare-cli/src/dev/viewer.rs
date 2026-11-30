//! The inline `dev` viewer: a list, then one log (or all of them) printed as it grows.
//!
//! One `current_thread` runtime. One blocking task owns every read of the terminal: it
//! reads keys with a short timeout and also runs the pager, so nothing reads the
//! terminal while `less` runs, and it drops the keys typed meanwhile. While `less` runs
//! the viewer writes nothing and does not exit: log output, a restart result and a
//! detach wait until the pager closes. The task restores the terminal when it ends. The
//! viewer never clears the screen and never switches to the alternate screen.

use super::render::{header, holders_line, list_line, prefix, status_word, take_lines};
use crate::commands::HolderView;
use crate::commands::up::{ServiceView, service_text, up_error_text};
use crate::signals::StopSignals;
use std::cell::Cell;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::ports::session::CallerHint;
use timeshare_app::ports::terminal::{Key, Terminal};
use timeshare_app::usecases::claims_view::holder_lines;
use timeshare_app::usecases::dev::{DevSession, TailLog};
use timeshare_app::usecases::restart::{RestartRequest, restart};
use timeshare_app::usecases::take::Take;
use timeshare_app::usecases::up::ServiceReport;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::session::SessionKey;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

/// How long one key read waits, and how often the followed logs are read.
const TICK: Duration = Duration::from_millis(100);
/// The lines replayed when a log is selected.
const REPLAY: usize = 50;
const DETACHED: &str = "detached; processes keep running (timeshare dev down to stop)";
const SELECT_FIRST: &str = "select a service first (1-9)";
const KEYS: &str = "keys: 1-9 log · a all · r restart · h holders · l less · q detach";

/// What the terminal task reports.
enum Input {
    Key(Key),
    PagerDone(io::Result<()>),
    Failed(io::Error),
}

/// What the viewer asks the terminal task to do.
enum Command {
    Pager(PathBuf),
}

/// The log (or logs) being followed.
enum Follow {
    Nothing,
    One(TailLog),
    /// One follower per service, with its partial last line.
    All(Vec<(String, TailLog, Vec<u8>)>),
}

/// Why the loop ended.
enum End {
    Detach,
    Failed(String),
}

/// Whether `less` has the terminal, and what waits until it closes.
#[expect(
    clippy::large_enum_variant,
    reason = "a viewer has one `Pager` for its whole run, so a `Box` would add an allocation and save nothing"
)]
enum Pager {
    Closed,
    Open {
        /// A restart result that came while the pager was open.
        held_restart: Option<Result<ServiceReport, AppError>>,
        /// A detach that came while the pager was open.
        held_end: Option<End>,
    },
}

impl Pager {
    const fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    /// Closes the pager and returns what it held: a restart result and an end.
    fn close(&mut self) -> (Option<Result<ServiceReport, AppError>>, Option<End>) {
        match std::mem::replace(self, Self::Closed) {
            Self::Open {
                held_restart,
                held_end,
            } => (held_restart, held_end),
            Self::Closed => (None, None),
        }
    }
}

/// Stops the terminal task when the viewer ends, also when it panics. A dropped runtime
/// waits for its blocking tasks, so the task must stop. Once the task runs, it does the
/// last restore (after a pager, if one is open). Before that, this guard does it.
struct Restore {
    term: Arc<dyn Terminal>,
    stop: Arc<AtomicBool>,
    task_started: Arc<AtomicBool>,
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if !self.task_started.load(Ordering::SeqCst) {
            restore_terminal(self.term.as_ref());
        }
    }
}

/// Leaves cbreak when the terminal task ends, however it ends.
struct LeaveCbreak<'a>(&'a dyn Terminal);

impl Drop for LeaveCbreak<'_> {
    fn drop(&mut self) {
        restore_terminal(self.0);
    }
}

/// Leaves cbreak from a `Drop`, which also runs during a panic.
#[expect(
    clippy::let_underscore_must_use,
    reason = "`drop` cannot return an error, and a terminal that cannot be restored cannot show a message about it"
)]
fn restore_terminal(term: &dyn Terminal) {
    let _ = term.leave_cbreak();
}

/// Writes for the user at the terminal.
#[expect(
    clippy::let_underscore_must_use,
    reason = "the terminal is the viewer's only output: a write to it that failed cannot be shown anywhere"
)]
fn put(term: &dyn Terminal, bytes: &[u8]) {
    let _ = term.write(bytes);
}

/// The interactive viewer of `timeshare dev`.
pub struct Viewer {
    deps: Deps,
    session: DevSession,
    term: Arc<dyn Terminal>,
    caller: Option<SessionKey>,
    selected: Option<usize>,
    follow: Follow,
    restarting: Option<JoinHandle<Result<ServiceReport, AppError>>>,
    pager: Pager,
    /// Whether the last byte written was a newline (or nothing was written yet).
    at_line_start: Cell<bool>,
}

impl Viewer {
    /// A viewer of the services that `dev_attach` started or joined.
    pub fn new(deps: Deps, session: DevSession, term: Box<dyn Terminal>) -> Self {
        let caller = deps
            .sessions
            .resolve(&CallerHint::default())
            .ok()
            .map(|c| c.key());
        Self {
            deps,
            session,
            term: Arc::from(term),
            caller,
            selected: None,
            follow: Follow::Nothing,
            restarting: None,
            pager: Pager::Closed,
            at_line_start: Cell::new(true),
        }
    }

    /// Runs until `q`, Ctrl+C, the end of the input or SIGINT/SIGTERM/SIGHUP. The
    /// processes keep running and the human claim stays. Exit 0 on a detach.
    pub fn run(self) -> ExitCode {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => return self.fail(&format!("cannot start the runtime: {e}")),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let task_started = Arc::new(AtomicBool::new(false));
        let restore = Restore {
            term: Arc::clone(&self.term),
            stop: Arc::clone(&stop),
            task_started: Arc::clone(&task_started),
        };
        let term = Arc::clone(&self.term);
        let (end, task) = rt.block_on(self.drive(Arc::clone(&stop), task_started));
        stop.store(true, Ordering::SeqCst);
        if let Some(task) = task {
            // No pager is open here, so the task ends within one key read and restores
            // the terminal.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an error here means that the terminal task panicked; its guard restored the terminal, and the viewer ends in both cases"
            )]
            let _ = rt.block_on(task);
        }
        drop(restore);
        // A restart that still runs is not waited for. Its store writes are atomic, and
        // the supervisor completes the restart on its own; only its printed result is lost.
        rt.shutdown_timeout(Duration::from_millis(500));
        match end {
            End::Detach => {
                put(term.as_ref(), format!("{DETACHED}\n").as_bytes());
                ExitCode::SUCCESS
            }
            End::Failed(why) => {
                put(
                    term.as_ref(),
                    format!("timeshare: {why}\n{DETACHED}\n").as_bytes(),
                );
                ExitCode::FAILURE
            }
        }
    }

    fn fail(&self, why: &str) -> ExitCode {
        self.write(format!("timeshare: {why}\n").as_bytes());
        ExitCode::FAILURE
    }

    /// Sets up and runs the loop. Returns the terminal task when it was started.
    async fn drive(
        mut self,
        stop: Arc<AtomicBool>,
        task_started: Arc<AtomicBool>,
    ) -> (End, Option<JoinHandle<()>>) {
        // Before the first read: a signal from now on detaches instead of killing us.
        let mut stops = match StopSignals::new() {
            Ok(stops) => stops,
            Err(e) => return (End::Failed(format!("cannot watch signals: {e}")), None),
        };
        if let Err(e) = self.term.enter_cbreak() {
            return (End::Failed(e.to_string()), None);
        }
        self.print_list();
        let (inputs, mut input_rx) = unbounded_channel();
        let (commands, command_rx) = std_mpsc::channel();
        let term = Arc::clone(&self.term);
        task_started.store(true, Ordering::SeqCst);
        let task = tokio::task::spawn_blocking(move || {
            let _restore = LeaveCbreak(&*term);
            terminal_task(&*term, &inputs, &command_rx, &stop);
        });
        let mut tick = tokio::time::interval(TICK);
        let end = loop {
            tokio::select! {
                () = stops.recv() => if let Some(end) = self.end_unless_paging(End::Detach) {
                    break end;
                },
                input = input_rx.recv() => match input {
                    Some(Input::Key(key)) => {
                        if self.pager.is_open() {
                            continue;
                        }
                        if let Some(end) = self.on_key(key, &commands) {
                            break end;
                        }
                    }
                    Some(Input::PagerDone(result)) => {
                        let (held_restart, held_end) = self.pager.close();
                        if let Err(e) = result {
                            self.line(&format!("timeshare: cannot open the pager: {e}"));
                        }
                        if let Some(end) = held_end {
                            break end;
                        }
                        if let Some(done) = held_restart {
                            self.print_restart(done);
                        }
                    }
                    Some(Input::Failed(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        break End::Detach;
                    }
                    Some(Input::Failed(e)) => {
                        break End::Failed(format!("cannot read keys: {e}"));
                    }
                    None => break End::Failed("the key reader stopped".into()),
                },
                done = wait_restart(&mut self.restarting) => {
                    self.restarting = None;
                    match &mut self.pager {
                        Pager::Open { held_restart, .. } => *held_restart = Some(done),
                        Pager::Closed => self.print_restart(done),
                    }
                }
                // While the pager is open the followers keep their offsets, so the lines
                // written meanwhile print after it closes.
                _ = tick.tick(), if !self.pager.is_open() => self.poll_logs(),
            }
        };
        // The detach line that `run` prints starts on a line of its own.
        if !self.at_line_start.get() {
            self.write(b"\n");
        }
        (end, Some(task))
    }

    /// `end`, or `None` while the pager is open: the end then waits until it closes.
    fn end_unless_paging(&mut self, end: End) -> Option<End> {
        match &mut self.pager {
            Pager::Closed => Some(end),
            Pager::Open { held_end, .. } => {
                held_end.get_or_insert(end);
                None
            }
        }
    }

    /// Handles one key; `Some` ends the viewer.
    fn on_key(&mut self, key: Key, commands: &std_mpsc::Sender<Command>) -> Option<End> {
        match key {
            Key::Char('q') | Key::CtrlC => return Some(End::Detach),
            Key::Digit(n) => self.select(usize::from(n)),
            Key::Char('a') => self.select_all(),
            Key::Char('r') => self.restart_selected(),
            Key::Char('h') => self.print_holders(),
            Key::Char('l') => match self.selected_service() {
                Some(i) => {
                    let id = &self.session.services[i].1;
                    if commands
                        .send(Command::Pager(self.deps.logs.path(id)))
                        .is_ok()
                    {
                        self.pager = Pager::Open {
                            held_restart: None,
                            held_end: None,
                        };
                    }
                }
                None => self.line(SELECT_FIRST),
            },
            Key::Char(_) | Key::Other => {}
        }
        None
    }

    /// Writes `bytes` and remembers whether they ended a line.
    fn write(&self, bytes: &[u8]) {
        if let Some(last) = bytes.last() {
            put(self.term.as_ref(), bytes);
            self.at_line_start.set(*last == b'\n');
        }
    }

    /// Writes `text` on a line of its own, after ending a partial line of log output.
    fn line(&self, text: &str) {
        let lead = if self.at_line_start.get() { "" } else { "\n" };
        self.write(format!("{lead}{text}\n").as_bytes());
    }

    fn print_list(&self) {
        let now = self.deps.clock.now();
        let mut out = String::from("\n");
        for (i, (service, id, url)) in self.session.services.iter().enumerate() {
            let inst = self.deps.store.instance(id).ok().flatten();
            let holders = inst.as_ref().map_or(0, |inst| {
                holder_lines(&self.deps, inst, self.caller.as_ref(), now).len()
            });
            let status = status_word(inst.as_ref());
            out.push_str(&list_line(i + 1, &service.0, url, status, holders));
            out.push('\n');
        }
        out.push_str(KEYS);
        out.push('\n');
        self.write(out.as_bytes());
    }

    /// The index of the selected single service, if any.
    fn selected_service(&self) -> Option<usize> {
        match self.follow {
            Follow::All(_) => None,
            Follow::Nothing | Follow::One(_) => self.selected,
        }
    }

    fn select(&mut self, n: usize) {
        let Some(i) = n
            .checked_sub(1)
            .filter(|i| *i < self.session.services.len())
        else {
            return;
        };
        let (service, id, url) = self.session.services[i].clone();
        self.selected = Some(i);
        self.follow = Follow::Nothing;
        // Attach before the header: what is written once the header shows is followed.
        let replayed = TailLog::replay(&self.deps, &id, REPLAY);
        self.line(&header(&service.0, &url));
        match replayed {
            Ok((bytes, tail)) => {
                self.write(&bytes);
                self.follow = Follow::One(tail);
            }
            Err(e) => self.line(&format!(
                "timeshare: cannot read the log of {}: {e}",
                service.0
            )),
        }
    }

    fn select_all(&mut self) {
        // Attach to every log before the header, as `select` does.
        let replayed: Vec<_> = self
            .session
            .services
            .iter()
            .map(|(service, id, _)| (service, TailLog::replay(&self.deps, id, REPLAY)))
            .collect();
        self.line("── all services ──");
        let mut tails = Vec::new();
        for (service, replay) in replayed {
            match replay {
                Ok((bytes, tail)) => {
                    let mut pending = Vec::new();
                    self.write_prefixed(&service.0, &mut pending, &bytes);
                    tails.push((service.0.clone(), tail, pending));
                }
                Err(e) => {
                    self.line(&format!(
                        "timeshare: cannot read the log of {}: {e}",
                        service.0
                    ));
                }
            }
        }
        self.follow = Follow::All(tails);
    }

    fn write_prefixed(&self, service: &str, pending: &mut Vec<u8>, bytes: &[u8]) {
        let lines = take_lines(pending, bytes);
        if lines.is_empty() {
            return;
        }
        let mut out = Vec::new();
        for line in lines {
            out.extend_from_slice(prefix(service).as_bytes());
            out.extend_from_slice(&line);
        }
        self.write(&out);
    }

    fn poll_logs(&mut self) {
        let mut follow = std::mem::replace(&mut self.follow, Follow::Nothing);
        let mut failed = None;
        match &mut follow {
            Follow::Nothing => {}
            Follow::One(tail) => match tail.poll(&self.deps) {
                Ok(bytes) if !bytes.is_empty() => {
                    self.write(&bytes);
                }
                Ok(_) => {}
                Err(e) => failed = Some(e),
            },
            Follow::All(tails) => {
                for (service, tail, pending) in tails.iter_mut() {
                    match tail.poll(&self.deps) {
                        Ok(bytes) => self.write_prefixed(service, pending, &bytes),
                        Err(e) => failed = Some(e),
                    }
                }
            }
        }
        match failed {
            // Following stops, so the error is printed once and not every tick.
            Some(e) => self.line(&format!(
                "timeshare: cannot read the log: {e}; select again"
            )),
            None => self.follow = follow,
        }
    }

    fn restart_selected(&mut self) {
        let Some(i) = self.selected_service() else {
            return self.line(SELECT_FIRST);
        };
        if self.restarting.is_some() {
            return self.line("a restart is still running");
        }
        let (service, id, _) = self.session.services[i].clone();
        let Some(checkout) = self.checkout_of(&id) else {
            return self.line(&format!("{} is gone; run timeshare dev again", service.0));
        };
        self.line(&format!("restarting {}…", service.0));
        let deps = self.deps.clone();
        self.restarting = Some(tokio::task::spawn_blocking(move || {
            restart_as_human(&deps, &checkout, service)
        }));
    }

    fn checkout_of(&self, id: &InstanceId) -> Option<PathBuf> {
        let inst = self.deps.store.instance(id).ok().flatten()?;
        Some(inst.key.checkout)
    }

    fn print_restart(&self, done: Result<ServiceReport, AppError>) {
        match done {
            Ok(report) => self.line(&service_text(&ServiceView::from(&report))),
            Err(e) => {
                let text = up_error_text(&e);
                self.write(text.as_bytes());
            }
        }
    }

    fn print_holders(&self) {
        let Some(i) = self.selected_service() else {
            return self.line(SELECT_FIRST);
        };
        let (service, id, _) = &self.session.services[i];
        let now = self.deps.clock.now();
        let lines = match self.deps.store.instance(id) {
            Ok(Some(inst)) => holder_lines(&self.deps, &inst, self.caller.as_ref(), now),
            Ok(None) => Vec::new(),
            Err(e) => return self.line(&format!("timeshare: {e}")),
        };
        let views: Vec<HolderView> = lines.iter().map(HolderView::from).collect();
        self.line(&holders_line(&service.0, &views));
    }
}

/// Restarts `service` in the instance's own checkout, as the caller (the human).
fn restart_as_human(
    deps: &Deps,
    checkout: &std::path::Path,
    service: ServiceName,
) -> Result<ServiceReport, AppError> {
    let req = RestartRequest {
        cwd: checkout.to_path_buf(),
        hint: CallerHint::default(),
        service,
        take: Take::default(),
    };
    restart(deps, &req)
}

/// The result of the running restart; never ready when none runs.
async fn wait_restart(
    running: &mut Option<JoinHandle<Result<ServiceReport, AppError>>>,
) -> Result<ServiceReport, AppError> {
    match running {
        Some(handle) => match handle.await {
            Ok(result) => result,
            Err(e) => Err(AppError::Internal(format!("the restart failed: {e}"))),
        },
        None => std::future::pending().await,
    }
}

/// The only reader of the terminal: keys with a short timeout, and the pager between two
/// reads. Ends when the viewer stops, its channels close, or a read fails.
fn terminal_task(
    term: &dyn Terminal,
    inputs: &UnboundedSender<Input>,
    commands: &std_mpsc::Receiver<Command>,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::SeqCst) {
        match commands.try_recv() {
            Ok(Command::Pager(path)) => {
                let result = term.run_pager(&path);
                // Keys typed for less, or queued before it, are not for the viewer.
                if let Err(e) = drain_keys(term) {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a closed channel means that the viewer already ended, and this task returns on the next line"
                    )]
                    let _ = inputs.send(Input::Failed(e));
                    return;
                }
                if inputs.send(Input::PagerDone(result)).is_err() {
                    return;
                }
                continue;
            }
            Err(std_mpsc::TryRecvError::Disconnected) => return,
            Err(std_mpsc::TryRecvError::Empty) => {}
        }
        let input = match term.read_key(TICK) {
            Ok(Some(key)) => Input::Key(key),
            Ok(None) => continue,
            Err(e) => Input::Failed(e),
        };
        let failed = matches!(input, Input::Failed(_));
        if inputs.send(input).is_err() || failed {
            return;
        }
    }
}

fn drain_keys(term: &dyn Terminal) -> io::Result<()> {
    while term.read_key(Duration::ZERO)?.is_some() {}
    Ok(())
}
