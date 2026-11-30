//! The tabs of the viewer: Home, then the services of this checkout, then `┊`, then the
//! instances of other worktrees. A tab keeps its number and its place while the viewer is
//! open, and a stopped instance keeps its tab (grey) and its last row.

use std::collections::BTreeMap;
use std::path::Path;
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunState, WorktreeRow,
};
use timeshare_domain::dev_run::DevRunStep;
use timeshare_domain::ids::{InstanceId, ServiceName};
use timeshare_domain::instance::InstanceState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabId {
    Home,
    /// The slot of a service of this checkout. It can show an instance of another checkout.
    Here(ServiceName),
    Instance(InstanceId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub id: TabId,
    /// `None` for Home, and for a slot that a dev run plans and that has no instance yet.
    pub instance: Option<InstanceId>,
    pub name: String,
    pub service: Option<ServiceName>,
    /// The instance wrote output while the tab was not selected.
    pub unread: bool,
    /// The instance crashed while the tab was not selected.
    pub crash_unseen: bool,
    /// The instance is no longer in the view.
    pub gone: bool,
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

    fn name(&self) -> String {
        match self.row.instance.key.ordinal {
            0 => format!("{}@{}", self.service().0, self.label),
            n => format!("{}@{}#{n}", self.service().0, self.label),
        }
    }
}

/// The tabs, in order; the first is Home.
#[derive(Debug)]
pub struct Tabs {
    list: Vec<Tab>,
    /// The tabs of this checkout, after Home.
    here_count: usize,
    selected: usize,
    opened: bool,
    /// The last row of every instance that a view had.
    rows: BTreeMap<InstanceId, InstanceRow>,
    log_ends: BTreeMap<InstanceId, u64>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

impl Tabs {
    pub fn new() -> Self {
        Self {
            list: vec![Tab::home()],
            here_count: 0,
            selected: 0,
            opened: false,
            rows: BTreeMap::new(),
            log_ends: BTreeMap::new(),
        }
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&Tab> {
        self.list.get(index)
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The index of the first tab after `┊`; the tab count when there is none.
    pub fn split(&self) -> usize {
        1 + self.here_count
    }

    /// The last row of the instance of tab `index`; it stays after the instance is gone.
    pub fn row(&self, index: usize) -> Option<&InstanceRow> {
        self.rows.get(self.list.get(index)?.instance.as_ref()?)
    }

    /// Selects tab `index` and clears its marks. `false` when there is no such tab.
    pub fn select(&mut self, index: usize) -> bool {
        let Some(tab) = self.list.get_mut(index) else {
            return false;
        };
        tab.unread = false;
        tab.crash_unseen = false;
        self.selected = index;
        true
    }

    /// The index after (`forward`) or before the selected tab, around all tabs.
    pub fn step(&self, forward: bool) -> usize {
        let n = self.list.len();
        if forward {
            (self.selected + 1) % n
        } else {
            (self.selected + n - 1) % n
        }
    }

    /// Takes the end offsets of the logs. A tab that is not selected and whose log end
    /// changed (a shorter log is a rotation) has unread output. The first end of a log is
    /// only the baseline.
    pub fn note_log_ends(&mut self, ends: &BTreeMap<InstanceId, u64>) {
        for (index, tab) in self.list.iter_mut().enumerate() {
            let Some(id) = &tab.instance else { continue };
            let Some(&end) = ends.get(id) else { continue };
            let previous = self.log_ends.insert(id.clone(), end);
            if previous.is_some_and(|p| p != end) && index != self.selected {
                tab.unread = true;
            }
        }
    }

    /// Takes a view: opens the tabs that are due, fills the slots that a dev run planned,
    /// and sets the marks. No tab moves, except that a new tab of this checkout goes before
    /// `┊` and moves the ones after it.
    pub fn sync(&mut self, view: &ProjectView) {
        let live = live_rows(view);
        let first = !self.opened;
        self.opened = true;
        self.open_here(view, &live, first);
        self.open_others(&live);
        self.mark(&live);
        for l in &live {
            self.rows.insert(l.id().clone(), l.row.clone());
        }
    }

    fn open_here(&mut self, view: &ProjectView, live: &[Live<'_>], first: bool) {
        for service in &view.services {
            let found = adopt(view, live, service, first);
            let id = TabId::Here(service.clone());
            let index = match self.list.iter().position(|t| t.id == id) {
                Some(index) if self.list[index].instance.is_none() => index,
                None if found.is_some() || is_planned(view, service) => {
                    self.insert_here(id, service.clone())
                }
                Some(_) | None => continue,
            };
            if let Some(l) = found {
                self.fill(index, l, view);
            }
        }
    }

    fn insert_here(&mut self, id: TabId, service: ServiceName) -> usize {
        let index = self.split();
        self.here_count += 1;
        if index <= self.selected {
            self.selected += 1;
        }
        self.list.insert(
            index,
            Tab {
                id,
                instance: None,
                name: service.0.clone(),
                service: Some(service),
                unread: false,
                crash_unseen: false,
                gone: false,
            },
        );
        index
    }

    fn fill(&mut self, index: usize, l: &Live<'_>, view: &ProjectView) {
        let tab = &mut self.list[index];
        tab.instance = Some(l.id().clone());
        tab.name = if l.row.instance.key.checkout == view.here {
            l.service().0.clone()
        } else {
            l.name()
        };
    }

    /// Every instance that has no tab yet gets one after `┊`, by branch and service.
    fn open_others(&mut self, live: &[Live<'_>]) {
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
            self.list.push(Tab {
                id: TabId::Instance(l.id().clone()),
                instance: Some(l.id().clone()),
                name: l.name(),
                service: Some(l.service().clone()),
                unread: false,
                crash_unseen: false,
                gone: false,
            });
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

/// The instance for the slot of `service`: the one of this checkout; else the one that a
/// dev run of this checkout got (`resolve` can prefer the primary checkout); else, when the
/// viewer opens, a held one of another checkout, primary first.
fn adopt<'a, 'v>(
    view: &ProjectView,
    live: &'a [Live<'v>],
    service: &ServiceName,
    first: bool,
) -> Option<&'a Live<'v>> {
    let of_service = || live.iter().filter(|l| l.service() == service);
    of_service()
        .filter(|l| l.row.instance.key.checkout == view.here)
        .min_by_key(|l| l.row.instance.key.ordinal)
        .or_else(|| from_runs(view, live, service))
        .or_else(|| {
            first
                .then(|| {
                    of_service()
                        .filter(|l| l.row.relation != Relation::ViewOnly)
                        .min_by_key(|l| {
                            (
                                !l.row.instance.is_primary,
                                l.row.instance.key.checkout.clone(),
                                l.row.instance.key.ordinal,
                            )
                        })
                })
                .flatten()
        })
}

fn from_runs<'a, 'v>(
    view: &ProjectView,
    live: &'a [Live<'v>],
    service: &ServiceName,
) -> Option<&'a Live<'v>> {
    view.runs
        .iter()
        .rev()
        .filter(|r| r.record.checkout == view.here)
        .find_map(|r| match r.record.latest().get(service)? {
            DevRunStep::Committed { instance, .. } | DevRunStep::Ready { instance, .. } => {
                live.iter().find(|l| l.id() == instance)
            }
            DevRunStep::Planned { .. } => None,
        })
}

/// A dev run of this checkout that is running asks for `service`.
fn is_planned(view: &ProjectView, service: &ServiceName) -> bool {
    view.runs.iter().any(|r| {
        r.state == RunState::Running && r.record.checkout == view.here && r.record.covers(service)
    })
}

#[cfg(test)]
mod tests;
