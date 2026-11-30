//! Home: the project and its checkouts, the dev runs that run or failed, who holds what,
//! the warnings and the recent events. It is a list of lines that scrolls when it is higher
//! than the body.

use crate::view::ansi::Piece;
use crate::view::model::Model;
use crate::view::ui::SIDE_PANEL_MIN;
use crate::view::ui::process::checkout_text;
use crate::view::ui::text::{
    self, bold, colored, dim, hanging, instance_style, line_of, piece, plain, put, short,
    started_by, state_color, state_word,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use timeshare_app::usecases::events::reason_text;
use timeshare_app::usecases::project_view::{
    InstanceRow, ProjectView, RunRow, RunState, SessionRow, WorktreeRow,
};
use timeshare_domain::dev_run::{DevRunFailure, DevRunStep};
use timeshare_domain::event::{Event, EventKind};
use timeshare_domain::instance::ReadinessOutcome;
use timeshare_domain::session::{Activity, HolderKind, Liveness};

/// The least widths of the columns of the instance rows, so that they do not jump when a
/// state changes: `crashed (exit 255)` is the longest state.
const NAME_MIN: usize = 8;
const STATE_MIN: usize = 18;
const BY_MIN: usize = 10;
/// How many failed dev runs Home lists.
const FAILED_SHOWN: usize = 3;

pub fn draw(frame: &mut Frame<'_>, body: Rect, model: &Model) {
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
pub fn max_scroll(model: &Model) -> usize {
    let (width, height) = model.size();
    let body = crate::view::ui::areas((width, height)).body;
    lines(model, width)
        .len()
        .saturating_sub(usize::from(body.height))
}

/// Every line of Home for a body `width` columns wide.
pub fn lines(model: &Model, width: u16) -> Vec<Line<'static>> {
    let Some(view) = model.view() else {
        return match model.warning() {
            Some(text) => warning_lines(text, width),
            None => vec![line_of(vec![plain(" "), piece("loading…", dim())])],
        };
    };
    let mut sections: Vec<Vec<Line<'static>>> = vec![header(view)];
    if let Some(text) = model.warning() {
        sections.push(warning_lines(text, width));
    }
    sections.push(launches(model, view, width));
    sections.extend(worktrees(model, view, width));
    sections.push(profiles(view));
    sections.push(warnings(view, width));
    sections.push(events(view, width));
    let mut out = Vec::new();
    for section in sections.into_iter().filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push(Line::default());
        }
        out.extend(section);
    }
    out
}

fn heading(text: &str) -> Line<'static> {
    line_of(vec![plain(" "), piece(text, dim())])
}

fn header(view: &ProjectView) -> Vec<Line<'static>> {
    vec![line_of(vec![
        plain(" "),
        piece(view.name.clone(), bold()),
        plain("   "),
        piece(view.here.display().to_string(), dim()),
    ])]
}

fn warning_lines(text: &str, width: u16) -> Vec<Line<'static>> {
    let prefix = vec![plain(" "), piece("! ", colored(Color::Yellow))];
    hanging(&prefix, &[piece(text, colored(Color::Yellow))], width)
}

fn launches(model: &Model, view: &ProjectView, width: u16) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for run in view
        .runs
        .iter()
        .rev()
        .filter(|r| r.state != RunState::Ended)
    {
        out.push(run_line(run));
    }
    for (run, failure) in model.failed_runs().into_iter().take(FAILED_SHOWN) {
        out.extend(failed_lines(run, failure, width));
    }
    if !out.is_empty() {
        out.insert(0, heading("LAUNCHES"));
    }
    out
}

fn run_prefix(run: &RunRow, word: &str, color: Color) -> Vec<Piece> {
    vec![
        plain("   "),
        piece(run.record.profile.clone(), bold()),
        plain("  "),
        piece(word, colored(color)),
        plain("  "),
    ]
}

fn run_line(run: &RunRow) -> Line<'static> {
    let (word, color) = match run.state {
        RunState::Running => ("running", Color::Yellow),
        RunState::Dead | RunState::Ended => ("lost its starter", Color::Red),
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
                Some(DevRunStep::Committed { .. }) => "starting",
                Some(DevRunStep::Ready { .. }) => "ready",
            };
            format!("{} {step}", service.0)
        })
        .collect();
    let mut pieces = run_prefix(run, word, color);
    pieces.push(piece(steps.join(" · "), dim()));
    line_of(pieces)
}

fn failed_lines(run: &RunRow, failure: &DevRunFailure, width: u16) -> Vec<Line<'static>> {
    let prefix = run_prefix(run, "failed", Color::Red);
    let mut out = hanging(&prefix, &[plain(failure.message.clone())], width);
    for command in &failure.hint_commands {
        out.push(line_of(vec![plain("     "), piece(command.clone(), dim())]));
    }
    out
}

/// The widths of the columns that the rows of all checkouts share.
struct Columns {
    name: usize,
    state: usize,
    by: usize,
    url: usize,
    label: usize,
    wide: bool,
}

fn name_of(row: &InstanceRow) -> String {
    let service = &row.instance.key.service.0;
    match row.instance.key.ordinal {
        0 => service.clone(),
        n => format!("{service}#{n}"),
    }
}

fn columns(view: &ProjectView, width: u16) -> Columns {
    let rows = || view.worktrees.iter().flat_map(|w| &w.instances);
    let longest = |len: &dyn Fn(&InstanceRow) -> usize| rows().map(len).max().unwrap_or(0);
    Columns {
        name: longest(&|r| name_of(r).chars().count()).max(NAME_MIN),
        state: longest(&|r| {
            state_word(r.instance.state, r.instance.exit_code)
                .chars()
                .count()
        })
        .max(STATE_MIN),
        by: longest(&|r| format!("by {}", started_by(view, r)).chars().count()).max(BY_MIN),
        url: longest(&|r| r.instance.url.chars().count()),
        label: view
            .worktrees
            .iter()
            .flat_map(|w| &w.sessions)
            .map(|s| s.label.chars().count())
            .max()
            .unwrap_or(0),
        wide: width >= SIDE_PANEL_MIN,
    }
}

fn worktrees(model: &Model, view: &ProjectView, width: u16) -> Vec<Vec<Line<'static>>> {
    let cols = columns(view, width);
    view.worktrees
        .iter()
        .filter(|w| !w.instances.is_empty() || !w.sessions.is_empty())
        .map(|w| worktree(model, view, w, &cols))
        .collect()
}

fn worktree(
    model: &Model,
    view: &ProjectView,
    w: &WorktreeRow,
    cols: &Columns,
) -> Vec<Line<'static>> {
    let mut parts = vec![checkout_text(view, &w.root, w.is_primary)];
    if w.is_here {
        parts.push("you are here".to_owned());
    }
    let branch = w.branch.clone().unwrap_or_else(|| "detached".to_owned());
    let mut out = vec![line_of(vec![
        plain(" "),
        piece(branch, bold()),
        plain("   "),
        piece(parts.join(" · "), dim()),
    ])];
    for row in &w.instances {
        out.push(instance_line(model, view, row, cols));
    }
    for session in &w.sessions {
        out.push(session_line(model, w, session, cols));
    }
    out
}

fn instance_line(
    model: &Model,
    view: &ProjectView,
    row: &InstanceRow,
    cols: &Columns,
) -> Line<'static> {
    let id = &row.instance.id;
    let tab = model
        .tabs()
        .tabs()
        .iter()
        .position(|t| t.instance.as_ref() == Some(id));
    let gone = tab
        .and_then(|i| model.tabs().get(i))
        .is_some_and(|t| t.gone);
    let style = instance_style(row, gone);
    let name_style = if style.add_modifier.contains(ratatui::style::Modifier::DIM) {
        dim()
    } else {
        Style::default()
    };
    let state = state_word(row.instance.state, row.instance.exit_code);
    let mut pieces = vec![
        plain("   "),
        plain(tab.map_or_else(|| " ".to_owned(), |i| i.to_string())),
        piece(text::mark(row.relation), style),
        plain(" "),
        piece(format!("{:<w$}", name_of(row), w = cols.name), name_style),
        plain("  "),
        piece(
            format!("{state:<w$}", w = cols.state),
            colored(state_color(row.instance.state, gone)),
        ),
        plain("  "),
        plain(format!(
            "{:<w$}",
            format!("by {}", started_by(view, row)),
            w = cols.by
        )),
    ];
    if cols.wide {
        pieces.push(plain("  "));
        pieces.push(plain(format!("{:<w$}", row.instance.url, w = cols.url)));
    }
    pieces.push(plain("  "));
    pieces.extend(held_by(row));
    line_of(pieces)
}

fn held_by(row: &InstanceRow) -> Vec<Piece> {
    if row.holders.is_empty() {
        let text = row.linger_left.map_or_else(
            || "no holders".to_owned(),
            |left| format!("no holders · stops in {}", short(left)),
        );
        return vec![piece(text, dim())];
    }
    let mut out = vec![piece("held by ", dim())];
    for (n, holder) in row.holders.iter().enumerate() {
        if n > 0 {
            out.push(plain(", "));
        }
        if holder.line.is_caller {
            out.push(piece("you", colored(Color::Blue)));
        } else {
            out.push(plain(holder.line.label.clone()));
        }
    }
    out
}

fn session_line(model: &Model, w: &WorktreeRow, s: &SessionRow, cols: &Columns) -> Line<'static> {
    let label = format!("{:<width$}", s.label, width = cols.label);
    let label = if s.is_caller {
        piece(label, colored(Color::Blue))
    } else {
        plain(label)
    };
    let mut parts = vec![match s.kind {
        HolderKind::Human => "human".to_owned(),
        HolderKind::Agent => "agent".to_owned(),
    }];
    if s.kind == HolderKind::Agent {
        parts.push(activity_word(model, s));
    }
    if let Some(left) = s.time_left {
        parts.push(text::time_left(left));
    }
    parts.extend(holds_text(w, s));
    line_of(vec![
        plain("   "),
        label,
        plain("  "),
        piece(parts.join(" · "), dim()),
    ])
}

fn activity_word(model: &Model, s: &SessionRow) -> String {
    match (s.liveness, s.activity) {
        (Liveness::Parked, _) => "parked".to_owned(),
        (Liveness::Released, _) => "released".to_owned(),
        (Liveness::Live, Activity::Active { .. }) => "active".to_owned(),
        (Liveness::Live, Activity::Idle { since }) => {
            format!("idle {}", short(model.now().since(since)))
        }
    }
}

/// `holds nothing`, or the services that the session holds in another checkout; nothing
/// when all it holds runs here.
fn holds_text(w: &WorktreeRow, s: &SessionRow) -> Option<String> {
    if s.holds.is_empty() {
        return Some("holds nothing".to_owned());
    }
    let elsewhere: Vec<&str> = s
        .holds
        .iter()
        .filter(|h| !w.instances.iter().any(|i| i.instance.key.service == **h))
        .map(|h| h.0.as_str())
        .collect();
    (!elsewhere.is_empty()).then(|| format!("holds {}", elsewhere.join(", ")))
}

/// The profiles, when nothing runs in this checkout.
fn profiles(view: &ProjectView) -> Vec<Line<'static>> {
    let runs_here = view
        .worktrees
        .iter()
        .any(|w| w.is_here && !w.instances.is_empty());
    if runs_here || view.profiles.is_empty() {
        return Vec::new();
    }
    let width = view
        .profiles
        .iter()
        .map(|p| p.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = vec![heading("PROFILES")];
    for p in &view.profiles {
        let services: Vec<&str> = p.services.iter().map(|s| s.0.as_str()).collect();
        out.push(line_of(vec![
            plain("   "),
            piece(format!("{:<width$}", p.name), bold()),
            plain("  "),
            plain(services.join(", ")),
        ]));
    }
    out.push(line_of(vec![
        plain(" "),
        piece("press u to launch a profile", dim()),
    ]));
    out
}

fn warnings(view: &ProjectView, width: u16) -> Vec<Line<'static>> {
    if view.warnings.is_empty() {
        return Vec::new();
    }
    let mut out = vec![heading("WARNINGS")];
    for text in &view.warnings {
        let prefix = vec![plain("   "), piece("! ", colored(Color::Yellow))];
        out.extend(hanging(&prefix, &[plain(text.clone())], width));
    }
    out
}

fn events(view: &ProjectView, width: u16) -> Vec<Line<'static>> {
    if view.events.is_empty() {
        return Vec::new();
    }
    let mut out = vec![heading("RECENT EVENTS")];
    for e in &view.events {
        let prefix = vec![plain("   "), piece(text::clock(e.at), dim()), plain("  ")];
        let say = format!("{}  {}", event_name(view, e), event_text(e));
        out.extend(hanging(&prefix, &[plain(say)], width));
    }
    out
}

/// The service, with the checkout when the instance runs in another one.
fn event_name(view: &ProjectView, e: &Event) -> String {
    let elsewhere = view
        .worktrees
        .iter()
        .find(|w| w.instances.iter().any(|i| i.instance.id == e.instance))
        .filter(|w| !w.is_here);
    match elsewhere {
        Some(w) => {
            let place = w
                .branch
                .clone()
                .unwrap_or_else(|| w.root.display().to_string());
            format!("{}@{place}", e.service.0)
        }
        None => e.service.0.clone(),
    }
}

fn event_text(e: &Event) -> String {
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
        EventKind::CapabilityTaken { cap, to } => format!("capability {} taken by {}", cap.0, to.0),
        EventKind::CapabilitySlotFreed { cap } => format!("capability {} slot freed", cap.0),
        EventKind::HolderJoined => format!("{who} joined"),
        EventKind::HolderLeft => format!("{who} left"),
        EventKind::NoteChanged { note: Some(note) } => format!("{who} note: \"{note}\""),
        EventKind::NoteChanged { note: None } => format!("{who} cleared their note"),
        EventKind::Lingering { until } => {
            format!("no holders; lingering until {}", text::clock(*until))
        }
    }
}

#[cfg(test)]
mod tests;
