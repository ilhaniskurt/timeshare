//! The model of the viewer: `update(Msg) -> Vec<Effect>`. It does no I/O and reads no
//! clock: time comes in with `Tick`, and everything slow is an [`Effect`] that the worker
//! thread runs and answers with a [`Msg`].
//!
//! Contract with the worker (Task 12), besides the one of [`crate::view::log_pane`]:
//! - `Refresh` is answered by one `View`; at most one is in flight. The snapshot has the
//!   end offset of the log of every instance of the view (`deps.logs.end_offset`).
//! - `BeginRun`, `Restart`, `Join`, `LeaveAndQuit` and `LeaveStopAndQuit` are answered by
//!   one `Done` each. It names the action and the target of the effect (`Effect::target`),
//!   and the model removes exactly that pending entry, so answers may come in any order.
//!   `Renew` has no answer.
//! - `Done { action: Leave, result: Ok(text), .. }` quits, and `farewell` has the text for
//!   the normal screen.

use crate::view::actions::Action;
use crate::view::history::Dir;
use crate::view::keys::{self, Intent, Mode};
use crate::view::log_pane::{LogPane, PageRequest, PageResult, SearchRequest, SearchResult};
use crate::view::tabs::Tabs;
use crate::view::ui;
use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::usecases::project_view::{ProjectView, Relation, RunRow};
use timeshare_domain::dev_run::{DevRunEnd, DevRunFailure, DevRunRecord, DevRunStep};
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::{InstanceState, ReadinessOutcome};
use timeshare_domain::session::{HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

/// How often the state is read.
const REFRESH_EVERY: Duration = Duration::from_millis(500);
/// How often the human session is renewed, at most.
const RENEW_EVERY: Duration = Duration::from_mins(1);
/// How long a status line stays.
const STATUS_FOR: Duration = Duration::from_secs(5);
/// The `code` of a failure when a service did not come up.
const READINESS_FAILED: &str = "readiness_failed";
/// The rows of one wheel step.
const WHEEL_ROWS: i64 = 3;

/// One read of the state: the view and the end offset of each instance's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) view: ProjectView,
    pub(crate) log_ends: BTreeMap<InstanceId, u64>,
}

#[derive(Clone, Debug)]
pub(crate) enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    /// The time of the tick, every 100 ms.
    Tick(Timestamp),
    View(Result<Snapshot, AppError>),
    Page(InstanceId, PageResult),
    Found(SearchResult),
    /// The answer to one action: `target` is the one of `Effect::target`.
    Done {
        action: Action,
        target: String,
        result: Result<String, AppError>,
    },
    /// SIGTERM, SIGINT or SIGHUP.
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Refresh,
    Page(PageRequest),
    Search(SearchRequest),
    /// Start a dev run of the profile.
    BeginRun(String),
    Restart(InstanceId),
    Join(InstanceId),
    /// Renew the session of the human.
    Renew,
    /// Cancel the launches and leave everything held in this project.
    LeaveAndQuit,
    /// `LeaveAndQuit`, then stop the instances of this project that the human started and
    /// nobody holds.
    LeaveStopAndQuit,
    /// Copy this text with OSC 52.
    Copy(String),
    Quit,
}

/// The tab bar of the last frame: the row of the bar and the columns of each tab. The
/// renderer hands it back with `Model::set_hit_map`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HitMap {
    pub(crate) row: u16,
    pub(crate) cells: Vec<(Range<u16>, usize)>,
}

impl HitMap {
    pub(crate) fn tab_at(&self, column: u16, row: u16) -> Option<usize> {
        if row != self.row {
            return None;
        }
        self.cells
            .iter()
            .find(|(columns, _)| columns.contains(&column))
            .map(|(_, tab)| *tab)
    }
}

/// The restart question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Confirm {
    pub(crate) instance: InstanceId,
    pub(crate) name: String,
    /// The labels of the other live holders.
    pub(crate) holders: Vec<String>,
}

/// What is open over the tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Overlay {
    None,
    /// The search box and its text.
    Search(String),
    Confirm(Confirm),
    /// The profile list of Home and the name of the selected profile.
    Profiles(String),
    Help,
}

#[derive(Debug)]
struct Status {
    text: String,
    at: Timestamp,
}

#[derive(Debug)]
pub(crate) struct Model {
    size: (u16, u16),
    now: Timestamp,
    pub(super) tabs: Tabs,
    pub(super) view: Option<ProjectView>,
    pub(super) view_error: Option<AppError>,
    warning: Option<String>,
    panes: BTreeMap<InstanceId, LogPane>,
    pane_size: (u16, u16),
    /// How many rows of Home are scrolled off; the renderer clamps it.
    home_scroll: usize,
    pub(super) overlay: Overlay,
    status: Option<Status>,
    hits: HitMap,
    refresh_in_flight: bool,
    last_refresh: Option<Timestamp>,
    last_renew: Option<Timestamp>,
    /// Actions that run: the action and its target.
    pub(super) pending: Vec<(Action, String)>,
    pub(super) farewell: Option<String>,
}

impl Model {
    pub(crate) fn new(size: (u16, u16), now: Timestamp) -> Self {
        Self {
            size,
            now,
            tabs: Tabs::new(),
            view: None,
            view_error: None,
            warning: None,
            panes: BTreeMap::new(),
            pane_size: ui::pane_size(size, false, None),
            home_scroll: 0,
            overlay: Overlay::None,
            status: None,
            hits: HitMap::default(),
            refresh_in_flight: false,
            last_refresh: None,
            last_renew: None,
            pending: Vec::new(),
            farewell: None,
        }
    }

    pub(crate) fn size(&self) -> (u16, u16) {
        self.size
    }

    /// How many rows of Home are scrolled off, at most `ui::home::max_scroll`.
    pub(crate) fn home_scroll(&self) -> usize {
        self.home_scroll
    }

    /// The size of the log area, which the layout of the renderer gives.
    #[cfg(test)]
    pub(crate) fn pane_size(&self) -> (u16, u16) {
        self.pane_size
    }

    /// The time of the last tick.
    pub(crate) fn now(&self) -> Timestamp {
        self.now
    }

    pub(crate) fn tabs(&self) -> &Tabs {
        &self.tabs
    }

    pub(crate) fn selected(&self) -> usize {
        self.tabs.selected()
    }

    /// The last good view.
    pub(crate) fn view(&self) -> Option<&ProjectView> {
        self.view.as_ref()
    }

    /// Why the last read of the state failed, with a note that the data is the old one.
    pub(crate) fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub(crate) fn status(&self) -> Option<&str> {
        self.status.as_ref().map(|s| s.text.as_str())
    }

    pub(crate) fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    /// The log pane of the selected tab; none on Home and before the first selection.
    pub(crate) fn pane(&self) -> Option<&LogPane> {
        self.panes
            .get(self.tabs.get(self.tabs.selected())?.instance.as_ref()?)
    }

    /// The text for the normal screen after a leave that worked.
    pub(crate) fn farewell(&self) -> Option<&str> {
        self.farewell.as_deref()
    }

    /// The failure of the newest dev run of this checkout that asked for the service of
    /// tab `index`, when that run failed.
    ///
    /// A tab whose instance is ready, and became so after the run ended, shows none: the
    /// failure is old news there. A readiness failure belongs to the tab of the service that
    /// did not come up, not to the other tabs of the run.
    pub(crate) fn failure_of(&self, index: usize) -> Option<&DevRunFailure> {
        let service = self.tabs.get(index)?.service.as_ref()?;
        let run = newest_run(self.view.as_ref()?, service)?;
        let Some((ended_at, DevRunEnd::Failed(failure))) = &run.record.end else {
            return None;
        };
        if self.came_up_after(index, *ended_at) {
            return None;
        }
        if failure.code == READINESS_FAILED
            && failed_service(&run.record, failure).is_some_and(|failed| failed != *service)
        {
            return None;
        }
        Some(failure)
    }

    /// Whether the instance of tab `index` is ready and was started or got ready after `end`.
    fn came_up_after(&self, index: usize, end: Timestamp) -> bool {
        self.tabs.row(index).is_some_and(|row| {
            let inst = &row.instance;
            inst.state == InstanceState::Ready
                && (inst.started_at > end || inst.last_ready_at.is_some_and(|at| at > end))
        })
    }

    /// The dev runs of the project that failed, newest first, for Home.
    pub(crate) fn failed_runs(&self) -> Vec<(&RunRow, &DevRunFailure)> {
        let Some(view) = &self.view else {
            return Vec::new();
        };
        view.runs
            .iter()
            .rev()
            .filter_map(|run| match &run.record.end {
                Some((_, DevRunEnd::Failed(failure))) => Some((run, failure)),
                Some((_, DevRunEnd::Succeeded | DevRunEnd::Cancelled)) | None => None,
            })
            .collect()
    }

    /// The renderer tells where it put the tab bar.
    pub(crate) fn set_hit_map(&mut self, hits: HitMap) {
        self.hits = hits;
    }

    /// Takes the log area that the layout gives the selected tab, and tells the panes. The
    /// area depends on the size, on whether the tab shows an instance (it has a panel) and
    /// on the failure text above the log; so it follows a resize, a new tab and a new view.
    fn sync_pane_size(&mut self) {
        let index = self.tabs.selected();
        let has_instance = self.tabs.row(index).is_some();
        let (width, height) = ui::pane_size(self.size, has_instance, self.failure_of(index));
        self.pane_size = (width, height);
        for pane in self.panes.values_mut() {
            pane.set_size(width, height);
        }
    }

    pub(crate) fn update(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::Mouse(mouse) => self.on_mouse(mouse),
            Msg::Resize(width, height) => {
                self.size = (width, height);
                self.sync_pane_size();
                Vec::new()
            }
            Msg::Tick(now) => self.on_tick(now),
            Msg::View(result) => self.on_view(result),
            Msg::Page(instance, result) => self.on_page(&instance, result),
            Msg::Found(result) => self.on_found(result),
            Msg::Done {
                action,
                target,
                result,
            } => self.on_done(action, &target, result),
            Msg::Stop => vec![Effect::Quit],
        }
    }

    pub(super) fn say(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            at: self.now,
        });
    }

    fn on_tick(&mut self, now: Timestamp) -> Vec<Effect> {
        self.now = now;
        if self
            .status
            .as_ref()
            .is_some_and(|s| now.since(s.at) >= STATUS_FOR)
        {
            self.status = None;
        }
        let mut effects = Vec::new();
        if !self.refresh_in_flight && due(self.last_refresh, now, REFRESH_EVERY) {
            self.refresh_in_flight = true;
            self.last_refresh = Some(now);
            effects.push(Effect::Refresh);
        }
        if self.holds_as_live_human() && due(self.last_renew, now, RENEW_EVERY) {
            self.last_renew = Some(now);
            effects.push(Effect::Renew);
        }
        effects.extend(self.page(true));
        effects
    }

    /// The caller is a human with a live claim on an instance of the project, in the last
    /// good view.
    fn holds_as_live_human(&self) -> bool {
        let Some(view) = &self.view else { return false };
        view.worktrees
            .iter()
            .flat_map(|w| &w.instances)
            .filter(|row| row.relation != Relation::ViewOnly)
            .flat_map(|row| &row.holders)
            .any(|h| {
                h.line.is_caller
                    && h.line.kind == HolderKind::Human
                    && h.line.liveness == Liveness::Live
            })
    }

    fn on_view(&mut self, result: Result<Snapshot, AppError>) -> Vec<Effect> {
        self.refresh_in_flight = false;
        match result {
            Ok(snapshot) => {
                self.tabs.sync(&snapshot.view);
                self.tabs.note_log_ends(&snapshot.log_ends);
                self.view = Some(snapshot.view);
                self.view_error = None;
                self.warning = None;
            }
            Err(e) => {
                let kept = if self.view.is_some() {
                    "; showing the last data"
                } else {
                    ""
                };
                self.warning = Some(format!("could not read the state: {e}{kept}"));
                self.view_error = Some(e);
            }
        }
        self.sync_pane_size();
        Vec::new()
    }

    fn on_page(&mut self, instance: &InstanceId, result: PageResult) -> Vec<Effect> {
        let Some(pane) = self.panes.get_mut(instance) else {
            return Vec::new();
        };
        let outcome = pane.apply_page(result);
        if let Some(text) = outcome.status {
            self.say(text);
        }
        outcome.next.into_iter().map(Effect::Page).collect()
    }

    fn on_found(&mut self, result: SearchResult) -> Vec<Effect> {
        let Some(pane) = self.panes.get_mut(&result.instance) else {
            return Vec::new();
        };
        let outcome = pane.apply_found(result);
        let mut effects: Vec<Effect> = outcome.request.into_iter().map(Effect::Search).collect();
        if outcome.jumped {
            effects.extend(pane.want_page(false).map(Effect::Page));
        }
        if let Some(text) = outcome.status {
            self.say(text);
        }
        effects
    }

    fn on_mouse(&mut self, mouse: MouseEvent) -> Vec<Effect> {
        if self.overlay != Overlay::None {
            return Vec::new();
        }
        if mouse.kind == MouseEventKind::ScrollUp {
            self.scroll(-WHEEL_ROWS)
        } else if mouse.kind == MouseEventKind::ScrollDown {
            self.scroll(WHEEL_ROWS)
        } else if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            match self.hits.tab_at(mouse.column, mouse.row) {
                Some(index) => self.select(index),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        }
    }

    fn mode(&self) -> Mode {
        match self.overlay {
            Overlay::None => Mode::Normal,
            Overlay::Search(_) => Mode::Input,
            Overlay::Confirm(_) => Mode::Confirm,
            Overlay::Profiles(_) => Mode::Profiles,
            Overlay::Help => Mode::Help,
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(intent) = keys::intent(key, self.mode()) else {
            return Vec::new();
        };
        if intent == Intent::Quit {
            return vec![Effect::Quit];
        }
        if intent == Intent::LeaveAndQuit {
            return self.leave(false);
        }
        if intent == Intent::LeaveStopAndQuit {
            return self.leave(true);
        }
        match self.mode() {
            Mode::Normal => self.normal(intent),
            Mode::Input => self.search_box(intent),
            Mode::Confirm => self.confirm(intent),
            Mode::Profiles => self.profile_keys(intent),
            Mode::Help => {
                if intent == Intent::Cancel {
                    self.overlay = Overlay::None;
                }
                Vec::new()
            }
        }
    }

    fn normal(&mut self, intent: Intent) -> Vec<Effect> {
        let rows = i64::from(self.pane_size.1.saturating_sub(1).max(1));
        if self.tabs.selected() == 0 {
            match intent {
                Intent::Up => return self.scroll_home(-1),
                Intent::Down => return self.scroll_home(1),
                Intent::PageUp => return self.scroll_home(-rows),
                Intent::PageDown => return self.scroll_home(rows),
                Intent::Top => return self.scroll_home(i64::MIN),
                Intent::Bottom => return self.scroll_home(i64::MAX),
                Intent::Quit
                | Intent::LeaveAndQuit
                | Intent::LeaveStopAndQuit
                | Intent::Tab(_)
                | Intent::NextTab
                | Intent::PrevTab
                | Intent::Follow
                | Intent::Search
                | Intent::NextMatch
                | Intent::PrevMatch
                | Intent::Select
                | Intent::Copy
                | Intent::Restart
                | Intent::Join
                | Intent::Profiles
                | Intent::Help
                | Intent::Accept
                | Intent::Cancel
                | Intent::Yes
                | Intent::Char(_)
                | Intent::Backspace => {}
            }
        }
        match intent {
            Intent::Tab(n) => self.select(n),
            Intent::NextTab => self.select(self.tabs.step(true)),
            Intent::PrevTab => self.select(self.tabs.step(false)),
            Intent::Up => self.line_step(false),
            Intent::Down => self.line_step(true),
            Intent::PageUp => self.scroll(-rows),
            Intent::PageDown => self.scroll(rows),
            Intent::Top => self.with_pane(LogPane::jump_to_start),
            Intent::Bottom => self.with_pane(|p| p.set_follow(true)),
            Intent::Follow => self.toggle_follow(),
            Intent::Search => {
                if self.pane().is_some() {
                    self.overlay = Overlay::Search(String::new());
                }
                Vec::new()
            }
            Intent::NextMatch => self.repeat_search(Dir::Forward),
            Intent::PrevMatch => self.repeat_search(Dir::Back),
            Intent::Select => self.begin_selection(),
            Intent::Copy => self.copy(),
            Intent::Restart => self.restart(),
            Intent::Join => self.join(),
            Intent::Profiles => self.open_profiles(),
            Intent::Help => {
                self.overlay = Overlay::Help;
                Vec::new()
            }
            Intent::Cancel => {
                if let Some(pane) = self.pane_mut() {
                    pane.end_selection();
                }
                Vec::new()
            }
            Intent::Quit
            | Intent::LeaveAndQuit
            | Intent::LeaveStopAndQuit
            | Intent::Accept
            | Intent::Yes
            | Intent::Char(_)
            | Intent::Backspace => Vec::new(),
        }
    }

    fn pane_mut(&mut self) -> Option<&mut LogPane> {
        let id = self.tabs.get(self.tabs.selected())?.instance.clone()?;
        let size = self.pane_size;
        let pane = self.panes.entry(id.clone()).or_insert_with(|| {
            let mut pane = LogPane::new(id);
            pane.set_size(size.0, size.1);
            pane
        });
        Some(pane)
    }

    /// A page for the selected tab, when it has a log.
    fn page(&mut self, refresh: bool) -> Option<Effect> {
        self.pane_mut()?.want_page(refresh).map(Effect::Page)
    }

    /// Runs `change` on the pane of the selected tab and asks for the page it needs.
    fn with_pane(&mut self, change: impl FnOnce(&mut LogPane)) -> Vec<Effect> {
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        change(pane);
        self.page(false).into_iter().collect()
    }

    fn select(&mut self, index: usize) -> Vec<Effect> {
        if !self.tabs.select(index) {
            return Vec::new();
        }
        self.sync_pane_size();
        self.pane_mut();
        self.page(false).into_iter().collect()
    }

    fn scroll(&mut self, rows: i64) -> Vec<Effect> {
        if self.tabs.selected() == 0 {
            return self.scroll_home(rows);
        }
        self.with_pane(|pane| pane.scroll(rows))
    }

    /// Moves Home by `rows` (clamped to its height; the extremes go to the ends).
    fn scroll_home(&mut self, rows: i64) -> Vec<Effect> {
        let max = ui::home::max_scroll(self);
        let at = i64::try_from(self.home_scroll.min(max)).unwrap_or(i64::MAX);
        let moved = at
            .saturating_add(rows)
            .clamp(0, i64::try_from(max).unwrap_or(i64::MAX));
        self.home_scroll = usize::try_from(moved).unwrap_or(0);
        Vec::new()
    }

    /// An arrow: the selection grows by a line, else the view moves by a row.
    fn line_step(&mut self, down: bool) -> Vec<Effect> {
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        if !pane.selecting() {
            return self.scroll(if down { 1 } else { -1 });
        }
        let status = pane.extend_selection(down);
        if let Some(text) = status {
            self.say(text);
        }
        self.page(false).into_iter().collect()
    }

    fn toggle_follow(&mut self) -> Vec<Effect> {
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        let on = !pane.follow();
        pane.set_follow(on);
        if on {
            self.page(false).into_iter().collect()
        } else {
            Vec::new()
        }
    }

    fn repeat_search(&mut self, dir: Dir) -> Vec<Effect> {
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        if let Some(request) = pane.repeat_search(dir) {
            return vec![Effect::Search(request)];
        }
        self.say("no search yet: press / to search");
        Vec::new()
    }

    fn search_box(&mut self, intent: Intent) -> Vec<Effect> {
        let Overlay::Search(text) = &mut self.overlay else {
            return Vec::new();
        };
        if let Intent::Char(c) = intent {
            text.push(c);
        } else if intent == Intent::Backspace {
            text.pop();
        } else if intent == Intent::Cancel {
            self.overlay = Overlay::None;
        } else if intent == Intent::Accept {
            let needle = std::mem::take(text);
            self.overlay = Overlay::None;
            return self.start_search(&needle);
        }
        Vec::new()
    }

    fn start_search(&mut self, needle: &str) -> Vec<Effect> {
        if needle.is_empty() {
            return Vec::new();
        }
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        vec![Effect::Search(pane.start_search(needle, Dir::Forward))]
    }

    fn begin_selection(&mut self) -> Vec<Effect> {
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        if !pane.begin_selection() {
            self.say("nothing to select yet");
        }
        Vec::new()
    }

    fn copy(&mut self) -> Vec<Effect> {
        let Some(pane) = self.pane_mut() else {
            return Vec::new();
        };
        let Some((text, count)) = pane.copy_text() else {
            return Vec::new();
        };
        pane.end_selection();
        let lines = if count == 1 { "line" } else { "lines" };
        self.say(format!("copied {count} {lines}"));
        vec![Effect::Copy(text)]
    }
}

/// The newest dev run of this checkout that asked for `service` or has a step for it.
pub(crate) fn newest_run<'a>(view: &'a ProjectView, service: &ServiceName) -> Option<&'a RunRow> {
    view.runs
        .iter()
        .rev()
        .find(|r| r.record.checkout == view.here && r.record.covers(service))
}

/// The service a readiness failure is about: the one the message names, else the last one in
/// the history that was committed and did not become ready.
fn failed_service(record: &DevRunRecord, failure: &DevRunFailure) -> Option<ServiceName> {
    let named = record
        .requested
        .iter()
        .chain(record.history.iter().map(|line| &line.service))
        .find(|s| {
            failure
                .message
                .starts_with(&format!("{} did not become ready", s.0))
        });
    if let Some(named) = named {
        return Some(named.clone());
    }
    let latest = record.latest();
    record
        .history
        .iter()
        .rev()
        .map(|line| &line.service)
        .find(|s| match latest.get(*s) {
            Some(DevRunStep::Committed { .. }) => true,
            Some(DevRunStep::Ready { outcome, .. }) => !matches!(
                outcome,
                ReadinessOutcome::Answered | ReadinessOutcome::Listening
            ),
            Some(DevRunStep::Planned { .. } | DevRunStep::Waiting { .. }) | None => false,
        })
        .cloned()
}

fn due(last: Option<Timestamp>, now: Timestamp, every: Duration) -> bool {
    last.is_none_or(|l| now < l || now.since(l) >= every)
}

#[cfg(test)]
mod tests;
