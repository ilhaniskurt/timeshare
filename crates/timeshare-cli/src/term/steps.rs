//! The live steps of `update` and `setup`: what the install work does now and what it did,
//! drawn on stderr. [`Steps`] is the [`InstallObserver`] that the work reports to.
//!
//! ```text
//!   ✔ Building the new version  52s
//!   ⠹ Installing                ━━━╸──  214/331  serde_json  38s
//!   ○ Updating plugin
//! ```
//!
//! The binary is one row whose label is the phase it is in: a build can go from fetching to
//! building and back. The probe build of a local checkout and the install are two rows.

use super::block::INDENT;
use super::live::{Live, Tick, fit_rows};
use super::look::Look;
use super::table::{bar, mark};
use super::up_live::{clock_text, took_text};
use super::{Line, Tone};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use timeshare_app::ports::install::{Amount, InstallObserver, InstallPhase, InstallProgress, Unit};
use timeshare_domain::install::{BinaryStep, PluginStep};

const GAP: &str = "  ";
/// The cells of a bar, and the cells of one in a narrow terminal.
const BAR: usize = 16;
const BAR_NARROW: usize = 8;
/// The room that a detail needs to be worth showing.
const DETAIL_MIN: usize = 8;

/// What a row is about; the phases of the work say which row they belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The build of the new version, to read its state schema.
    Probe,
    Stop,
    Binary,
    Plugin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Pending,
    Active {
        since: Instant,
        phase: InstallPhase,
        amount: Option<Amount>,
        detail: Option<String>,
    },
    Done {
        /// `None` for a step that was passed over.
        took: Option<Duration>,
    },
}

#[derive(Clone, Debug)]
struct Row {
    kind: Kind,
    /// What the row says while it waits and when it is done.
    name: String,
    /// The row keeps its name while it runs, whatever phase the work is in.
    fixed: bool,
    /// What the row is called when it ends having done nothing but look: a release that has
    /// nothing newer downloaded nothing.
    idle: Option<&'static str>,
    /// Some phase other than checking was reported.
    worked: bool,
    step: Step,
}

#[derive(Default)]
struct Inner {
    rows: Vec<Row>,
    /// The phases of the binary belong to the probe row.
    probing: bool,
}

/// The steps of one command, shared between the work that reports and the thread that draws.
#[derive(Clone, Default)]
pub(crate) struct Steps {
    inner: Arc<Mutex<Inner>>,
}

fn locked(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The word of a phase of the binary.
const fn phase_word(phase: InstallPhase) -> &'static str {
    match phase {
        InstallPhase::Checking => "Checking",
        InstallPhase::Fetching => "Fetching",
        InstallPhase::Building => "Building",
        InstallPhase::Downloading => "Downloading",
        InstallPhase::Installing => "Installing",
        InstallPhase::Plugin => "Updating plugin",
        InstallPhase::Stopping => "Stopping instances",
    }
}

/// The name of the binary step when it is done, by the source of the binary.
fn binary_name(step: &BinaryStep) -> Option<&'static str> {
    match step {
        BinaryStep::CargoPath { .. } => Some("Installing"),
        BinaryStep::CargoGit { .. } | BinaryStep::CratesIo => Some("Building"),
        BinaryStep::Release => Some("Downloading"),
        BinaryStep::Current | BinaryStep::Skip | BinaryStep::Refuse(_) => None,
    }
}

/// The name of the plugin step of an update, when there is one.
fn plugin_name(step: &PluginStep) -> Option<&'static str> {
    match step {
        PluginStep::Reinstall => Some("Reinstalling plugin"),
        PluginStep::Update { .. } => Some("Updating plugin"),
        PluginStep::Current | PluginStep::NotSetUp | PluginStep::Unfinished | PluginStep::Skip => {
            None
        }
    }
}

impl Steps {
    /// The steps that an update of `binary` and `plugin` will take; the probe row only for a
    /// source whose probe builds.
    pub(crate) fn for_update(binary: &BinaryStep, plugin: &PluginStep) -> Self {
        let mut rows = Vec::new();
        if matches!(binary, BinaryStep::CargoPath { .. }) {
            rows.push(row(Kind::Probe, "Building the new version"));
        }
        if let Some(name) = binary_name(binary) {
            let mut install = row(Kind::Binary, name);
            // After a probe build the phases of the install repeat it: the row is the install.
            install.fixed = !rows.is_empty();
            if matches!(binary, BinaryStep::Release) {
                install.idle = Some("Checking for a newer release");
            }
            rows.push(install);
        }
        if let Some(name) = plugin_name(plugin) {
            rows.push(row(Kind::Plugin, name));
        }
        Self::of(rows)
    }

    /// One step that runs the `claude` commands of `setup`, called `name`.
    pub(crate) fn for_plugin(name: &str) -> Self {
        Self::of(vec![row(Kind::Plugin, name)])
    }

    fn of(rows: Vec<Row>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                rows,
                probing: false,
            })),
        }
    }

    /// Starts the probe, when there is a probe step: the work of the probe then reports to
    /// it. Returns whether there is one.
    pub(crate) fn begin_probe(&self) -> bool {
        let mut inner = locked(&self.inner);
        inner.probing = inner.rows.iter().any(|r| r.kind == Kind::Probe);
        inner.probing
    }

    /// The probe is over. Its step is done only when it `worked`: a step that failed is
    /// not shown as finished.
    pub(crate) fn end_probe(&self, now: Instant, worked: bool) {
        let mut inner = locked(&self.inner);
        inner.probing = false;
        if let Some(at) = inner.rows.iter().position(|r| r.kind == Kind::Probe)
            && worked
        {
            close(&mut inner.rows[at], now);
        }
    }

    /// Adds the step that stops the running instances, before the install.
    pub(crate) fn add_stop(&self) {
        let mut inner = locked(&self.inner);
        let at = inner
            .rows
            .iter()
            .position(|r| matches!(r.kind, Kind::Binary | Kind::Plugin))
            .unwrap_or(inner.rows.len());
        inner.rows.insert(at, row(Kind::Stop, "Stopping instances"));
    }

    /// What the work reports at `now`.
    pub(crate) fn apply(&self, p: &InstallProgress, now: Instant) {
        let mut inner = locked(&self.inner);
        let kind = match p.phase {
            InstallPhase::Stopping => Kind::Stop,
            InstallPhase::Plugin => Kind::Plugin,
            InstallPhase::Checking
            | InstallPhase::Fetching
            | InstallPhase::Building
            | InstallPhase::Downloading
            | InstallPhase::Installing => {
                if inner.probing {
                    Kind::Probe
                } else {
                    Kind::Binary
                }
            }
        };
        let Some(at) = inner.rows.iter().position(|r| r.kind == kind) else {
            return;
        };
        for passed in &mut inner.rows[..at] {
            close(passed, now);
        }
        let target = &mut inner.rows[at];
        target.worked |= p.phase != InstallPhase::Checking;
        let (since, old) = match &target.step {
            Step::Active {
                since,
                phase,
                amount,
                detail,
            } => (*since, Some((*phase, *amount, detail.clone()))),
            Step::Pending | Step::Done { .. } => (now, None),
        };
        let same = old.as_ref().filter(|(phase, _, _)| *phase == p.phase);
        target.step = Step::Active {
            since,
            phase: p.phase,
            amount: p.amount.or_else(|| same.and_then(|(_, a, _)| *a)),
            detail: detail_after(p, same.and_then(|(_, _, d)| d.as_deref())),
        };
    }

    /// The work went well: what runs is done. After a failure call nothing: the step that
    /// was running stays unfinished and is not listed by [`Steps::done_lines`].
    pub(crate) fn finish(&self, now: Instant) {
        for row in &mut locked(&self.inner).rows {
            close(row, now);
        }
    }

    /// The lines of the area at tick `frame`, for a terminal `width` columns wide.
    #[cfg(test)]
    pub(crate) fn lines(&self, frame: usize, width: usize, now: Instant) -> Vec<Line> {
        self.groups(frame, width, now)
            .into_iter()
            .map(|(_, line)| line)
            .collect()
    }

    /// The lines of the area in at most `tick.rows` less one rows: finished steps give way
    /// first, then the ones that wait, with a dim `+N more` row.
    pub(crate) fn fitted(&self, tick: &Tick, now: Instant) -> Vec<Line> {
        let groups = self
            .groups(tick.frame, tick.width, now)
            .into_iter()
            .map(|(rank, line)| (rank, vec![line]))
            .collect();
        fit_rows(groups, tick.rows.saturating_sub(1))
    }

    fn groups(&self, frame: usize, width: usize, now: Instant) -> Vec<(u8, Line)> {
        let inner = locked(&self.inner);
        let cols = Cols::of(&inner.rows, width, now);
        inner
            .rows
            .iter()
            .map(|r| {
                let rank = match r.step {
                    Step::Done { .. } => 0,
                    Step::Pending => 1,
                    Step::Active { .. } => 2,
                };
                (rank, row_line(r, &cols, frame, now))
            })
            .collect()
    }

    /// The finished steps as `✔ name  time` lines, for the screen above an error.
    pub(crate) fn done_lines(&self) -> Vec<Line> {
        let inner = locked(&self.inner);
        let cols = Cols::of(&inner.rows, usize::MAX, Instant::now());
        inner
            .rows
            .iter()
            .filter(|r| matches!(r.step, Step::Done { took: Some(_) }))
            .map(|r| row_line(r, &cols, 0, Instant::now()))
            .collect()
    }
}

impl InstallObserver for Steps {
    fn watching(&self) -> bool {
        true
    }

    fn progress(&self, p: InstallProgress) {
        self.apply(&p, Instant::now());
    }
}

/// The detail after report `p` in the phase that had `old`. A bar of cargo names the crates
/// in flight, which change with each redraw and would alternate with the `Compiling` lines:
/// once a phase has a detail, a report with an amount does not replace it.
fn detail_after(p: &InstallProgress, old: Option<&str>) -> Option<String> {
    match (&p.detail, old) {
        (Some(_), Some(old)) if p.amount.is_some() => Some(old.to_owned()),
        (Some(new), _) => Some(new.clone()),
        (None, old) => old.map(str::to_owned),
    }
}

fn row(kind: Kind, name: &str) -> Row {
    Row {
        kind,
        name: name.to_owned(),
        fixed: kind != Kind::Binary,
        idle: None,
        worked: false,
        step: Step::Pending,
    }
}

/// An active row is done; a pending one is passed over.
fn close(row: &mut Row, now: Instant) {
    let took = match &row.step {
        Step::Active { since, .. } => Some(now.saturating_duration_since(*since)),
        Step::Pending => None,
        Step::Done { .. } => return,
    };
    if let (Some(idle), false, true) = (row.idle, row.worked, took.is_some()) {
        row.name = idle.to_owned();
    }
    row.step = Step::Done { took };
}

/// The label of a row in its current step.
fn label_of(row: &Row) -> String {
    match &row.step {
        Step::Active { phase, .. } if !row.fixed => phase_word(*phase).to_owned(),
        Step::Active { .. } | Step::Pending | Step::Done { .. } => row.name.clone(),
    }
}

/// The width of the label column for a row: a label that moves with the phase counts as its
/// longest word, so the columns do not jump when a phase changes.
fn label_width(row: &Row) -> usize {
    let own = row.name.chars().count();
    if row.fixed {
        own
    } else {
        own.max("Downloading".len())
    }
}

/// `text` in exactly `cells` cells: cut with `…` or padded with blanks.
fn fixed_width(text: &str, cells: usize) -> String {
    let look = Look {
        rich: true,
        color: false,
        width: cells,
    };
    let cut = Line::new().text(Tone::Plain, text).render(&look);
    let room = cells.saturating_sub(cut.chars().count());
    format!("{cut}{}", " ".repeat(room))
}

/// How much was done, as text: `214/331`, `45%`, `3.1/8.4 MB`, `3.1 MB`.
pub(crate) fn amount_text(a: &Amount) -> String {
    match (a.unit, a.total) {
        (Unit::Items, Some(total)) => format!("{}/{total}", a.done),
        (Unit::Items, None) => a.done.to_string(),
        (Unit::Percent, _) => format!("{}%", a.done),
        (Unit::Bytes, Some(total)) => {
            let (done, unit) = megabytes(a.done, total);
            format!("{done}/{} {unit}", megabytes(total, total).0)
        }
        (Unit::Bytes, None) => {
            let (done, unit) = megabytes(a.done, a.done);
            format!("{done} {unit}")
        }
    }
}

/// `bytes` in the unit that `scale` is best shown in, with one decimal: `3.1`, `MB`.
fn megabytes(bytes: u64, scale: u64) -> (String, &'static str) {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut unit = 0;
    let mut divisor: u128 = 1;
    while unit + 1 < UNITS.len() && u128::from(scale) >= divisor * 1024 {
        divisor *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return (bytes.to_string(), UNITS[0]);
    }
    let tenths = (u128::from(bytes) * 10 + divisor / 2) / divisor;
    (format!("{}.{}", tenths / 10, tenths % 10), UNITS[unit])
}

fn indent() -> Line {
    Line::new().text(Tone::Plain, " ".repeat(INDENT))
}

/// The columns that every row shares.
struct Cols {
    /// The cells of the label column.
    label_w: usize,
    /// The cells that the amount column takes, with the blanks before it; 0 when no row has one.
    amount_w: usize,
    /// Whether the time shows on an active row.
    time: bool,
    /// The cells that a row may take.
    room: usize,
}

/// A label is never shorter than this, so that a step can be told from the next.
const LABEL_MIN: usize = 8;

impl Cols {
    fn of(rows: &[Row], width: usize, now: Instant) -> Self {
        let room = width.saturating_sub(1);
        let wanted = rows.iter().map(label_width).max().unwrap_or(0);
        let amount_w = rows
            .iter()
            .filter_map(|r| match &r.step {
                Step::Active {
                    amount: Some(a), ..
                } => Some(amount_cells(a)),
                Step::Active { .. } | Step::Pending | Step::Done { .. } => None,
            })
            .max()
            .unwrap_or(0);
        let time_w = rows
            .iter()
            .map(|r| match &r.step {
                Step::Active { since, .. } => clock_text(now.saturating_duration_since(*since))
                    .chars()
                    .count(),
                Step::Done { took: Some(took) } => took_text(*took).chars().count(),
                Step::Done { took: None } | Step::Pending => 0,
            })
            .max()
            .unwrap_or(0);
        let base = INDENT + 2;
        let amount_part = if amount_w > 0 {
            GAP.len() + amount_w
        } else {
            0
        };
        let with_time = room.saturating_sub(base + amount_part + GAP.len() + time_w);
        // The label gives way before the amount and the time; with no room for both the
        // time goes first.
        let (label_w, time) = if with_time >= LABEL_MIN.min(wanted) {
            (wanted.min(with_time), true)
        } else {
            let without = room.saturating_sub(base + amount_part);
            (wanted.min(without.max(LABEL_MIN)), false)
        };
        Self {
            label_w,
            amount_w,
            time,
            room,
        }
    }
}

/// The cells that `a` takes when it is as far as it goes.
fn amount_cells(a: &Amount) -> usize {
    let most = Amount {
        done: a.total.unwrap_or(a.done),
        ..*a
    };
    amount_text(&most)
        .chars()
        .count()
        .max(amount_text(a).chars().count())
}

fn row_line(row: &Row, cols: &Cols, frame: usize, now: Instant) -> Line {
    let head = |mark: Line, tone: Tone, label: &str| {
        indent()
            .append(mark)
            .text(Tone::Plain, " ")
            .text(tone, fixed_width(label, cols.label_w))
    };
    match &row.step {
        Step::Pending => indent()
            .append(mark::pending())
            .text(Tone::Plain, " ")
            .text(Tone::Dim, row.name.as_str()),
        Step::Done { took } => {
            let line = head(mark::ok(), Tone::Plain, &row.name);
            match took {
                Some(took) => line
                    .text(Tone::Plain, GAP)
                    .text(Tone::Dim, took_text(*took)),
                None => line,
            }
        }
        Step::Active {
            since,
            amount,
            detail,
            ..
        } => {
            let line = head(mark::spinner(frame), Tone::Plain, &label_of(row));
            let time = clock_text(now.saturating_duration_since(*since));
            let tail = Tail {
                amount: amount.as_ref(),
                detail: detail.as_deref(),
                time: &time,
            };
            active_tail(line, INDENT + 2 + cols.label_w, cols, &tail)
        }
    }
}

/// What an active row says after its label.
#[derive(Clone, Copy)]
struct Tail<'a> {
    amount: Option<&'a Amount>,
    detail: Option<&'a str>,
    time: &'a str,
}

/// The rest of an active row after its label: the bar, the amount, the time, then the
/// detail. The amount and the time sit at the same place in each frame. When the row is
/// too narrow the detail goes first, then the bar shrinks and goes, then the time.
fn active_tail(mut line: Line, used: usize, cols: &Cols, tail: &Tail<'_>) -> Line {
    let Tail {
        amount,
        detail,
        time,
    } = *tail;
    let amount_part = if cols.amount_w > 0 {
        GAP.len() + cols.amount_w
    } else {
        0
    };
    let time_part = if cols.time {
        GAP.len() + time.chars().count()
    } else {
        0
    };
    let essential = used + amount_part + time_part;
    let bar_of = amount.and_then(|a| a.total.map(|t| (a.done, t)));
    let cells = [BAR, BAR_NARROW]
        .into_iter()
        .find(|cells| essential + GAP.len() + cells <= cols.room);
    let mut taken = essential;
    if let (Some((done, total)), Some(cells)) = (bar_of, cells) {
        line = line.text(Tone::Plain, GAP).append(bar(done, total, cells));
        taken += GAP.len() + cells;
    }
    if cols.amount_w > 0 {
        let text = amount.map_or_default(amount_text);
        let pad = cols.amount_w.saturating_sub(text.chars().count());
        line = line
            .text(Tone::Plain, GAP)
            .text(Tone::Plain, format!("{text}{}", " ".repeat(pad)));
    }
    if cols.time {
        line = line.text(Tone::Plain, GAP).text(Tone::Dim, time);
    }
    if let Some(detail) = detail.filter(|d| !d.trim().is_empty()) {
        let space = cols.room.saturating_sub(taken + GAP.len());
        if space >= DETAIL_MIN {
            let look = Look {
                rich: true,
                color: false,
                width: space,
            };
            let cut = Line::new().text(Tone::Plain, detail.trim()).render(&look);
            line = line.text(Tone::Plain, GAP).text(Tone::Dim, cut);
        }
    }
    line
}

/// Steps drawn on stderr while this value lives. Dropping it erases them: do it before
/// anything else is written.
pub(crate) struct Area {
    live: Live,
}

impl Area {
    /// Draws `steps` once the first 120 ms have passed.
    pub(crate) fn start(look: Look, steps: &Steps) -> Self {
        let steps = steps.clone();
        let live = Live::start(look, Duration::from_millis(120), move |tick| {
            steps.fitted(&tick, Instant::now())
        });
        Self { live }
    }

    /// Erases the steps.
    pub(crate) fn end(self) {
        drop(self.live);
    }
}

#[cfg(test)]
mod tests;
