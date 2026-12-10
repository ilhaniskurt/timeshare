//! Home: the project and its checkouts, the dev runs that run or failed, who holds what,
//! the warnings and the recent events. It is a list of lines that scrolls when it is higher
//! than the body. The sections share one grid (see `grid.rs`).

use crate::view::ansi::Piece;
use crate::view::model::Model;
use crate::view::ui::grid::{Cells, Grid, Mode, Row, Section, Span};
use crate::view::ui::overlay::mode_word;
use crate::view::ui::process::checkout_text;
use crate::view::ui::text::{
    self, ago, bold, clip_line, colored, dim, hanging, label_piece, line_of, no_holders, piece,
    plain, put, short, started_by, state_color, state_word,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use timeshare_app::usecases::events::reason_text;
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, Relation, RunRow, RunState, SessionRow, WorktreeRow,
};
use timeshare_domain::dev_run::{DevRunFailure, DevRunStep};
use timeshare_domain::event::{Event, EventKind};
use timeshare_domain::instance::{Instance, InstanceState, ReadinessOutcome};
use timeshare_domain::session::{Activity, HolderKind, Liveness};
use timeshare_domain::start_order::name_without;

/// How many failed dev runs Home lists.
const FAILED_SHOWN: usize = 3;

pub(crate) fn draw(frame: &mut Frame<'_>, body: Rect, model: &Model) {
    let lines = lines(model, body.width);
    let start = model
        .home_scroll()
        .min(lines.len().saturating_sub(usize::from(body.height)));
    put(
        frame.buffer_mut(),
        body,
        lines.get(start..).unwrap_or_default(),
    );
}

/// How far Home scrolls: its lines minus the rows of the body.
pub(crate) fn max_scroll(model: &Model) -> usize {
    let (columns, rows) = model.size();
    let body = crate::view::ui::areas((columns, rows)).body;
    lines(model, columns)
        .len()
        .saturating_sub(usize::from(body.height))
}

/// Every line of Home for a body `limit` columns wide; a line that is longer ends with `…`.
pub(crate) fn lines(model: &Model, limit: u16) -> Vec<Line<'static>> {
    let Some(view) = model.view() else {
        return match model.warning() {
            Some(text) => warning_lines(text, limit),
            None => vec![line_of(vec![plain(" "), piece("loading…", dim())])],
        };
    };
    let mut blocks: Vec<Vec<Line<'static>>> = vec![header(view)];
    if let Some(text) = model.warning() {
        blocks.push(warning_lines(text, limit));
    }
    let sections = sections(model, view, Mode::of(limit));
    let grid = Grid::of(&sections, limit);
    blocks.extend(sections.iter().map(|s| grid.section(s, limit)));
    let mut out = Vec::new();
    for block in blocks.into_iter().filter(|b| !b.is_empty()) {
        if !out.is_empty() {
            out.push(Line::default());
        }
        out.extend(block.into_iter().map(|l| clip_line(l, limit)));
    }
    out
}

fn header(view: &ProjectView) -> Vec<Line<'static>> {
    vec![line_of(vec![
        plain(" "),
        piece(view.name.clone(), bold()),
        plain("   "),
        piece(view.here.display().to_string(), dim()),
    ])]
}

fn warning_lines(text: &str, limit: u16) -> Vec<Line<'static>> {
    let prefix = vec![plain(" "), piece("! ", colored(Color::Yellow))];
    hanging(&prefix, &[piece(text, colored(Color::Yellow))], limit)
}

/// The sections that have rows, in the order of the screen.
fn sections(model: &Model, view: &ProjectView, mode: Mode) -> Vec<Section> {
    let mut out = vec![launches(model, view)];
    out.extend(
        view.worktrees
            .iter()
            .filter(|w| !w.instances.is_empty() || !w.sessions.is_empty())
            .map(|w| worktree(model, view, w, mode)),
    );
    out.extend([profiles(view), warnings(view), events(model, view)]);
    out.retain(|s| !s.rows.is_empty());
    out
}

fn titled(title: &str, rows: Vec<Row>) -> Section {
    Section {
        title: vec![plain(title)],
        rows,
    }
}

/// A row that has only its text, from the column of the services.
fn span_row(a: Vec<Piece>, b: Vec<Piece>, text: Vec<Piece>) -> Row {
    Row::Span(Span {
        lead: Vec::new(),
        a,
        b,
        text,
        wrap: true,
    })
}

fn launches(model: &Model, view: &ProjectView) -> Section {
    let mut rows = Vec::new();
    for run in view
        .runs
        .iter()
        .rev()
        .filter(|r| r.state != RunState::Ended)
    {
        rows.push(run_row(view, run));
    }
    for (run, failure) in model.failed_runs().into_iter().take(FAILED_SHOWN) {
        rows.extend(failed_rows(view, run, failure));
    }
    titled("launches", rows)
}

/// `@branch` for a run of another checkout than the viewer's: the branch of its worktree, else
/// the last part of its path.
fn checkout_mark(view: &ProjectView, run: &RunRow) -> Option<String> {
    let checkout = &run.record.checkout;
    if *checkout == view.here {
        return None;
    }
    let branch = view
        .worktrees
        .iter()
        .find(|w| w.root == *checkout)
        .and_then(|w| w.branch.clone());
    let name = branch.or_else(|| {
        checkout
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    })?;
    Some(format!("@{}", text::clean(&name)))
}

fn run_profile(view: &ProjectView, run: &RunRow) -> Vec<Piece> {
    let mut a = vec![piece(run.record.profile.clone(), bold())];
    a.extend(checkout_mark(view, run).map(|mark| piece(mark, dim())));
    a
}

fn run_row(view: &ProjectView, run: &RunRow) -> Row {
    let (word, color) = match run.state {
        RunState::Running => ("running", Color::Yellow),
        RunState::Dead | RunState::Ended => ("lost starter", Color::Red),
    };
    let latest = run.record.latest();
    let steps: Vec<String> = run
        .record
        .requested
        .iter()
        .map(|service| {
            let step = match latest.get(service) {
                None => "queued",
                Some(DevRunStep::Planned { .. }) => "planned",
                Some(DevRunStep::Waiting { .. }) => "waiting",
                Some(DevRunStep::Committed { .. }) => "starting",
                Some(DevRunStep::Ready { .. }) => "ready",
            };
            format!("{} {step}", service.0)
        })
        .collect();
    span_row(
        run_profile(view, run),
        vec![piece(word, colored(color))],
        vec![plain(steps.join(" · "))],
    )
}

fn failed_rows(view: &ProjectView, run: &RunRow, failure: &DevRunFailure) -> Vec<Row> {
    let mut rows = vec![span_row(
        run_profile(view, run),
        vec![piece("failed", colored(Color::Red))],
        vec![plain(failure.message.clone())],
    )];
    for command in &failure.hint_commands {
        rows.push(Row::Span(Span {
            lead: Vec::new(),
            a: Vec::new(),
            b: Vec::new(),
            text: vec![piece(command.clone(), dim())],
            wrap: false,
        }));
    }
    rows
}

fn name_of(row: &InstanceRow) -> String {
    let service = text::clean(&row.instance.key.service.0);
    let name = match row.instance.key.ordinal {
        0 => service,
        n => format!("{service}#{n}"),
    };
    let name = match &row.instance.key.variant {
        Some(variant) => format!("{name} ({})", text::clean(&variant.0)),
        None => name,
    };
    let without: Vec<String> = row
        .instance
        .missing_deps
        .iter()
        .map(|s| text::clean(&s.0))
        .collect();
    name_without(&name, &without)
}

fn header_row(cells: [&str; 5]) -> Row {
    let [col_a, col_b, col_c, col_d, col_e] = cells.map(|t| vec![piece(t, dim())]);
    Row::Table {
        lead: Vec::new(),
        cells: Cells {
            a: col_a,
            b: col_b,
            c: col_c,
            d: col_d,
            e: col_e,
        },
        header: true,
    }
}

fn worktree(model: &Model, view: &ProjectView, w: &WorktreeRow, mode: Mode) -> Section {
    let mut parts = vec![checkout_text(view, &w.root, w.is_primary)];
    if w.is_here {
        parts.push("you are here".to_owned());
    }
    let branch = w.branch.clone().unwrap_or_else(|| "detached".to_owned());
    let title = vec![
        piece(branch, bold()),
        piece(format!(" · {}", parts.join(" · ")), dim()),
    ];
    let digits = model
        .tabs()
        .tabs()
        .len()
        .saturating_sub(1)
        .max(1)
        .to_string()
        .len();
    let mut rows = Vec::new();
    if !w.instances.is_empty() {
        let head = ["service", "state", "url", "started by", "held by"];
        rows.push(header_row(head));
        rows.extend(
            w.instances
                .iter()
                .map(|row| instance_row(model, view, row, digits)),
        );
    }
    if !w.instances.is_empty() && !w.sessions.is_empty() {
        rows.push(Row::Blank);
    }
    if !w.sessions.is_empty() {
        let head = ["session", "kind", "activity", "time left", "holds"];
        rows.push(header_row(head));
        rows.extend(w.sessions.iter().map(|s| session_row(model, w, s, mode)));
    }
    Section { title, rows }
}

fn instance_row(model: &Model, view: &ProjectView, row: &InstanceRow, digits: usize) -> Row {
    let id = &row.instance.id;
    let tab = model
        .tabs()
        .tabs()
        .iter()
        .position(|t| t.instance.as_ref() == Some(id));
    let gone = tab
        .and_then(|i| model.tabs().get(i))
        .is_some_and(|t| t.gone);
    let color = colored(state_color(row.instance.state, gone));
    let number = tab.map_or_else(|| " ".repeat(digits), |i| format!("{i:>digits$}"));
    let name_style = if gone {
        colored(Color::DarkGray)
    } else if row.relation == Relation::ViewOnly {
        Style::default()
    } else {
        bold()
    };
    let state = state_cell(&row.instance);
    Row::Table {
        lead: vec![
            plain(format!("{number} ")),
            piece(text::mark(row.relation), color),
            plain(" "),
        ],
        cells: Cells {
            a: vec![piece(name_of(row), name_style)],
            b: vec![piece(state, color)],
            c: vec![plain(row.instance.url.clone())],
            d: vec![plain(started_by(view, row))],
            e: held_by(row),
        },
        header: false,
    }
}

/// The state in the room of column B: `crashed (137)`, `stopped` without its reason, and
/// `waiting` for a held instance without what it waits for (the panel of its tab says it).
fn state_cell(inst: &Instance) -> String {
    match inst.state {
        InstanceState::Starting | InstanceState::Restarting if inst.active_hold().is_some() => {
            "waiting".to_owned()
        }
        InstanceState::Starting | InstanceState::Restarting => inst.state.as_str().to_owned(),
        InstanceState::Crashed => inst
            .exit_code
            .map_or_else(|| "crashed".to_owned(), |code| format!("crashed ({code})")),
        InstanceState::Stopped { .. } => "stopped".to_owned(),
        InstanceState::Ready | InstanceState::Stopping { .. } => state_word(inst),
    }
}

fn held_by(row: &InstanceRow) -> Vec<Piece> {
    if row.holders.is_empty() {
        return vec![piece(no_holders(row), dim())];
    }
    let mut out = Vec::new();
    for (n, holder) in row.holders.iter().enumerate() {
        if n > 0 {
            out.push(plain(", "));
        }
        out.push(if holder.line.is_caller {
            label_piece("you", true)
        } else {
            plain(holder.line.label.clone())
        });
    }
    out
}

fn session_row(model: &Model, w: &WorktreeRow, s: &SessionRow, mode: Mode) -> Row {
    let kind = match s.kind {
        HolderKind::Human => "human",
        HolderKind::Agent => "agent",
    };
    let activity = activity_word(model, s);
    let b = if mode.c {
        kind.to_owned()
    } else {
        format!("{kind} · {activity}")
    };
    Row::Table {
        lead: Vec::new(),
        cells: Cells {
            a: vec![label_piece(&text::clean(&s.label), s.is_caller)],
            b: vec![plain(b)],
            c: vec![plain(activity)],
            d: s.time_left
                .map(|t| plain(text::time_cell(t)))
                .into_iter()
                .collect(),
            e: holds_cell(w, s),
        },
        header: false,
    }
}

fn activity_word(model: &Model, s: &SessionRow) -> String {
    if s.kind == HolderKind::Human {
        return "here".to_owned();
    }
    match (s.liveness, s.activity) {
        (Liveness::Parked, _) => "parked".to_owned(),
        (Liveness::Released, _) => "released".to_owned(),
        (Liveness::Live, Activity::Active { .. }) => "active".to_owned(),
        (Liveness::Live, Activity::Idle { since }) => {
            format!("idle {}", short(model.now().since(since)))
        }
    }
}

/// `nothing` (dim), or the services that the session holds and that no instance of this
/// checkout lists it for; blank when every service it holds shows here as held by it.
fn holds_cell(w: &WorktreeRow, s: &SessionRow) -> Vec<Piece> {
    if s.holds.is_empty() {
        return vec![piece("nothing", dim())];
    }
    let held_here = |service: &timeshare_domain::ids::ServiceName| {
        w.instances.iter().any(|i| {
            i.instance.key.service == *service
                && i.holders
                    .iter()
                    .any(|h| h.line.label == s.label && h.line.kind == s.kind)
        })
    };
    let elsewhere: Vec<&str> = s
        .holds
        .iter()
        .filter(|h| !held_here(h))
        .map(|h| h.0.as_str())
        .collect();
    if elsewhere.is_empty() {
        Vec::new()
    } else {
        vec![plain(elsewhere.join(", "))]
    }
}

/// The profiles, when nothing runs in this checkout.
fn profiles(view: &ProjectView) -> Section {
    let runs_here = view
        .worktrees
        .iter()
        .any(|w| w.is_here && !w.instances.is_empty());
    if runs_here || view.profiles.is_empty() {
        return titled("profiles", Vec::new());
    }
    let mut rows: Vec<Row> = view
        .profiles
        .iter()
        .map(|p| {
            let services: Vec<&str> = p.services.iter().map(|s| s.0.as_str()).collect();
            span_row(
                vec![piece(p.name.clone(), bold())],
                vec![piece(mode_word(p.mode), dim())],
                vec![plain(services.join(", "))],
            )
        })
        .collect();
    rows.push(Row::Note {
        lead: Vec::new(),
        text: vec![piece("press u to launch a profile", dim())],
    });
    titled("profiles", rows)
}

fn warnings(view: &ProjectView) -> Section {
    let rows = view
        .warnings
        .iter()
        .map(|text| Row::Note {
            lead: vec![plain("  "), piece("!", colored(Color::Yellow)), plain(" ")],
            text: vec![plain(text.clone())],
        })
        .collect();
    titled("warnings", rows)
}

fn events(model: &Model, view: &ProjectView) -> Section {
    let rows = view
        .events
        .iter()
        .map(|e| {
            let mut text = vec![plain(event_text(model, e))];
            if let Some(place) = event_place(model, view, e) {
                text.push(piece(format!("  @{place}"), dim()));
            }
            span_row(
                vec![piece(ago(model.now().since(e.at)), dim())],
                vec![plain(e.service.0.clone())],
                text,
            )
        })
        .collect();
    titled("recent events", rows)
}

/// The checkout when the instance runs in another one than this. An instance that is not in
/// the view any more is placed by the tab that kept its last row; with none, the checkout is
/// not guessed.
fn event_place(model: &Model, view: &ProjectView, e: &Event) -> Option<String> {
    let in_view = view
        .worktrees
        .iter()
        .find(|w| w.instances.iter().any(|i| i.instance.id == e.instance));
    match in_view {
        Some(w) => (!w.is_here).then(|| {
            w.branch
                .clone()
                .unwrap_or_else(|| w.root.display().to_string())
        }),
        None => model
            .tabs()
            .tabs()
            .iter()
            .position(|t| t.instance.as_ref() == Some(&e.instance))
            .and_then(|i| model.tabs().row(i))
            .filter(|r| r.instance.key.checkout != view.here)
            .map(|r| {
                r.instance
                    .branch
                    .clone()
                    .unwrap_or_else(|| r.instance.key.checkout.display().to_string())
            }),
    }
}

fn event_text(model: &Model, e: &Event) -> String {
    let who = e
        .actor
        .as_ref()
        .map_or("a session", |(_, label)| label.as_str());
    match &e.kind {
        EventKind::Started => "started".to_owned(),
        EventKind::Ready { outcome } => match outcome {
            ReadinessOutcome::Answered => "ready".to_owned(),
            ReadinessOutcome::Listening => "listening but not answering".to_owned(),
            ReadinessOutcome::TimedOut => "did not become ready (timed out)".to_owned(),
            ReadinessOutcome::Exited { .. } => "exited before it was ready".to_owned(),
        },
        EventKind::Restarted { note: Some(note) } => format!("restarted by {who} (\"{note}\")"),
        EventKind::Restarted { note: None } => format!("restarted by {who}"),
        EventKind::Crashed { code: Some(code) } => format!("crashed, exit {code}"),
        EventKind::Crashed { code: None } => "crashed".to_owned(),
        EventKind::Stopped { reason } => format!("stopped ({})", reason_text(*reason)),
        EventKind::CapabilityGranted { cap } => format!("capability {} granted", cap.0),
        EventKind::CapabilityTaken { cap, to } => {
            format!("capability {} taken by {}", cap.0, to.0)
        }
        EventKind::CapabilitySlotFreed { cap } => format!("capability {} slot freed", cap.0),
        EventKind::HolderJoined => format!("{who} joined"),
        EventKind::HolderLeft => format!("{who} left"),
        EventKind::NoteChanged { note: Some(note) } => format!("{who} note: \"{note}\""),
        EventKind::NoteChanged { note: None } => format!("{who} cleared their note"),
        EventKind::Lingering { until } if *until > model.now() => {
            format!("no holders; stops in {}", short(until.since(model.now())))
        }
        EventKind::Lingering { .. } => "no holders".to_owned(),
    }
}

#[cfg(test)]
mod tests;
