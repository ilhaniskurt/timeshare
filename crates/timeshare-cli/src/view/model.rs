//! The model of the viewer: `update(Msg) -> Vec<Effect>`. It does no I/O and reads no
//! clock: time comes in with `Tick`, and everything slow is an [`Effect`] that the worker
//! thread runs and answers with a [`Msg`].
//!
//! Contract with the worker (Task 12), besides the one of [`crate::view::log_pane`]:
//! - `Refresh` is answered by one `View`; at most one is in flight. The snapshot has the
//!   end offset of the log of every instance of the view (`deps.logs.end_offset`).
//! - `BeginRun`, `Restart`, `Join` and `LeaveAndQuit` are answered by one `Done` each, in
//!   the order of the effects of the same kind. `Renew` has no answer.
//! - `Done(Leave, Ok(text))` quits, and `farewell` has the text for the normal screen.

use crate::view::history::Dir;
use crate::view::keys::{self, Intent, Mode};
use crate::view::log_pane::{LogPane, PageRequest, PageResult, SearchRequest, SearchResult};
use crate::view::tabs::{Tab, Tabs};
use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_app::usecases::project_view::{InstanceRow, ProjectView, Relation, RunRow};
use timeshare_domain::dev_run::{DevRunEnd, DevRunFailure};
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::InstanceState;
use timeshare_domain::session::{HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

/// How often the state is read.
const REFRESH_EVERY: Duration = Duration::from_millis(500);
/// How often the human session is renewed, at most.
const RENEW_EVERY: Duration = Duration::from_mins(1);
/// How long a status line stays.
const STATUS_FOR: Duration = Duration::from_secs(5);
/// The rows of one wheel step.
const WHEEL_ROWS: i64 = 3;

/// What a worker does and answers with `Done`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    BeginRun,
    Restart,
    Join,
    Leave,
}

impl Action {
    const fn verb(self) -> &'static str {
        match self {
            Self::BeginRun => "launch",
            Self::Restart => "restart",
            Self::Join => "join",
            Self::Leave => "leave",
        }
    }
}

/// One read of the state: the view and the end offset of each instance's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub view: ProjectView,
    pub log_ends: BTreeMap<InstanceId, u64>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    /// The time of the tick, every 100 ms.
    Tick(Timestamp),
    View(Result<Snapshot, AppError>),
    Page(InstanceId, PageResult),
    Found(SearchResult),
    Done(Action, Result<String, AppError>),
    /// SIGTERM, SIGINT or SIGHUP.
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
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
    /// Copy this text with OSC 52.
    Copy(String),
    Quit,
}

/// The tab bar of the last frame: the row of the bar and the columns of each tab. The
/// renderer hands it back with `Model::set_hit_map`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HitMap {
    pub row: u16,
    pub cells: Vec<(Range<u16>, usize)>,
}

impl HitMap {
    pub fn tab_at(&self, column: u16, row: u16) -> Option<usize> {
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
pub struct Confirm {
    pub instance: InstanceId,
    pub name: String,
    /// The labels of the other live holders.
    pub holders: Vec<String>,
}

/// What is open over the tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overlay {
    None,
    /// The search box and its text.
    Search(String),
    Confirm(Confirm),
    /// The profile list of Home and the selected row.
    Profiles(usize),
    Help,
}

#[derive(Debug)]
struct Status {
    text: String,
    at: Timestamp,
}

#[derive(Debug)]
pub struct Model {
    cwd: PathBuf,
    size: (u16, u16),
    now: Timestamp,
    tabs: Tabs,
    view: Option<ProjectView>,
    view_error: Option<AppError>,
    warning: Option<String>,
    panes: BTreeMap<InstanceId, LogPane>,
    pane_size: (u16, u16),
    overlay: Overlay,
    status: Option<Status>,
    hits: HitMap,
    refresh_in_flight: bool,
    last_refresh: Option<Timestamp>,
    last_renew: Option<Timestamp>,
    /// Actions that run: the action and its target.
    pending: Vec<(Action, String)>,
    farewell: Option<String>,
}

impl Model {
    pub fn new(cwd: PathBuf, size: (u16, u16), now: Timestamp) -> Self {
        Self {
            cwd,
            size,
            now,
            tabs: Tabs::new(),
            view: None,
            view_error: None,
            warning: None,
            panes: BTreeMap::new(),
            pane_size: estimate(size),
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

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    pub fn tabs(&self) -> &Tabs {
        &self.tabs
    }

    pub fn selected(&self) -> usize {
        self.tabs.selected()
    }

    /// The last good view.
    pub fn view(&self) -> Option<&ProjectView> {
        self.view.as_ref()
    }

    /// Why the last read of the state failed, with a note that the data is the old one.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_ref().map(|s| s.text.as_str())
    }

    pub fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    /// The log pane of the selected tab; none on Home and before the first selection.
    pub fn pane(&self) -> Option<&LogPane> {
        self.panes
            .get(self.tabs.get(self.tabs.selected())?.instance.as_ref()?)
    }

    /// The text for the normal screen after a leave that worked.
    pub fn farewell(&self) -> Option<&str> {
        self.farewell.as_deref()
    }

    /// The failure of the newest dev run of this checkout that asked for the service of
    /// tab `index`, when that run failed.
    pub fn failure_of(&self, index: usize) -> Option<&DevRunFailure> {
        let service = self.tabs.get(index)?.service.as_ref()?;
        let view = self.view.as_ref()?;
        let run = view
            .runs
            .iter()
            .rev()
            .find(|r| r.record.checkout == view.here && r.record.covers(service))?;
        match &run.record.end {
            Some((_, DevRunEnd::Failed(failure))) => Some(failure),
            Some((_, DevRunEnd::Succeeded | DevRunEnd::Cancelled)) | None => None,
        }
    }

    /// The dev runs of the project that failed, newest first, for Home.
    pub fn failed_runs(&self) -> Vec<(&RunRow, &DevRunFailure)> {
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
    pub fn set_hit_map(&mut self, hits: HitMap) {
        self.hits = hits;
    }

    /// The renderer tells the size of the log area of the frame it drew.
    pub fn set_pane_size(&mut self, width: u16, height: u16) {
        self.pane_size = (width, height);
        for pane in self.panes.values_mut() {
            pane.set_size(width, height);
        }
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::Mouse(mouse) => self.on_mouse(mouse),
            Msg::Resize(width, height) => {
                self.size = (width, height);
                let (w, h) = estimate(self.size);
                self.set_pane_size(w, h);
                Vec::new()
            }
            Msg::Tick(now) => self.on_tick(now),
            Msg::View(result) => self.on_view(result),
            Msg::Page(instance, result) => self.on_page(&instance, result),
            Msg::Found(result) => self.on_found(result),
            Msg::Done(action, result) => self.on_done(action, result),
            Msg::Stop => vec![Effect::Quit],
        }
    }

    fn say(&mut self, text: impl Into<String>) {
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

    fn on_done(&mut self, action: Action, result: Result<String, AppError>) -> Vec<Effect> {
        if let Some(at) = self.pending.iter().position(|(a, _)| *a == action) {
            self.pending.remove(at);
        }
        match result {
            Ok(text) if action == Action::Leave => {
                self.farewell = Some(text);
                vec![Effect::Quit]
            }
            Ok(text) => {
                self.say(text);
                Vec::new()
            }
            Err(e) => {
                self.say(format!("{} failed: {e}", action.verb()));
                Vec::new()
            }
        }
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
            return self.leave();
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
        match intent {
            Intent::Tab(n) => self.select(n),
            Intent::NextTab => self.select(self.tabs.step(true)),
            Intent::PrevTab => self.select(self.tabs.step(false)),
            Intent::Up => self.line_step(false),
            Intent::Down => self.line_step(true),
            Intent::PageUp => self.scroll(-rows),
            Intent::PageDown => self.scroll(rows),
            Intent::Top => self.with_pane(LogPane::to_start),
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
        self.pane_mut();
        self.page(false).into_iter().collect()
    }

    fn scroll(&mut self, rows: i64) -> Vec<Effect> {
        self.with_pane(|pane| pane.scroll(rows))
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

    /// Takes `action` on `target` when the same one does not run. `label` is for the status.
    fn begin(&mut self, action: Action, target: &str, label: &str) -> bool {
        if self
            .pending
            .iter()
            .any(|(a, t)| *a == action && t == target)
        {
            self.say(format!("{} {label} is already running", action.verb()));
            return false;
        }
        self.pending.push((action, target.to_owned()));
        true
    }

    fn leave(&mut self) -> Vec<Effect> {
        if !self.begin(Action::Leave, "project", "of the project") {
            return Vec::new();
        }
        vec![Effect::LeaveAndQuit]
    }

    /// The tab of an instance, for `r` and `j`: its row, or a status why there is none.
    fn instance_row(&mut self) -> Option<(Tab, InstanceRow)> {
        let index = self.tabs.selected();
        let tab = self.tabs.get(index)?.clone();
        tab.service.as_ref()?;
        let Some(row) = self.tabs.row(index).cloned() else {
            self.say(format!("{} has no instance yet", tab.name));
            return None;
        };
        if tab.gone {
            self.say(format!("{} has stopped", tab.name));
            return None;
        }
        Some((tab, row))
    }

    fn restart(&mut self) -> Vec<Effect> {
        let Some((tab, row)) = self.instance_row() else {
            return Vec::new();
        };
        if row.relation == Relation::ViewOnly {
            self.say(format!(
                "you do not hold {}: join it first, press j",
                tab.name
            ));
            return Vec::new();
        }
        let holders: Vec<String> = row
            .holders
            .iter()
            .filter(|h| !h.line.is_caller && h.line.liveness == Liveness::Live)
            .map(|h| h.line.label.clone())
            .collect();
        let instance = row.instance.id;
        if holders.is_empty() {
            return self.send_restart(instance, &tab.name);
        }
        self.overlay = Overlay::Confirm(Confirm {
            instance,
            name: tab.name,
            holders,
        });
        Vec::new()
    }

    fn send_restart(&mut self, instance: InstanceId, name: &str) -> Vec<Effect> {
        if !self.begin(Action::Restart, &instance.0, name) {
            return Vec::new();
        }
        vec![Effect::Restart(instance)]
    }

    fn confirm(&mut self, intent: Intent) -> Vec<Effect> {
        let Overlay::Confirm(confirm) = self.overlay.clone() else {
            return Vec::new();
        };
        if intent == Intent::Yes {
            self.overlay = Overlay::None;
            return self.send_restart(confirm.instance, &confirm.name);
        }
        if intent == Intent::Cancel {
            self.overlay = Overlay::None;
        }
        Vec::new()
    }

    fn join(&mut self) -> Vec<Effect> {
        let Some((tab, row)) = self.instance_row() else {
            return Vec::new();
        };
        if row.relation != Relation::ViewOnly {
            self.say(format!("you already hold {}", tab.name));
            return Vec::new();
        }
        let running = matches!(
            row.instance.state,
            InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting
        );
        if !running {
            self.say(format!("{} does not run: nothing to join", tab.name));
            return Vec::new();
        }
        let instance = row.instance.id;
        if !self.begin(Action::Join, &instance.0, &tab.name) {
            return Vec::new();
        }
        vec![Effect::Join(instance)]
    }

    /// The profiles of the last good view, or why there is no list.
    fn profile_list(&self) -> Result<&[ProfileView], String> {
        if let Some(AppError::Config(e)) = &self.view_error {
            return Err(format!("config error: {e}; no profiles to show"));
        }
        match &self.view {
            Some(view) if view.profiles.is_empty() => Err("this project has no profiles".into()),
            Some(view) => Ok(&view.profiles),
            None => Err("the profiles are not read yet".into()),
        }
    }

    fn open_profiles(&mut self) -> Vec<Effect> {
        if self.tabs.selected() != 0 {
            return Vec::new();
        }
        match self.profile_list() {
            Ok(_) => self.overlay = Overlay::Profiles(0),
            Err(text) => self.say(text),
        }
        Vec::new()
    }

    fn profile_keys(&mut self, intent: Intent) -> Vec<Effect> {
        let Overlay::Profiles(selected) = self.overlay else {
            return Vec::new();
        };
        let count = self.profile_list().map_or(0, <[ProfileView]>::len);
        if intent == Intent::Up {
            self.overlay = Overlay::Profiles(selected.saturating_sub(1));
        } else if intent == Intent::Down {
            self.overlay = Overlay::Profiles((selected + 1).min(count.saturating_sub(1)));
        } else if intent == Intent::Cancel {
            self.overlay = Overlay::None;
        } else if intent == Intent::Accept {
            return self.begin_run(selected);
        }
        Vec::new()
    }

    fn begin_run(&mut self, selected: usize) -> Vec<Effect> {
        self.overlay = Overlay::None;
        let Some(name) = self
            .profile_list()
            .ok()
            .and_then(|list| list.get(selected))
            .map(|p| p.name.clone())
        else {
            return Vec::new();
        };
        if !self.begin(Action::BeginRun, &name, &format!("of profile {name}")) {
            return Vec::new();
        }
        vec![Effect::BeginRun(name)]
    }
}

/// The log area before the renderer says: the screen without the bars.
fn estimate((width, height): (u16, u16)) -> (u16, u16) {
    (width, height.saturating_sub(3).max(1))
}

fn due(last: Option<Timestamp>, now: Timestamp, every: Duration) -> bool {
    last.is_none_or(|l| now.since(l) >= every)
}

#[cfg(test)]
mod tests;
