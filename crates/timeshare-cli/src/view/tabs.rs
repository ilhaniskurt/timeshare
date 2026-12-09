//! The tabs of the viewer: Home, then the services of this checkout, then `┊`, then the
//! instances of other worktrees. A tab keeps its number and its place while the viewer is
//! open, and a stopped instance keeps its tab (grey) and its last row.

use crate::view::model::newest_run;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunState, WorktreeRow,
};
use timeshare_domain::dev_run::DevRunStep;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::InstanceState;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TabId {
    Home,
    /// The slot of a service of this checkout. It can show an instance of another checkout.
    Here(ServiceName),
    Instance(InstanceId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tab {
    pub(crate) id: TabId,
    /// `None` for Home, and for a slot that a dev run plans and that has no instance yet.
    pub(crate) instance: Option<InstanceId>,
    pub(crate) name: String,
    pub(crate) service: Option<ServiceName>,
    /// The instance wrote output while the tab was not selected.
    pub(crate) unread: bool,
    /// The instance crashed while the tab was not selected.
    pub(crate) crash_unseen: bool,
    /// The instance is no longer in the view.
    pub(crate) gone: bool,
}

impl Tab {
    fn home() -> Self {
        Self {
            id: TabId::Home,
            instance: None,
            name: "Home".into(),
            service: None,
            unread: false,
            crash_unseen: false,
            gone: false,
        }
    }
}

/// An instance of the view with the label of its checkout.
struct Live<'a> {
    row: &'a InstanceRow,
    label: String,
}

impl Live<'_> {
    fn id(&self) -> &InstanceId {
        &self.row.instance.id
    }

    fn service(&self) -> &ServiceName {
        &self.row.instance.key.service
    }

    /// The name in the slot of this checkout: the service, and the ordinal from 1 on.
    fn here_name(&self) -> String {
        match self.row.instance.key.ordinal {
            0 => self.service().0.clone(),
            n => format!("{}#{n}", self.service().0),
        }
    }

    /// The name of a tab of another place or of an instance in a variant: `web@main`, with
    /// the ordinal from 1 on and ` (variant)` last.
    fn name(&self) -> String {
        let name = match self.row.instance.key.ordinal {
            0 => format!("{}@{}", self.service().0, self.label),
            n => format!("{}@{}#{n}", self.service().0, self.label),
        };
        match &self.row.instance.key.variant {
            Some(variant) => format!("{name} ({})", variant.0),
            None => name,
        }
    }
}

/// The tabs, in order; the first is Home.
#[derive(Debug)]
pub(crate) struct Tabs {
    list: Vec<Tab>,
    /// The tabs of this checkout, after Home.
    here_count: usize,
    selected: usize,
    opened: bool,
    /// The last row of every instance that a view had.
    rows: BTreeMap<InstanceId, InstanceRow>,
    log_ends: BTreeMap<InstanceId, u64>,
    /// Instances that were selected a moment ago: the next log end is only a baseline, for
    /// the output that was on screen is not unread.
    settle: BTreeSet<InstanceId>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

impl Tabs {
    pub(crate) fn new() -> Self {
        Self {
            list: vec![Tab::home()],
            here_count: 0,
            selected: 0,
            opened: false,
            rows: BTreeMap::new(),
            log_ends: BTreeMap::new(),
            settle: BTreeSet::new(),
        }
    }

    pub(crate) fn tabs(&self) -> &[Tab] {
        &self.list
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    pub(crate) fn get(&self, index: usize) -> Option<&Tab> {
        self.list.get(index)
    }

    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// The index of the first tab after `┊`; the tab count when there is none.
    pub(crate) fn split(&self) -> usize {
        1 + self.here_count
    }

    /// The last row of the instance of tab `index`; it stays after the instance is gone.
    pub(crate) fn row(&self, index: usize) -> Option<&InstanceRow> {
        self.rows.get(self.list.get(index)?.instance.as_ref()?)
    }

    /// Selects tab `index` and clears its marks. `false` when there is no such tab.
    pub(crate) fn select(&mut self, index: usize) -> bool {
        if index >= self.list.len() {
            return false;
        }
        if index != self.selected
            && let Some(id) = self.list[self.selected].instance.clone()
        {
            self.settle.insert(id);
        }
        let tab = &mut self.list[index];
        tab.unread = false;
        tab.crash_unseen = false;
        if let Some(id) = &tab.instance {
            self.settle.remove(id);
        }
        self.selected = index;
        true
    }

    /// The index after (`forward`) or before the selected tab, around all tabs.
    pub(crate) fn step(&self, forward: bool) -> usize {
        let n = self.list.len();
        if forward {
            (self.selected + 1) % n
        } else {
            (self.selected + n - 1) % n
        }
    }

    /// Takes the end offsets of the logs. A tab that is not selected and whose log end
    /// changed (a shorter log is a rotation) has unread output. The first end of a log, and
    /// the first one after the tab was left, is only the baseline.
    pub(crate) fn note_log_ends(&mut self, ends: &BTreeMap<InstanceId, u64>) {
        for (index, tab) in self.list.iter_mut().enumerate() {
            let Some(id) = &tab.instance else { continue };
            let Some(&end) = ends.get(id) else { continue };
            let previous = self.log_ends.insert(id.clone(), end);
            if self.settle.remove(id) {
                continue;
            }
            if previous.is_some_and(|p| p != end) && index != self.selected {
                tab.unread = true;
            }
        }
    }

    /// Takes a view and keeps its rules: no instance has two tabs; a live default instance of
    /// this checkout (ordinal 0, no variant) takes the slot of its service, and the instance that it displaces
    /// gets a tab of its own; a slot is filled from a running dev run or, when the viewer
    /// opens, from a held instance of another checkout; no tab moves, except that a new tab
    /// of this checkout goes before `┊` and moves the ones after it.
    pub(crate) fn sync(&mut self, view: &ProjectView) {
        let live = live_rows(view);
        let first = !self.opened;
        self.opened = true;
        for service in &view.services {
            self.update_slot(view, &live, service, first);
        }
        self.open_others(view, &live);
        self.mark(&live);
        for l in &live {
            self.rows.insert(l.id().clone(), l.row.clone());
        }
    }

    fn index_of(&self, id: &TabId) -> Option<usize> {
        self.list.iter().position(|t| t.id == *id)
    }

    fn update_slot(
        &mut self,
        view: &ProjectView,
        live: &[Live<'_>],
        service: &ServiceName,
        first: bool,
    ) {
        let id = TabId::Here(service.clone());
        let here = live.iter().find(|l| {
            l.service() == service
                && l.row.instance.key.checkout == view.here
                && l.row.instance.key.ordinal == 0
                && l.row.instance.key.variant.is_none()
        });
        match (self.index_of(&id), here) {
            (Some(i), Some(h)) if self.list[i].instance.as_ref() != Some(h.id()) => {
                self.occupy(&id, h, view);
            }
            (None, Some(h)) => {
                self.insert_slot(service);
                self.occupy(&id, h, view);
            }
            (Some(i), None) => {
                if let Some(l) = self.refill_from(i, view, live, service) {
                    self.occupy(&id, l, view);
                }
            }
            (None, None) => self.open_slot(view, live, service, first),
            (Some(_), Some(_)) => {}
        }
    }

    /// A new slot, when the service has an instance to show or a running dev run plans it.
    fn open_slot(
        &mut self,
        view: &ProjectView,
        live: &[Live<'_>],
        service: &ServiceName,
        first: bool,
    ) {
        let found = from_runs(view, live, service, true)
            .or_else(|| first.then(|| held_foreign(view, live, service)).flatten());
        if found.is_none() && !is_planned(view, service) {
            return;
        }
        self.insert_slot(service);
        if let Some(l) = found {
            self.occupy(&TabId::Here(service.clone()), l, view);
        }
    }

    /// What may fill the slot at `index` when no instance of this checkout does: a slot with
    /// no instance takes the instance of any run that asked for it (it may have ended since
    /// the last view); a slot whose foreign instance is gone, one of a running run.
    fn refill_from<'a, 'v>(
        &self,
        index: usize,
        view: &ProjectView,
        live: &'a [Live<'v>],
        service: &ServiceName,
    ) -> Option<&'a Live<'v>> {
        let Some(current) = &self.list[index].instance else {
            return from_runs(view, live, service, false);
        };
        let gone = !live.iter().any(|l| l.id() == current);
        let foreign = self
            .rows
            .get(current)
            .is_some_and(|r| r.instance.key.checkout != view.here);
        (gone && foreign)
            .then(|| from_runs(view, live, service, true))
            .flatten()
    }

    /// A slot with no instance, after the last slot.
    fn insert_slot(&mut self, service: &ServiceName) {
        let at = 1 + self
            .list
            .iter()
            .filter(|t| matches!(t.id, TabId::Here(_)))
            .count();
        self.insert_here_at(
            at,
            Tab {
                id: TabId::Here(service.clone()),
                instance: None,
                name: service.0.clone(),
                service: Some(service.clone()),
                unread: false,
                crash_unseen: false,
                gone: false,
            },
        );
    }

    fn insert_here_at(&mut self, index: usize, tab: Tab) {
        self.here_count += 1;
        if index <= self.selected {
            self.selected += 1;
        }
        self.list.insert(index, tab);
    }

    /// Puts `l` in the slot `slot`. The tab that `l` had gives its marks and its selection
    /// to the slot, and the instance that the slot showed gets a tab of its own.
    fn occupy(&mut self, slot: &TabId, l: &Live<'_>, view: &ProjectView) {
        let carried = self.take_tab_of(l.id());
        let Some(index) = self.index_of(slot) else {
            return;
        };
        let here = l.row.instance.key.checkout == view.here;
        let tab = &mut self.list[index];
        let old_here = tab
            .instance
            .as_ref()
            .and_then(|old| self.rows.get(old))
            .is_some_and(|r| r.instance.key.checkout == view.here);
        let displaced = tab.instance.take().map(|old| Tab {
            id: TabId::Instance(old.clone()),
            instance: Some(old),
            name: tab.name.clone(),
            service: tab.service.clone(),
            unread: tab.unread,
            crash_unseen: tab.crash_unseen,
            gone: tab.gone,
        });
        tab.instance = Some(l.id().clone());
        tab.name = if here { l.here_name() } else { l.name() };
        (tab.unread, tab.crash_unseen) =
            carried.map_or((false, false), |c| (c.unread, c.crash_unseen));
        if index == self.selected {
            (tab.unread, tab.crash_unseen) = (false, false);
        }
        if carried.is_some_and(|c| c.selected) {
            self.selected = index;
        }
        if let Some(tab) = displaced {
            self.add_instance_tab(tab, old_here);
        }
    }

    /// Takes the instance tab of `id` out of the list. The result tells its marks and
    /// whether it was selected; the selection moves with the removal.
    fn take_tab_of(&mut self, id: &InstanceId) -> Option<Carried> {
        let at = self
            .list
            .iter()
            .position(|t| t.id == TabId::Instance(id.clone()))?;
        let tab = self.list.remove(at);
        if at <= self.here_count {
            self.here_count -= 1;
        }
        let selected = self.selected == at;
        if selected {
            self.selected = 0;
        } else if self.selected > at {
            self.selected -= 1;
        }
        Some(Carried {
            unread: tab.unread,
            crash_unseen: tab.crash_unseen,
            selected,
        })
    }

    /// An instance tab: before `┊` when the instance runs in this checkout, else after the
    /// last tab.
    fn add_instance_tab(&mut self, tab: Tab, here: bool) {
        if here {
            self.insert_here_at(self.split(), tab);
        } else {
            self.list.push(tab);
        }
    }

    /// Every live instance that has no tab yet gets one, by branch and service.
    fn open_others(&mut self, view: &ProjectView, live: &[Live<'_>]) {
        let mut rest: Vec<&Live<'_>> = live
            .iter()
            .filter(|l| {
                !self
                    .list
                    .iter()
                    .any(|t| t.instance.as_ref() == Some(l.id()))
            })
            .collect();
        rest.sort_by(|a, b| {
            (&a.label, a.service(), a.row.instance.key.ordinal).cmp(&(
                &b.label,
                b.service(),
                b.row.instance.key.ordinal,
            ))
        });
        for l in rest {
            let tab = Tab {
                id: TabId::Instance(l.id().clone()),
                instance: Some(l.id().clone()),
                name: l.name(),
                service: Some(l.service().clone()),
                unread: false,
                crash_unseen: false,
                gone: false,
            };
            self.add_instance_tab(tab, l.row.instance.key.checkout == view.here);
        }
    }

    /// Sets `gone` and the crash mark. A crash marks a tab that is not selected, once: when
    /// the state turns to crashed, or when the first view already has it crashed.
    fn mark(&mut self, live: &[Live<'_>]) {
        for (index, tab) in self.list.iter_mut().enumerate() {
            let Some(id) = &tab.instance else { continue };
            let Some(now) = live.iter().find(|l| l.id() == id) else {
                tab.gone = true;
                continue;
            };
            tab.gone = false;
            let was_crashed = self
                .rows
                .get(id)
                .is_some_and(|r| r.instance.state == InstanceState::Crashed);
            if now.row.instance.state == InstanceState::Crashed
                && !was_crashed
                && index != self.selected
            {
                tab.crash_unseen = true;
            }
        }
    }
}

/// What a tab hands over when another tab takes its instance.
#[derive(Clone, Copy)]
struct Carried {
    unread: bool,
    crash_unseen: bool,
    selected: bool,
}

fn live_rows(view: &ProjectView) -> Vec<Live<'_>> {
    view.worktrees
        .iter()
        .flat_map(|w| {
            w.instances.iter().map(|row| Live {
                row,
                label: label_of(w, row),
            })
        })
        .collect()
}

/// The branch, else the name of the directory.
fn label_of(worktree: &WorktreeRow, row: &InstanceRow) -> String {
    worktree
        .branch
        .clone()
        .or_else(|| row.instance.branch.clone())
        .or_else(|| dir_name(&worktree.root))
        .unwrap_or_else(|| worktree.root.display().to_string())
}

fn dir_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// A held instance of another checkout, primary first: it fills a slot when the viewer opens.
fn held_foreign<'a, 'v>(
    view: &ProjectView,
    live: &'a [Live<'v>],
    service: &ServiceName,
) -> Option<&'a Live<'v>> {
    live.iter()
        .filter(|l| {
            l.service() == service
                && l.row.instance.key.checkout != view.here
                && l.row.instance.key.variant.is_none()
                && l.row.relation != Relation::ViewOnly
        })
        .min_by_key(|l| {
            (
                !l.row.instance.is_primary,
                l.row.instance.key.checkout.clone(),
                l.row.instance.key.ordinal,
            )
        })
}

/// The live instance that the newest dev run of this checkout got for `service` (`resolve`
/// can prefer the primary checkout). Only a running run counts when `running_only`.
fn from_runs<'a, 'v>(
    view: &ProjectView,
    live: &'a [Live<'v>],
    service: &ServiceName,
    running_only: bool,
) -> Option<&'a Live<'v>> {
    let newest = newest_run(view, service)?;
    if running_only && newest.state != RunState::Running {
        return None;
    }
    match newest.record.latest().get(service)? {
        DevRunStep::Committed { instance, .. } | DevRunStep::Ready { instance, .. } => live
            .iter()
            .find(|l| l.id() == instance && l.service() == service),
        DevRunStep::Planned { .. } | DevRunStep::Waiting { .. } => None,
    }
}

/// A dev run of this checkout that is running asks for `service`.
fn is_planned(view: &ProjectView, service: &ServiceName) -> bool {
    view.runs.iter().any(|r| {
        r.state == RunState::Running && r.record.checkout == view.here && r.record.covers(service)
    })
}

#[cfg(test)]
mod tests;
