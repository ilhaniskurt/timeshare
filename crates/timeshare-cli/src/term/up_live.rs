//! The live rows of `up`, `restart` and `dev up`: what each service is doing, drawn on stderr
//! while the command waits. A [`Board`] holds the state; it is the observer of `up` and
//! `restart`, and `dev up` feeds it from the lines of a dev run. [`Area`] draws it.
//!
//! ```text
//!   ✔ api  ready     http://localhost:7078  started  4.3s
//!   ⠹ web  starting  http://localhost:5199           12s
//!     │ vite: pre-bundling dependencies…
//!   ○ db   waits for web
//! ```

use super::block::INDENT;
use super::live::{Live, Tick, fit_rows};
use super::look::Look;
use super::table::mark;
use super::{Line, Tone};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use timeshare_app::deps::Deps;
use timeshare_app::error::AppError;
use timeshare_app::usecases::logs::tail_of;
use timeshare_app::usecases::up::UpAction;
use timeshare_app::usecases::up_observer::{CommittedStep, UpObserver};
use timeshare_domain::dev_run::{DevRunLine, DevRunStep, DevRunVerb};
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::ReadinessOutcome;

/// A starting row reads the log of its instance at most this often.
const LOG_EVERY: Duration = Duration::from_millis(500);
/// The first frame shows after this long, so a command that answers at once draws nothing.
const FIRST_FRAME: Duration = Duration::from_millis(120);
/// A wait of this many milliseconds or less is not shown as the time a service took; the
/// plain lines of `dev up` use the same limit.
pub(crate) const QUICK_MS: u64 = 500;
/// How many lines of the log one read looks at, to find the last one with text.
const LOG_LINES: usize = 8;
const GAP: &str = "  ";
const LABEL_FROM: Duration = Duration::from_secs(1);

/// Where one service is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Waits for the services before it.
    Pending,
    Starting {
        instance: InstanceId,
        url: String,
        since: Instant,
        /// The last line of its log with text, and when the log was read last.
        log: Option<String>,
        polled: Option<Instant>,
        action: &'static str,
    },
    Done {
        outcome: ReadinessOutcome,
        url: String,
        action: &'static str,
        /// How long it took after the commit; `None` when there was nothing to wait for.
        took: Option<Duration>,
    },
}

/// One service of the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub service: String,
    pub waits_for: Vec<String>,
    /// The services that the committed instance waits for before it launches (its hold).
    pub waiting_for: Option<Vec<String>>,
    /// Who started a joined instance, else the branch it runs.
    pub note: Option<String>,
    pub stage: Stage,
}

#[derive(Default)]
struct State {
    rows: Vec<Row>,
}

impl State {
    fn row(&mut self, service: &str) -> &mut Row {
        let at = self.rows.iter().position(|r| r.service == service);
        let at = at.unwrap_or_else(|| {
            self.rows.push(Row {
                service: service.to_owned(),
                waits_for: Vec::new(),
                waiting_for: None,
                note: None,
                stage: Stage::Pending,
            });
            self.rows.len() - 1
        });
        &mut self.rows[at]
    }
}

/// The state of a run, shared between the thread that waits and the one that draws.
#[derive(Clone, Default)]
pub(crate) struct Board {
    state: Arc<Mutex<State>>,
}

fn locked(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How an `up` action is told to a person.
const fn action_word(action: &UpAction) -> &'static str {
    match action {
        UpAction::Joined | UpAction::JoinedDespiteMismatch { .. } => "joined",
        UpAction::Started => "started",
        UpAction::RestartedCrashed | UpAction::Restarted => "restarted",
        UpAction::Reconnected { .. } => "reconnected",
    }
}

impl Board {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn plan(&self, services: &[(String, Vec<String>)]) {
        let mut state = locked(&self.state);
        for (service, waits_for) in services {
            state.row(service).waits_for.clone_from(waits_for);
        }
    }

    fn hold(&self, service: &str, waits_for: &[String]) {
        locked(&self.state).row(service).waiting_for = Some(waits_for.to_vec());
    }

    /// Whether `service` shows a hold.
    fn held(&self, service: &str) -> bool {
        let state = locked(&self.state);
        state
            .rows
            .iter()
            .find(|r| r.service == service)
            .is_some_and(|r| r.waiting_for.is_some())
    }

    /// The hold of `service` is over: its instance launched.
    fn release(&self, service: &str) {
        locked(&self.state).row(service).waiting_for = None;
    }

    fn commit(
        &self,
        (service, instance): (&str, &InstanceId),
        url: &str,
        action: &'static str,
        now: Instant,
    ) {
        let mut state = locked(&self.state);
        let row = state.row(service);
        if matches!(row.stage, Stage::Pending) {
            row.stage = Stage::Starting {
                instance: instance.clone(),
                url: url.to_owned(),
                since: now,
                log: None,
                polled: None,
                action,
            };
        }
    }

    fn set_note(&self, service: &str, started_by: Option<&str>, branch: Option<&str>) {
        let note = started_by
            .map(|by| format!("started by {by}"))
            .or_else(|| branch.map(str::to_owned));
        locked(&self.state).row(service).note = note;
    }

    /// `took` is how long the wait lasted when it is known (a dev run says it); else the
    /// time since the commit.
    fn settle(
        &self,
        service: &str,
        outcome: ReadinessOutcome,
        took: Option<Duration>,
        now: Instant,
    ) {
        let mut state = locked(&self.state);
        let row = state.row(service);
        row.waiting_for = None;
        let (url, action, since) = match &row.stage {
            Stage::Starting {
                url, action, since, ..
            } => (url.clone(), *action, Some(*since)),
            Stage::Done { url, action, .. } => (url.clone(), *action, None),
            Stage::Pending => (String::new(), "", None),
        };
        let took = took
            .or_else(|| since.map(|s| now.saturating_duration_since(s)))
            .filter(|d| *d > Duration::from_millis(QUICK_MS));
        row.stage = Stage::Done {
            outcome,
            url,
            action,
            took,
        };
    }

    /// Takes one line of a dev run, as `follow_dev_run` gives it.
    pub(crate) fn apply(&self, line: &DevRunLine, now: Instant) {
        let service = line.service.0.as_str();
        match &line.step {
            DevRunStep::Planned { waits_for } => {
                let waits = waits_for.iter().map(|s| s.0.clone()).collect();
                self.plan(&[(service.to_owned(), waits)]);
            }
            DevRunStep::Waiting { waits_for } => {
                let waits: Vec<String> = waits_for.iter().map(|s| s.0.clone()).collect();
                self.hold(service, &waits);
            }
            DevRunStep::Committed {
                instance,
                url,
                verb,
                branch,
                started_by,
            } => {
                self.commit((service, instance), url, verb.as_str(), now);
                let by = started_by
                    .as_deref()
                    .filter(|_| *verb == DevRunVerb::Joined);
                self.set_note(service, by, branch.as_deref());
            }
            DevRunStep::Ready {
                outcome, after_ms, ..
            } => self.settle(
                service,
                *outcome,
                Some(Duration::from_millis(*after_ms)),
                now,
            ),
        }
    }

    /// The rows now.
    pub(crate) fn rows(&self) -> Vec<Row> {
        locked(&self.state).rows.clone()
    }

    /// The instances whose log is due to be read, marked as read at `now`: the rows that start.
    fn due_logs(&self, now: Instant) -> Vec<(String, InstanceId)> {
        let mut state = locked(&self.state);
        let mut due = Vec::new();
        for row in &mut state.rows {
            if let Stage::Starting {
                instance, polled, ..
            } = &mut row.stage
                && polled.is_none_or(|p| now.saturating_duration_since(p) >= LOG_EVERY)
            {
                *polled = Some(now);
                due.push((row.service.clone(), instance.clone()));
            }
        }
        due
    }

    fn set_log(&self, service: &str, line: Option<String>) {
        let mut state = locked(&self.state);
        if let Stage::Starting { log, .. } = &mut state.row(service).stage
            && line.is_some()
        {
            *log = line;
        }
    }

    /// The lines of the area: `label` while no service is known, else one row for each
    /// service.
    fn lines(&self, label: &str, tick: &Tick, now: Instant) -> Vec<Line> {
        let rows = self.rows();
        if rows.is_empty() {
            return vec![waiting(label, tick)];
        }
        rows_fitted(&rows, tick, now)
    }
}

impl UpObserver for Board {
    fn planned(&self, services: &[(ServiceName, Vec<ServiceName>)]) -> Result<(), AppError> {
        let plan: Vec<(String, Vec<String>)> = services
            .iter()
            .map(|(s, w)| (s.0.clone(), w.iter().map(|x| x.0.clone()).collect()))
            .collect();
        self.plan(&plan);
        Ok(())
    }

    fn committed(&self, step: &CommittedStep) -> Result<(), AppError> {
        let id = (step.service.0.as_str(), &step.instance);
        self.commit(id, &step.url, action_word(&step.action), Instant::now());
        let joined = matches!(
            step.action,
            UpAction::Joined | UpAction::JoinedDespiteMismatch { .. }
        );
        let by = step.started_by.as_deref().filter(|_| joined);
        self.set_note(&step.service.0, by, step.branch.as_deref());
        Ok(())
    }

    fn ready(&self, service: &ServiceName, outcome: ReadinessOutcome) -> Result<(), AppError> {
        self.settle(&service.0, outcome, None, Instant::now());
        Ok(())
    }

    fn waiting(&self, service: &ServiceName, waits_for: &[ServiceName]) -> Result<(), AppError> {
        let waits: Vec<String> = waits_for.iter().map(|s| s.0.clone()).collect();
        self.hold(&service.0, &waits);
        Ok(())
    }
    fn cancelled(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}

/// How long a wait took: `4.3s`, `1m 05s`.
pub(crate) fn took_text(d: Duration) -> String {
    // Rounded to a tenth as the plain lines of `dev up` do.
    let tenths = (d.as_millis() + 50) / 100;
    let secs = tenths / 10;
    if secs < 60 {
        format!("{secs}.{}s", tenths % 10)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// The time of a running wait, whole seconds: `12s`, `1m 05s`.
pub(crate) fn clock_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

fn indent() -> Line {
    Line::new().text(Tone::Plain, " ".repeat(INDENT))
}

fn padded(line: Line, cells: usize) -> Line {
    let room = cells.saturating_sub(line.width());
    line.text(Tone::Plain, " ".repeat(room))
}

/// `⠹ label` and, after a second, how long it lasts.
fn waiting(label: &str, tick: &Tick) -> Line {
    let mut line = indent()
        .append(mark::spinner(tick.frame))
        .text(Tone::Plain, format!(" {label}"));
    if tick.elapsed >= LABEL_FROM {
        line = line.text(Tone::Dim, format!("  {}", clock_text(tick.elapsed)));
    }
    line
}

/// The mark and the tone of the state word of a service that is done.
fn state_of(outcome: ReadinessOutcome) -> (Line, Tone) {
    match outcome {
        ReadinessOutcome::Answered => (mark::ok(), Tone::Good),
        ReadinessOutcome::Listening => (mark::warn(), Tone::Warn),
        ReadinessOutcome::TimedOut | ReadinessOutcome::Exited { .. } => (mark::fail(), Tone::Bad),
    }
}

/// The cells of one row, before they are laid out in columns.
struct Cells {
    mark: Line,
    service: Line,
    /// The text that stands in place of the other cells, for a row that waits.
    only: Option<Line>,
    state: Line,
    url: Line,
    action: Line,
    time: Line,
}

fn cells_of(row: &Row, frame: usize, now: Instant) -> Cells {
    let service = Line::new().text(Tone::Bold, row.service.as_str());
    let blank = Line::new();
    match &row.stage {
        Stage::Pending => Cells {
            mark: mark::pending(),
            service,
            only: Some(Line::new().text(Tone::Dim, waits_text(&row.waits_for))),
            state: blank.clone(),
            url: blank.clone(),
            action: blank.clone(),
            time: blank,
        },
        Stage::Starting { url, since, .. } => Cells {
            mark: mark::spinner(frame),
            service,
            only: row
                .waiting_for
                .as_deref()
                .map(|names| Line::new().text(Tone::Dim, waiting_text(names))),
            state: Line::new().text(Tone::Warn, "starting"),
            url: Line::new().text(Tone::Info, url.as_str()),
            action: blank,
            time: Line::new().text(Tone::Dim, clock_text(now.saturating_duration_since(*since))),
        },
        Stage::Done {
            outcome,
            url,
            action,
            took,
        } => {
            let (mark, tone) = state_of(*outcome);
            Cells {
                mark,
                service,
                only: None,
                state: Line::new().text(tone, outcome.word()),
                url: Line::new().text(Tone::Info, url.as_str()),
                action: Line::new().text(Tone::Plain, *action),
                time: Line::new().text(Tone::Dim, took.map_or_default(took_text)),
            }
        }
    }
}

/// `waiting for api, db`; `waiting` when there is no name.
pub(crate) fn waiting_text(waiting_for: &[String]) -> String {
    if waiting_for.is_empty() {
        "waiting".to_owned()
    } else {
        format!("waiting for {}", waiting_for.join(", "))
    }
}

fn waits_text(waits_for: &[String]) -> String {
    if waits_for.is_empty() {
        "waits".to_owned()
    } else {
        format!("waits for {}", waits_for.join(", "))
    }
}

/// The columns that fit. What a narrow terminal drops goes in this order: the action, then
/// the state word (the mark says it), then the time; the URL is cut by the clip.
#[derive(Clone, Copy)]
struct Shown {
    action: bool,
    state: bool,
    time: bool,
}

fn widths(cells: &[Cells], pick: impl Fn(&Cells) -> &Line) -> usize {
    cells
        .iter()
        .filter(|c| c.only.is_none())
        .map(|c| pick(c).width())
        .max()
        .unwrap_or(0)
}

fn shown_for(cells: &[Cells], room: usize) -> Shown {
    let named = cells.iter().map(|c| c.service.width()).max().unwrap_or(0);
    let columns = [
        widths(cells, |c| &c.state),
        widths(cells, |c| &c.url),
        widths(cells, |c| &c.action),
        widths(cells, |c| &c.time),
    ];
    let total = |shown: Shown| {
        let mut parts = vec![2 + named];
        if shown.state {
            parts.push(columns[0]);
        }
        parts.push(columns[1]);
        if shown.action {
            parts.push(columns[2]);
        }
        if shown.time {
            parts.push(columns[3]);
        }
        let parts: Vec<usize> = parts.into_iter().filter(|w| *w > 0).collect();
        parts.iter().sum::<usize>() + GAP.len() * parts.len().saturating_sub(1)
    };
    let mut shown = Shown {
        action: true,
        state: true,
        time: true,
    };
    for drop in [
        |s: &mut Shown| s.action = false,
        |s: &mut Shown| s.state = false,
        |s: &mut Shown| s.time = false,
    ] {
        if total(shown) <= room {
            break;
        }
        drop(&mut shown);
    }
    shown
}

/// The rows of the services in columns, for a terminal `width` columns wide. A row that
/// starts shows the last line of its log under it, so that the area does not change height
/// when the first line arrives.
fn row_groups(rows: &[Row], frame: usize, width: usize, now: Instant) -> Vec<(u8, Vec<Line>)> {
    let cells: Vec<Cells> = rows.iter().map(|r| cells_of(r, frame, now)).collect();
    let shown = shown_for(&cells, width.saturating_sub(INDENT + 1));
    let named = cells.iter().map(|c| c.service.width()).max().unwrap_or(0);
    let state = widths(&cells, |c| &c.state);
    let url = widths(&cells, |c| &c.url);
    let action = widths(&cells, |c| &c.action);
    let mut groups = Vec::new();
    for (row, c) in rows.iter().zip(cells) {
        let mut lines = Vec::new();
        let rank = match row.stage {
            Stage::Done { .. } => 0,
            Stage::Pending => 1,
            Stage::Starting { .. } => 2,
        };
        let mut line = indent().append(c.mark).text(Tone::Plain, " ");
        line = line.append(padded(c.service, named));
        if let Some(only) = c.only {
            lines.push(line.text(Tone::Plain, GAP).append(only));
            lines.extend(log_row(row));
            groups.push((rank, lines));
            continue;
        }
        if shown.state {
            line = line.text(Tone::Plain, GAP).append(padded(c.state, state));
        }
        line = line.text(Tone::Plain, GAP).append(padded(c.url, url));
        if shown.action && action > 0 {
            line = line.text(Tone::Plain, GAP).append(padded(c.action, action));
        }
        if shown.time && c.time.width() > 0 {
            line = line.text(Tone::Plain, GAP).append(c.time);
        }
        lines.push(line);
        lines.extend(log_row(row));
        groups.push((rank, lines));
    }
    groups
}

/// The log row of a service that starts: always there, so that the area keeps its height.
fn log_row(row: &Row) -> Option<Line> {
    let Stage::Starting { log, .. } = &row.stage else {
        return None;
    };
    let gutter = Line::new().text(Tone::Dim, "│");
    let text = log.as_deref().unwrap_or_default();
    let mut under = indent().text(Tone::Plain, "  ").append(gutter);
    if !text.is_empty() {
        under = under.text(Tone::Dim, format!(" {text}"));
    }
    Some(under)
}

/// The rows of the services, all of them.
#[cfg(test)]
pub(crate) fn rows_lines(rows: &[Row], frame: usize, width: usize, now: Instant) -> Vec<Line> {
    row_groups(rows, frame, width, now)
        .into_iter()
        .flat_map(|(_, lines)| lines)
        .collect()
}

/// The rows of the services in at most `max` rows: finished services give way first, then
/// those that wait, and a dim `+N more` row says how many rows went.
fn rows_fitted(rows: &[Row], tick: &Tick, now: Instant) -> Vec<Line> {
    fit_rows(
        row_groups(rows, tick.frame, tick.width, now),
        tick.rows.saturating_sub(1),
    )
}

/// Reads the log of a starting instance for its row, and ends the hold of the row when the
/// instance launched. A read that fails is ignored.
fn poll_row(board: &Board, deps: &Deps, service: &str, id: &InstanceId) {
    let lines = tail_of(deps, id, LOG_LINES, false).unwrap_or_default();
    board.set_log(service, last_text(lines));
    if board.held(service) && launched(deps, id) {
        board.release(service);
    }
}

/// Whether the instance is stored with no hold: its supervisor launched it. A read that
/// fails says no.
fn launched(deps: &Deps, id: &InstanceId) -> bool {
    deps.store
        .instance(id)
        .ok()
        .flatten()
        .is_some_and(|inst| inst.hold.is_none())
}

/// The last line with text of `lines`.
fn last_text(lines: Vec<String>) -> Option<String> {
    lines
        .into_iter()
        .rev()
        .map(|l| l.trim().to_owned())
        .find(|l| !l.is_empty())
}

/// A [`Board`] drawn on stderr while this value lives. Dropping it erases the rows: do it
/// before anything else is written.
pub(crate) struct Area {
    board: Board,
    live: Live,
}

impl Area {
    /// Draws `board` with `label` over it until the first service is known. The first frame
    /// comes after 120 ms. The live thread reads the log of each starting instance every
    /// 500 ms; a read that fails is ignored.
    pub(crate) fn start(look: Look, deps: &Deps, board: Board, label: &str) -> Self {
        let deps = deps.clone();
        let label = label.to_owned();
        let shared = board.clone();
        let live = Live::start(look, FIRST_FRAME, move |tick| {
            let now = Instant::now();
            for (service, id) in shared.due_logs(now) {
                poll_row(&shared, &deps, &service, &id);
            }
            shared.lines(&label, &tick, now)
        });
        Self { board, live }
    }

    pub(crate) fn board(&self) -> &Board {
        &self.board
    }

    /// Erases the rows and returns what the board knew at the end.
    pub(crate) fn finish(self) -> Vec<Row> {
        let Self { board, live } = self;
        drop(live);
        board.rows()
    }
}

/// How long each service of `rows` took, for the ones that were waited for.
pub(crate) fn took_of(rows: &[Row]) -> BTreeMap<String, Duration> {
    rows.iter()
        .filter_map(|r| match &r.stage {
            Stage::Done {
                took: Some(took), ..
            } => Some((r.service.clone(), *took)),
            Stage::Done { took: None, .. } | Stage::Pending | Stage::Starting { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
