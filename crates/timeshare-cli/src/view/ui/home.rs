//! Home: the project and its checkouts, the dev runs that run or failed, who holds what,
//! the warnings and the recent events. It is a list of lines that scrolls when it is higher
//! than the body.

use crate::view::ansi::Piece;
use crate::view::model::Model;
use crate::view::ui::SIDE_PANEL_MIN;
use crate::view::ui::process::checkout_text;
use crate::view::ui::text::{
    self, ago, bold, clip_line, colored, dim, hanging, instance_style, label_piece, line_of,
    no_holders, pad, piece, plain, put, short, started_by, state_color, state_word, width,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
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
/// The longest name column of the profile list.
const PROFILE_NAME_MAX: usize = 20;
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
    let mut sections: Vec<Vec<Line<'static>>> = vec![header(view)];
    if let Some(text) = model.warning() {
        sections.push(warning_lines(text, limit));
    }
    sections.push(launches(model, view, limit));
    sections.extend(worktrees(model, view, limit));
    sections.push(profiles(view, limit));
    sections.push(warnings(view, limit));
    sections.push(events(model, view, limit));
    let mut out = Vec::new();
    for section in sections.into_iter().filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push(Line::default());
        }
        out.extend(section.into_iter().map(|l| clip_line(l, limit)));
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

fn warning_lines(text: &str, limit: u16) -> Vec<Line<'static>> {
    let prefix = vec![plain(" "), piece("! ", colored(Color::Yellow))];
    hanging(&prefix, &[piece(text, colored(Color::Yellow))], limit)
}

fn launches(model: &Model, view: &ProjectView, limit: u16) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for run in view
        .runs
        .iter()
        .rev()
        .filter(|r| r.state != RunState::Ended)
    {
        out.push(run_line(view, run));
    }
    for (run, failure) in model.failed_runs().into_iter().take(FAILED_SHOWN) {
        out.extend(failed_lines(view, run, failure, limit));
    }
    if !out.is_empty() {
        out.insert(0, heading("LAUNCHES"));
    }
    out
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

fn run_prefix(view: &ProjectView, run: &RunRow, word: &str, color: Color) -> Vec<Piece> {
    let mut pieces = vec![plain("   "), piece(run.record.profile.clone(), bold())];
    if let Some(mark) = checkout_mark(view, run) {
        pieces.push(piece(mark, dim()));
    }
    pieces.extend([plain("  "), piece(word, colored(color)), plain("  ")]);
    pieces
}

fn run_line(view: &ProjectView, run: &RunRow) -> Line<'static> {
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
    let mut pieces = run_prefix(view, run, word, color);
    pieces.push(piece(steps.join(" · "), dim()));
    line_of(pieces)
}

fn failed_lines(
    view: &ProjectView,
    run: &RunRow,
    failure: &DevRunFailure,
    limit: u16,
) -> Vec<Line<'static>> {
    let prefix = run_prefix(view, run, "failed", Color::Red);
    let mut out = hanging(&prefix, &[plain(failure.message.clone())], limit);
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
    let service = text::clean(&row.instance.key.service.0);
    match row.instance.key.ordinal {
        0 => service,
        n => format!("{service}#{n}"),
    }
}

fn columns(view: &ProjectView, limit: u16) -> Columns {
    let rows = || view.worktrees.iter().flat_map(|w| &w.instances);
    let longest = |len: &dyn Fn(&InstanceRow) -> usize| rows().map(len).max().unwrap_or(0);
    Columns {
        name: longest(&|r| width(&name_of(r))).max(NAME_MIN),
        state: longest(&|r| width(&state_word(r.instance.state, r.instance.exit_code)))
            .max(STATE_MIN),
        by: longest(&|r| width(&format!("by {}", text::clean(&started_by(view, r))))).max(BY_MIN),
        url: longest(&|r| width(&text::clean(&r.instance.url))),
        label: view
            .worktrees
            .iter()
            .flat_map(|w| &w.sessions)
            .map(|s| width(&text::clean(&s.label)))
            .max()
            .unwrap_or(0),
        wide: limit >= SIDE_PANEL_MIN,
    }
}

fn worktrees(model: &Model, view: &ProjectView, limit: u16) -> Vec<Vec<Line<'static>>> {
    let cols = columns(view, limit);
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
    let name_style = if style.add_modifier.contains(Modifier::DIM) {
        dim()
    } else {
        Style::default()
    };
    let state = state_word(row.instance.state, row.instance.exit_code);
    let by = format!("by {}", started_by(view, row));
    let mut pieces = vec![
        plain("   "),
        plain(tab.map_or_else(|| " ".to_owned(), |i| i.to_string())),
        piece(text::mark(row.relation), style),
        plain(" "),
        piece(pad(&name_of(row), cols.name), name_style),
        plain("  "),
        piece(
            pad(&state, cols.state),
            colored(state_color(row.instance.state, gone)),
        ),
        plain("  "),
        plain(pad(&text::clean(&by), cols.by)),
    ];
    if cols.wide {
        pieces.push(plain("  "));
        pieces.push(plain(pad(&text::clean(&row.instance.url), cols.url)));
    }
    pieces.push(plain("  "));
    pieces.extend(held_by(row));
    line_of(pieces)
}

fn held_by(row: &InstanceRow) -> Vec<Piece> {
    if row.holders.is_empty() {
        return vec![piece(no_holders(row), dim())];
    }
    let mut out = vec![piece("held by ", dim())];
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

fn session_line(model: &Model, w: &WorktreeRow, s: &SessionRow, cols: &Columns) -> Line<'static> {
    let label = text::clean(&s.label);
    let label = label_piece(&pad(&label, cols.label), s.is_caller);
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

/// `holds nothing`, or the services that the session holds and that no instance of this
/// checkout lists it for; nothing when every service it holds shows here as held by it.
fn holds_text(w: &WorktreeRow, s: &SessionRow) -> Option<String> {
    if s.holds.is_empty() {
        return Some("holds nothing".to_owned());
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
    (!elsewhere.is_empty()).then(|| format!("holds {}", elsewhere.join(", ")))
}

/// The profiles, when nothing runs in this checkout.
fn profiles(view: &ProjectView, limit: u16) -> Vec<Line<'static>> {
    let runs_here = view
        .worktrees
        .iter()
        .any(|w| w.is_here && !w.instances.is_empty());
    if runs_here || view.profiles.is_empty() {
        return Vec::new();
    }
    let name_w = view
        .profiles
        .iter()
        .map(|p| width(&text::clean(&p.name)))
        .max()
        .unwrap_or(0)
        .min(PROFILE_NAME_MAX);
    let mut out = vec![heading("PROFILES")];
    for p in &view.profiles {
        let services: Vec<&str> = p.services.iter().map(|s| s.0.as_str()).collect();
        let prefix = vec![
            plain("   "),
            piece(pad(&text::clean(&p.name), name_w), bold()),
            plain("  "),
        ];
        out.extend(hanging(&prefix, &[plain(services.join(", "))], limit));
    }
    out.push(line_of(vec![
        plain(" "),
        piece("press u to launch a profile", dim()),
    ]));
    out
}

fn warnings(view: &ProjectView, limit: u16) -> Vec<Line<'static>> {
    if view.warnings.is_empty() {
        return Vec::new();
    }
    let mut out = vec![heading("WARNINGS")];
    for text in &view.warnings {
        let prefix = vec![plain("   "), piece("! ", colored(Color::Yellow))];
        out.extend(hanging(&prefix, &[plain(text.clone())], limit));
    }
    out
}

fn events(model: &Model, view: &ProjectView, limit: u16) -> Vec<Line<'static>> {
    if view.events.is_empty() {
        return Vec::new();
    }
    let mut out = vec![heading("RECENT EVENTS")];
    for e in &view.events {
        let age = ago(model.now().since(e.at));
        let prefix = vec![plain("   "), piece(age, dim()), plain("  ")];
        let say = format!("{}  {}", event_name(model, view, e), event_text(model, e));
        out.extend(hanging(&prefix, &[plain(say)], limit));
    }
    out
}

/// The service, with the checkout when the instance runs in another one. An instance that
/// is not in the view any more is placed by the tab that kept its last row; with none, the
/// checkout is not guessed.
fn event_name(model: &Model, view: &ProjectView, e: &Event) -> String {
    let in_view = view
        .worktrees
        .iter()
        .find(|w| w.instances.iter().any(|i| i.instance.id == e.instance));
    let place = match in_view {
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
    };
    match place {
        Some(place) => format!("{}@{place}", e.service.0),
        None => e.service.0.clone(),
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
