//! Builders for the tests of the tabs, the keys and the model.

use crate::commands::up::up_error_text;
use crate::view::ansi::plain;
use crate::view::history::{Dir, HistoryLine, LogPos};
use crate::view::log_pane::{
    Anchor, LogPane, Page, PageRequest, PageResult, SearchRequest, SearchResult, wrap,
};
use crate::view::model::Snapshot;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use timeshare_app::error::AppError;
use timeshare_app::testing::{dev_run, instance};
use timeshare_app::usecases::claims_view::HolderLine;
use timeshare_app::usecases::project_view::{
    HolderRow, InstanceRow, ProjectView, Relation, RunRow, RunState, WorktreeRow,
};
use timeshare_domain::dev_run::{DevRunEnd, DevRunFailure, DevRunLine, DevRunStep};
use timeshare_domain::ids::{InstanceId, InstanceKey, ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::{InstanceState, ReadinessOutcome};
use timeshare_domain::resolution::{MismatchEntry, MismatchReport};
use timeshare_domain::session::{HolderKind, Liveness};
use timeshare_domain::time::Timestamp;

pub(super) const HERE: &str = "/work/app";
pub(super) const PROJECT: &str = "app-00000000";

pub(super) fn at(ms: u64) -> Timestamp {
    Timestamp(1_000_000 + ms)
}

pub(super) fn svc(name: &str) -> ServiceName {
    ServiceName(name.into())
}

/// `main` for the primary checkout, else the last part of the path.
pub(super) fn branch_of(checkout: &str) -> String {
    if checkout == HERE {
        "main".into()
    } else {
        checkout.rsplit('/').next().unwrap_or(checkout).into()
    }
}

pub(super) fn row(
    service: &str,
    checkout: &str,
    relation: Relation,
    state: InstanceState,
) -> InstanceRow {
    row_at(service, checkout, 0, relation, state)
}

pub(super) fn row_at(
    service: &str,
    checkout: &str,
    ordinal: u16,
    relation: Relation,
    state: InstanceState,
) -> InstanceRow {
    let key = InstanceKey::new(
        ProjectId(PROJECT.into()),
        svc(service),
        PathBuf::from(checkout),
        ordinal,
    );
    let mut inst = instance(key, at(0));
    inst.state = state;
    inst.is_primary = checkout == HERE;
    inst.branch = Some(branch_of(checkout));
    InstanceRow {
        instance: inst,
        relation,
        started_by: None,
        holders: Vec::new(),
        uptime: Duration::ZERO,
        linger_left: None,
    }
}

/// The row of a service in the variant `variant`: never primary.
pub(super) fn row_in_variant(
    service: &str,
    checkout: &str,
    variant: &str,
    relation: Relation,
    state: InstanceState,
) -> InstanceRow {
    let mut row = row_at(service, checkout, 0, relation, state);
    row.instance.key = row
        .instance
        .key
        .in_variant(Some(VariantName(variant.into())));
    row.instance.id = row.instance.key.id();
    row.instance.is_primary = false;
    row
}

pub(super) fn ready(service: &str, checkout: &str, relation: Relation) -> InstanceRow {
    row(service, checkout, relation, InstanceState::Ready)
}

pub(super) fn id_of(row: &InstanceRow) -> InstanceId {
    row.instance.id.clone()
}

pub(super) fn holder(
    label: &str,
    kind: HolderKind,
    liveness: Liveness,
    is_caller: bool,
) -> HolderRow {
    HolderRow {
        line: HolderLine {
            label: label.into(),
            session_id: label.into(),
            kind,
            liveness,
            note: None,
            mismatch: None,
            is_caller,
        },
        time_left: None,
    }
}

pub(super) fn with_holders(mut row: InstanceRow, holders: Vec<HolderRow>) -> InstanceRow {
    row.holders = holders;
    row
}

pub(super) fn plan(service: &str) -> DevRunLine {
    DevRunLine {
        service: svc(service),
        step: DevRunStep::Planned { waits_for: vec![] },
    }
}

pub(super) fn committed(service: &str, instance: &InstanceId) -> DevRunLine {
    use timeshare_domain::dev_run::DevRunVerb;
    DevRunLine {
        service: svc(service),
        step: DevRunStep::Committed {
            instance: instance.clone(),
            url: "http://localhost:20000".into(),
            branch: None,
            verb: DevRunVerb::Joined,
            started_by: None,
        },
    }
}

pub(super) fn settled(
    service: &str,
    instance: &InstanceId,
    outcome: ReadinessOutcome,
) -> DevRunLine {
    DevRunLine {
        service: svc(service),
        step: DevRunStep::Ready {
            instance: instance.clone(),
            outcome,
            after_ms: 10,
        },
    }
}

/// A failed end as `dev up` stores it: the message, the text of `up_error_text` and the
/// hints of the error.
pub(super) fn failed_end(e: &AppError) -> DevRunEnd {
    DevRunEnd::Failed(DevRunFailure {
        code: e.code().to_owned(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        text: up_error_text(e),
        hint_commands: e.hint_commands(),
    })
}

pub(super) fn failure(message: &str) -> DevRunEnd {
    failed_end(&AppError::Usage(message.into()))
}

/// A mismatch: the message, `notes` lines of candidates and the two hints.
pub(super) fn unresolved_end(service: &str, notes: usize) -> DevRunEnd {
    failed_end(&AppError::Unresolved {
        reports: vec![MismatchReport {
            service: svc(service),
            candidates: vec![MismatchEntry {
                instance: InstanceId(format!("{PROJECT}.{service}.1.0")),
                groups: vec!["deps".into()],
                notes: (0..notes)
                    .map(|i| (format!("s-{i:02}"), format!("note {i}")))
                    .collect(),
            }],
        }],
        requested: vec![svc(service)],
        variant: None,
        with_env: false,
    })
}

/// A readiness failure with `tail` lines of the log (`tail 0`, `tail 1` …).
pub(super) fn readiness_end(service: &str, tail: usize) -> DevRunEnd {
    failed_end(&AppError::Readiness {
        service: svc(service),
        outcome: ReadinessOutcome::TimedOut,
        log_tail: (0..tail).map(|i| format!("tail {i}")).collect(),
        released: Vec::new(),
    })
}

pub(super) fn run(
    checkout: &str,
    requested: &[&str],
    state: RunState,
    history: Vec<DevRunLine>,
) -> RunRow {
    let mut record = dev_run("run-1", PROJECT, at(0));
    record.checkout = PathBuf::from(checkout);
    record.cwd = PathBuf::from(checkout);
    record.requested = requested.iter().map(|s| svc(s)).collect();
    record.history = history;
    RunRow { record, state }
}

/// A view of the project as seen from `here`: the checkout of the viewer first, then the
/// others by branch.
pub(super) fn view(
    here: &str,
    services: &[&str],
    rows: impl IntoIterator<Item = InstanceRow>,
    runs: Vec<RunRow>,
) -> ProjectView {
    let rows: Vec<InstanceRow> = rows.into_iter().collect();
    let mut roots: Vec<PathBuf> = rows
        .iter()
        .map(|r| r.instance.key.checkout.clone())
        .collect();
    roots.sort();
    roots.dedup();
    let mut worktrees: Vec<WorktreeRow> = roots
        .into_iter()
        .map(|root| {
            let name = root.to_string_lossy().into_owned();
            WorktreeRow {
                branch: Some(branch_of(&name)),
                is_primary: name == HERE,
                is_here: name == here,
                instances: rows
                    .iter()
                    .filter(|r| r.instance.key.checkout == root)
                    .cloned()
                    .collect(),
                sessions: Vec::new(),
                root,
            }
        })
        .collect();
    worktrees.sort_by_key(|w| (!w.is_here, w.branch.clone()));
    ProjectView {
        project: ProjectId(PROJECT.into()),
        name: "app".into(),
        here: PathBuf::from(here),
        services: services.iter().map(|s| svc(s)).collect(),
        profiles: Vec::new(),
        worktrees,
        runs,
        events: Vec::new(),
        warnings: Vec::new(),
    }
}

pub(super) fn snapshot(view: ProjectView) -> Snapshot {
    Snapshot {
        view,
        log_ends: BTreeMap::new(),
    }
}

/// An in-memory log that answers like the worker: one line per entry, each with a
/// `\n`.
pub(super) struct FakeLog {
    pub(super) lines: Vec<String>,
}

impl FakeLog {
    pub(super) fn numbered(n: usize) -> Self {
        Self {
            lines: (0..n).map(|i| format!("line {i}")).collect(),
        }
    }

    pub(super) fn pos(&self, i: usize) -> LogPos {
        LogPos(self.lines[..i].iter().map(|l| l.len() as u64 + 1).sum())
    }

    pub(super) fn end(&self) -> LogPos {
        self.pos(self.lines.len())
    }

    pub(super) fn line(&self, i: usize) -> HistoryLine {
        HistoryLine {
            pos: self.pos(i),
            bytes: self.lines[i].clone().into_bytes(),
        }
    }

    pub(super) fn index_of(&self, pos: LogPos) -> usize {
        (0..self.lines.len())
            .find(|i| self.pos(*i) >= pos)
            .unwrap_or(self.lines.len())
    }

    pub(super) fn push(&mut self, text: &str) {
        self.lines.push(text.into());
    }

    pub(super) fn serve(&self, request: &PageRequest) -> PageResult {
        let (from, to) = match (request.from, request.held.top) {
            (Anchor::Top, Some(top)) => {
                let at = self.index_of(top);
                (
                    at.saturating_sub(request.before),
                    (at + request.after).min(self.lines.len()),
                )
            }
            (Anchor::Top | Anchor::End, _) => (
                self.lines.len().saturating_sub(request.before),
                self.lines.len(),
            ),
        };
        PageResult {
            id: request.id,
            page: Ok(Page {
                lines: (from..to).map(|i| self.line(i)).collect(),
                log_end: self.end(),
                more_before: from > 0,
                more_after: to < self.lines.len(),
                rotated: false,
                held: request.held.clone(),
            }),
        }
    }

    pub(super) fn search(&self, request: &SearchRequest) -> SearchResult {
        let needle = request.needle.to_lowercase();
        let hit = |i: usize| {
            plain(self.lines[i].as_bytes())
                .to_lowercase()
                .contains(&needle)
        };
        let from = request.from;
        let found = match request.dir {
            Dir::Forward => (0..self.lines.len()).find(|i| {
                let pos = self.pos(*i);
                (pos > from || (request.inclusive && pos == from)) && hit(*i)
            }),
            Dir::Back => (0..self.lines.len()).rev().find(|i| {
                let pos = self.pos(*i);
                (pos < from || (request.inclusive && pos == from)) && hit(*i)
            }),
        };
        SearchResult {
            id: request.id,
            instance: request.instance.clone(),
            found: Ok(found.map(|i| self.pos(i))),
        }
    }
}

/// The text rows of the pane as the renderer shows them.
pub(super) fn screen(pane: &LogPane, width: u16, height: u16) -> Vec<String> {
    let visible = pane.visible(height);
    let mut rows = Vec::new();
    for (i, line) in visible.lines.iter().enumerate() {
        for (n, row) in wrap(&line.pieces, width).into_iter().enumerate() {
            if i == 0 && n < visible.skip {
                continue;
            }
            rows.push(row.into_iter().map(|p| p.text).collect::<String>());
        }
    }
    rows.truncate(usize::from(height));
    rows
}
