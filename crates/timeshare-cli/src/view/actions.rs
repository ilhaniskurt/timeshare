//! What the viewer asks a worker to do for the user: restart, join, launch a profile, leave.
//! An action runs on one target at a time: the same action on the same target is ignored
//! with a status until its `Done` comes.

use crate::view::keys::Intent;
use crate::view::model::{Confirm, Effect, Model, Overlay};
use crate::view::tabs::Tab;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev_run::ProfileView;
use timeshare_app::usecases::project_view::{InstanceRow, Relation};
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::InstanceState;
use timeshare_domain::session::Liveness;

/// What a worker does and answers with `Done`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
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

/// The target of a leave: the whole project.
const PROJECT: &str = "project";

impl Effect {
    /// The action that answers this effect with a `Done`, and its target: the profile, the
    /// instance, or the project. `None` for the effects that have no `Done`.
    pub(crate) fn target(&self) -> Option<(Action, String)> {
        match self {
            Self::BeginRun(profile) => Some((Action::BeginRun, profile.clone())),
            Self::Restart(id) => Some((Action::Restart, id.0.clone())),
            Self::Join(id) => Some((Action::Join, id.0.clone())),
            Self::LeaveAndQuit | Self::LeaveStopAndQuit => {
                Some((Action::Leave, PROJECT.to_owned()))
            }
            Self::Refresh
            | Self::Page(_)
            | Self::Search(_)
            | Self::Renew
            | Self::Copy(_)
            | Self::Quit => None,
        }
    }
}

impl Model {
    pub(super) fn on_done(
        &mut self,
        action: Action,
        target: &str,
        result: Result<String, AppError>,
    ) -> Vec<Effect> {
        if let Some(at) = self
            .pending
            .iter()
            .position(|(a, t)| *a == action && t == target)
        {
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

    /// A leave of the project; with `stop`, the instances the human started and nobody
    /// holds stop after it.
    pub(super) fn leave(&mut self, stop: bool) -> Vec<Effect> {
        if !self.begin(Action::Leave, PROJECT, "of the project") {
            return Vec::new();
        }
        vec![if stop {
            Effect::LeaveStopAndQuit
        } else {
            Effect::LeaveAndQuit
        }]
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

    pub(super) fn restart(&mut self) -> Vec<Effect> {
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

    pub(super) fn confirm(&mut self, intent: Intent) -> Vec<Effect> {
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

    pub(super) fn join(&mut self) -> Vec<Effect> {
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

    pub(super) fn open_profiles(&mut self) -> Vec<Effect> {
        if self.tabs.selected() != 0 {
            return Vec::new();
        }
        match self.profile_names() {
            Ok(names) => {
                if let Some(first) = names.into_iter().next() {
                    self.overlay = Overlay::Profiles(first);
                }
            }
            Err(text) => self.say(text),
        }
        Vec::new()
    }

    fn profile_names(&self) -> Result<Vec<String>, String> {
        self.profile_list()
            .map(|list| list.iter().map(|p| p.name.clone()).collect())
    }

    pub(super) fn profile_keys(&mut self, intent: Intent) -> Vec<Effect> {
        let Overlay::Profiles(selected) = self.overlay.clone() else {
            return Vec::new();
        };
        let names = self.profile_names().unwrap_or_default();
        let at = names.iter().position(|n| *n == selected);
        if intent == Intent::Up {
            self.overlay = Overlay::Profiles(pick(
                &names,
                at.map_or(0, |i| i.saturating_sub(1)),
                selected,
            ));
        } else if intent == Intent::Down {
            self.overlay = Overlay::Profiles(pick(&names, at.map_or(0, |i| i + 1), selected));
        } else if intent == Intent::Cancel {
            self.overlay = Overlay::None;
        } else if intent == Intent::Accept {
            self.overlay = Overlay::None;
            if at.is_some() {
                return self.begin_run(selected);
            }
        }
        Vec::new()
    }

    fn begin_run(&mut self, name: String) -> Vec<Effect> {
        if !self.begin(Action::BeginRun, &name, &format!("of profile {name}")) {
            return Vec::new();
        }
        vec![Effect::BeginRun(name)]
    }
}

/// The name at `index`, clamped to the list; `fallback` when the list is empty.
fn pick(names: &[String], index: usize, fallback: String) -> String {
    names
        .get(index.min(names.len().saturating_sub(1)))
        .cloned()
        .unwrap_or(fallback)
}
