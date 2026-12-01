//! Test support for the renderer: a frame on a `TestBackend`, and views to draw.

use crate::view::fixtures::*;
use crate::view::model::{Effect, HitMap, Model, Msg};
use crate::view::ui::draw;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Style;
use ratatui::text::Span;
use std::path::PathBuf;
use std::time::Duration;
use timeshare_app::testing::{TestResult, session};
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunState, SessionRow, TimeLeft, WorktreeRow,
};
use timeshare_domain::event::{Event, EventKind};
use timeshare_domain::ids::{ProjectId, ServiceName};
use timeshare_domain::instance::{InstanceState, StopReason};
use timeshare_domain::session::{Activity, HolderKind, Liveness, SessionKey};
use timeshare_domain::time::Timestamp;

/// What a frame drew.
pub(super) struct Shot {
    pub(super) buffer: Buffer,
    pub(super) hits: HitMap,
}

impl Shot {
    /// The cells of row `y` as text, one entry per drawn symbol with its column.
    fn cells(&self, y: u16) -> Vec<(u16, String)> {
        let mut out = Vec::new();
        let mut x = 0;
        while x < self.buffer.area.width {
            let symbol = self
                .buffer
                .cell((x, y))
                .map_or_else(|| " ".to_owned(), |c| c.symbol().to_owned());
            let width = u16::try_from(Span::raw(symbol.clone()).width().max(1)).unwrap_or(1);
            out.push((x, symbol));
            x += width;
        }
        out
    }

    pub(super) fn row(&self, y: u16) -> String {
        let text: String = self.cells(y).into_iter().map(|(_, s)| s).collect();
        text.trim_end().to_owned()
    }

    pub(super) fn rows(&self) -> Vec<String> {
        (0..self.buffer.area.height).map(|y| self.row(y)).collect()
    }

    pub(super) fn text(&self) -> String {
        self.rows().join("\n")
    }

    pub(super) fn count(&self, needle: &str) -> usize {
        self.find_all(needle).len()
    }

    pub(super) fn has(&self, needle: &str) -> bool {
        self.find(needle).is_some()
    }

    /// The column and the row of the first cell of `needle`.
    pub(super) fn find(&self, needle: &str) -> Option<(u16, u16)> {
        self.find_all(needle).into_iter().next()
    }

    /// The column and the row of the first cell of every `needle`, row by row.
    pub(super) fn find_all(&self, needle: &str) -> Vec<(u16, u16)> {
        let mut found = Vec::new();
        for y in 0..self.buffer.area.height {
            let cells = self.cells(y);
            let line: String = cells.iter().map(|(_, s)| s.as_str()).collect();
            for (at, _) in line.match_indices(needle) {
                let index = line.char_indices().take_while(|(i, _)| *i < at).count();
                found.extend(cells.get(index).map(|(x, _)| (*x, y)));
            }
        }
        found
    }

    /// The row that holds `needle`.
    pub(super) fn row_of(&self, needle: &str) -> TestResult<u16> {
        Ok(self
            .find(needle)
            .ok_or_else(|| format!("`{needle}` is not drawn:\n{}", self.text()))?
            .1)
    }

    /// The style of the first cell of `needle`.
    pub(super) fn style_of(&self, needle: &str) -> TestResult<Style> {
        let (x, y) = self
            .find(needle)
            .ok_or_else(|| format!("`{needle}` is not drawn:\n{}", self.text()))?;
        Ok(self.style_at(x, y))
    }

    pub(super) fn style_at(&self, x: u16, y: u16) -> Style {
        self.buffer
            .cell((x, y))
            .map_or_else(Style::default, ratatui::buffer::Cell::style)
    }
}

pub(super) fn render(model: &Model, width: u16, height: u16) -> TestResult<Shot> {
    let mut terminal = Terminal::new(TestBackend::new(width, height))?;
    let mut hits = HitMap::default();
    terminal.draw(|frame| {
        hits = draw(frame, model);
    })?;
    Ok(Shot {
        buffer: terminal.backend().buffer().clone(),
        hits,
    })
}

/// A model of `size` that has read `view`.
pub(super) fn model_of(view: ProjectView, size: (u16, u16)) -> Model {
    let mut model = Model::new(size, at(0));
    model.update(Msg::View(Ok(snapshot(view))));
    model
}

pub(super) fn press(model: &mut Model, code: KeyCode) -> Vec<Effect> {
    model.update(Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

/// Answers the page requests of `effects` the way the worker does, until none is left.
pub(super) fn serve(model: &mut Model, log: &FakeLog, effects: Vec<Effect>) {
    let mut queue = effects;
    while let Some(effect) = queue.pop() {
        if let Effect::Page(request) = effect {
            let result = log.serve(&request);
            queue.extend(model.update(Msg::Page(request.instance, result)));
        }
    }
}

/// Opens tab `index` and loads its log.
pub(super) fn open(model: &mut Model, index: usize, log: &FakeLog) {
    let digit = char::from_digit(u32::try_from(index).unwrap_or(0), 10).unwrap_or('0');
    let effects = press(model, KeyCode::Char(digit));
    serve(model, log, effects);
}

pub(super) fn session_row(
    label: &str,
    kind: HolderKind,
    activity: Activity,
    time_left: Option<TimeLeft>,
    holds: &[&str],
) -> SessionRow {
    SessionRow {
        key: session(
            SessionKey::Id(timeshare_domain::ids::SessionId(label.into())),
            at(0),
        )
        .key,
        label: label.into(),
        kind,
        liveness: Liveness::Live,
        activity,
        time_left,
        holds: holds.iter().map(|s| svc(s)).collect(),
        is_caller: kind == HolderKind::Human,
    }
}

pub(super) fn minutes(m: u64) -> Duration {
    Duration::from_mins(m)
}

/// The data of spec 7.4: this checkout `/work/app` (primary) with `api` and `web`, and the
/// worktree `fix-auth` with one session that holds nothing.
pub(super) fn spec_view() -> ProjectView {
    let mut api = ready("api", HERE, Relation::Started);
    api.instance.url = "https://localhost:7078".into();
    api.started_by = Some("you@pts/3".into());
    api.uptime = minutes(72);
    let mut me = holder("you@pts/3", HolderKind::Human, Liveness::Live, true);
    me.time_left = Some(TimeLeft::HumanExpiry(minutes(718)));
    let mut cb = holder("s-cb87", HolderKind::Agent, Liveness::Live, false);
    cb.time_left = Some(TimeLeft::Hold(minutes(22)));
    api.holders = vec![me.clone(), cb.clone()];
    let mut web = ready("web", HERE, Relation::Joined);
    web.instance.url = "http://localhost:5173".into();
    web.started_by = Some("s-cb87".into());
    web.holders = vec![cb, me];
    let mut view = view(HERE, &["api", "web"], [api, web], Vec::new());
    view.worktrees[0].sessions = vec![
        session_row(
            "you@pts/3",
            HolderKind::Human,
            Activity::Active { since: at(0) },
            Some(TimeLeft::HumanExpiry(minutes(718))),
            &["api", "web"],
        ),
        session_row(
            "s-cb87",
            HolderKind::Agent,
            Activity::Active { since: at(0) },
            Some(TimeLeft::Hold(minutes(22))),
            &["api", "web"],
        ),
    ];
    view.worktrees.push(WorktreeRow {
        root: PathBuf::from("/work/app/.worktrees/fix-auth"),
        branch: Some("fix-auth".into()),
        is_primary: false,
        is_here: false,
        instances: Vec::new(),
        sessions: vec![session_row(
            "s-44ae",
            HolderKind::Agent,
            Activity::Active { since: at(0) },
            None,
            &[],
        )],
    });
    view
}

pub(super) fn event(kind: EventKind, service: &str, at_ms: u64) -> Event {
    let id = row(service, HERE, Relation::Started, InstanceState::Ready)
        .instance
        .id;
    Event {
        seq: 1,
        at: Timestamp(at_ms),
        project: ProjectId(PROJECT.into()),
        instance: id,
        service: ServiceName(service.into()),
        actor: None,
        kind,
    }
}

pub(super) fn failed_run(requested: &[&str]) -> timeshare_app::usecases::project_view::RunRow {
    let mut r = run(HERE, requested, RunState::Ended, vec![plan(requested[0])]);
    r.record.end = Some((at(1), unresolved_end(requested[0], 1)));
    r
}

/// Texts that break layouts: wide, long, with control characters and newlines.
fn hostile(text: &str) -> String {
    format!("{text}\n\x1b[31m\t{}漢字❤\u{fe0f}", "w".repeat(40))
}

/// A view that is hard to draw: 20 services with wide and long names, 12 holders with notes
/// and mismatches, a 20-line failure, long urls, texts with newlines and escapes.
pub(super) fn hostile_view(with_gone: bool) -> ProjectView {
    let names: Vec<String> = (0..20)
        .map(|i| format!("漢字-{i:02}-{}", "n".repeat(30)))
        .collect();
    let rows: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut r = ready(name, HERE, Relation::Started);
            r.instance.url = format!("https://{}.example/{}", "u".repeat(60), "p".repeat(60));
            r.instance.branch = Some(hostile("branch"));
            r.started_by = Some(hostile("starter"));
            r.holders = (0..12)
                .map(|k| {
                    let mut h = holder(
                        &hostile(&format!("h{k}")),
                        HolderKind::Agent,
                        Liveness::Live,
                        k == 0,
                    );
                    h.line.note = Some(hostile("note"));
                    h.line.mismatch = Some(vec![hostile("api"), hostile("config")]);
                    h.time_left = Some(TimeLeft::Hold(minutes(22)));
                    h
                })
                .collect();
            if i % 5 == 4 {
                r.instance.state = InstanceState::Crashed;
                r.instance.exit_code = Some(1);
            }
            r
        })
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut v = view(HERE, &refs, rows, vec![failed_run(&[names[0].as_str()])]);
    v.name = hostile("project");
    v.warnings = vec![hostile("warning")];
    v.events = vec![event(EventKind::Crashed { code: Some(1) }, &names[0], 0)];
    v.runs[0].record.end = Some((at(1), readiness_end(&names[0], 20)));
    v.runs
        .push(run(HERE, &refs, RunState::Running, vec![plan(&names[1])]));
    v.worktrees[0].sessions = vec![session_row(
        &hostile("session"),
        HolderKind::Human,
        Activity::Idle { since: at(0) },
        Some(TimeLeft::Park(minutes(3))),
        &[&names[0], &names[1]],
    )];
    if with_gone {
        v.worktrees[0].instances.truncate(10);
    }
    v
}

const FEAT: &str = "/work/app/.worktrees/feat-worker";

/// The instances of the busy view: `api` and `web` here, `api` and a crashed `worker` in the
/// worktree.
fn busy_rows() -> [InstanceRow; 4] {
    let mut api = ready("api", HERE, Relation::Started);
    api.instance.url = "https://localhost:7078".into();
    api.started_by = Some("you@pts/3".into());
    let mut me = holder("you@pts/3", HolderKind::Human, Liveness::Live, true);
    me.time_left = Some(TimeLeft::HumanExpiry(minutes(718)));
    let mut cb = holder("s-cb87", HolderKind::Agent, Liveness::Live, false);
    cb.time_left = Some(TimeLeft::Hold(minutes(22)));
    api.holders = vec![me.clone(), cb.clone()];
    let mut web = ready("web", HERE, Relation::Joined);
    web.instance.url = "http://localhost:5173".into();
    web.started_by = Some("s-cb87".into());
    web.holders = vec![cb, me];
    let mut far_api = ready("api", FEAT, Relation::ViewOnly);
    far_api.instance.url = "https://localhost:7079".into();
    far_api.started_by = Some("s-44ae".into());
    far_api.holders = vec![holder("s-44ae", HolderKind::Agent, Liveness::Live, false)];
    let mut worker = row("worker", FEAT, Relation::ViewOnly, InstanceState::Crashed);
    worker.instance.exit_code = Some(137);
    worker.instance.url = "http://localhost:7180".into();
    worker.started_by = Some("s-44ae".into());
    [api, web, far_api, worker]
}

/// Ten events; those of `worker` belong to the instance in the worktree.
fn busy_events(worker: &InstanceRow) -> Vec<Event> {
    let kinds = [
        (EventKind::Started, "api"),
        (EventKind::Crashed { code: Some(137) }, "worker"),
        (EventKind::HolderJoined, "web"),
        (EventKind::HolderLeft, "web"),
        (EventKind::Started, "worker"),
        (EventKind::Restarted { note: None }, "api"),
        (
            EventKind::NoteChanged {
                note: Some("real end-to-end check on dev".into()),
            },
            "web",
        ),
        (
            EventKind::Stopped {
                reason: StopReason::Swept,
            },
            "api",
        ),
        (EventKind::Started, "web"),
        (EventKind::Crashed { code: None }, "worker"),
    ];
    kinds
        .iter()
        .zip(1_u64..)
        .map(|((kind, service), n)| {
            let mut e = event(kind.clone(), service, 60_000 * n);
            if *service == "worker" {
                e.instance = id_of(worker);
            }
            e
        })
        .collect()
}

/// A busy view: this checkout with `api` (started, held) and `web` (joined), the worktree
/// `feat-worker` with a view-only `api` and a crashed `worker`, three sessions, ten events and
/// a dev run that runs.
pub(super) fn busy_view() -> ProjectView {
    let rows = busy_rows();
    let events = busy_events(&rows[3]);
    let mut v = view(
        HERE,
        &["api", "web", "worker"],
        rows,
        vec![run(
            HERE,
            &["api", "web", "worker"],
            RunState::Running,
            vec![plan("worker")],
        )],
    );
    let active = Activity::Active { since: at(0) };
    v.worktrees[0].sessions = vec![
        session_row(
            "you@pts/3",
            HolderKind::Human,
            active,
            Some(TimeLeft::HumanExpiry(minutes(718))),
            &["api", "web"],
        ),
        session_row(
            "s-cb87",
            HolderKind::Agent,
            active,
            Some(TimeLeft::Hold(minutes(22))),
            &["api", "web"],
        ),
    ];
    v.worktrees[1].sessions = vec![session_row(
        "s-44ae",
        HolderKind::Agent,
        Activity::Idle { since: at(0) },
        Some(TimeLeft::Park(minutes(18))),
        &["api"],
    )];
    v.events = events;
    v
}
