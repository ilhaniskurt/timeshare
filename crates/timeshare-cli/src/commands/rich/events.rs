//! `events`: one row for each event, oldest first. The time is dim and relative (`4m ago`), the
//! service is bold, and the words are toned by what happened: green when it came up, yellow
//! when it needs a look, red when it failed, grey when it went away.

use super::{bold, dim, tone, try_row};
use crate::term::block::{Block, INDENT};
use crate::term::look::Look;
use crate::term::table::{ALWAYS, Column, fit};
use crate::term::{Line, Tone};
use std::collections::BTreeMap;
use timeshare_app::usecases::events::reason_text;
use timeshare_domain::event::{Event, EventKind};
use timeshare_domain::ids::InstanceId;
use timeshare_domain::instance::{ReadinessOutcome, StopReason};
use timeshare_domain::time::{Timestamp, duration_text};

/// How wide the words of an event may be at least, before the URL gives way.
const WORDS_MIN: usize = 24;

/// The rows of `events`, with times relative to `now`. `urls` has the URL of each instance
/// that still exists. No event is a friendly line. A crash has the command for its log under
/// it, a restart the advice of the plain text.
pub(crate) fn block(
    events: &[Event],
    now: Timestamp,
    urls: &BTreeMap<InstanceId, String>,
    look: &Look,
) -> Block {
    let mut block = Block::new();
    if events.is_empty() {
        block.line(dim("No events yet."));
        return block;
    }
    let each = |cell: &dyn Fn(&Event) -> Line| -> Vec<Line> { events.iter().map(cell).collect() };
    let url_of = |e: &Event| urls.get(&e.instance).cloned();
    let columns = vec![
        Column::new("TIME", ALWAYS, each(&|e| dim(ago(e.at, now)))),
        Column::new("SERVICE", ALWAYS, each(&|e| bold(&e.service.0))),
        Column::new("URL", 1, each(&|e| url_of(e).map_or_else(Line::new, dim))),
    ];
    let room = look.width.saturating_sub(INDENT);
    let fitted = fit(columns, false, room.saturating_sub(WORDS_MIN));
    let url_kept = fitted.kept.contains(&"URL");
    // The last column is not padded: pad the rows to one width, and the gap, for the words.
    let across = fitted.lines.iter().map(Line::width).max().unwrap_or(0) + 2;
    for (event, prefix) in events.iter().zip(fitted.lines) {
        let (words, how) = what(event);
        let hang = across;
        let blanks = " ".repeat(across.saturating_sub(prefix.width()));
        let mut row = prefix.text(Tone::Plain, blanks).append(tone(how, words));
        let url = url_of(event).filter(|_| !url_kept);
        if let Some(url) = url {
            row = row.append(dim(format!("  {url}")));
        }
        block.wrapped(row, hang);
        if let Some(extra) = advice(event) {
            block.wrapped_in(hang, extra, 0);
        }
    }
    block
}

/// What the plain text adds to some events: where to read the log of a crash, and what to
/// wait for after a restart.
fn advice(e: &Event) -> Option<Line> {
    match &e.kind {
        EventKind::Crashed { .. } => {
            Some(try_row(&format!("timeshare logs {} -n 50", e.service.0)))
        }
        EventKind::Restarted { .. } => Some(dim(
            "wait for ready before treating failed requests as bugs",
        )),
        EventKind::Started
        | EventKind::Ready { .. }
        | EventKind::Stopped { .. }
        | EventKind::CapabilityGranted { .. }
        | EventKind::CapabilityTaken { .. }
        | EventKind::CapabilitySlotFreed { .. }
        | EventKind::HolderJoined
        | EventKind::HolderLeft
        | EventKind::NoteChanged { .. }
        | EventKind::Lingering { .. } => None,
    }
}

/// `just now`, `4m ago`, `3h 20m ago`, `2d ago`. An event from after `now` is `just now`.
pub(crate) fn ago(at: Timestamp, now: Timestamp) -> String {
    let elapsed = now.since(at);
    if elapsed.as_secs() < 45 {
        return "just now".to_owned();
    }
    let days = elapsed.as_secs() / 86_400;
    if days > 0 {
        format!("{days}d ago")
    } else {
        format!("{} ago", duration_text(elapsed))
    }
}

/// The words of an event and the tone they get.
fn what(e: &Event) -> (String, Tone) {
    let who = e.actor.as_ref().map_or("a session", |(_, label)| label);
    match &e.kind {
        EventKind::Started => ("started".to_owned(), Tone::Plain),
        EventKind::Ready { outcome } => ready(*outcome),
        EventKind::Restarted { note } => {
            let by = match (&e.actor, note) {
                (Some((_, label)), Some(note)) => format!(" by {label} (\"{note}\")"),
                (Some((_, label)), None) => format!(" by {label}"),
                (None, _) => String::new(),
            };
            (format!("restarted{by}"), Tone::Warn)
        }
        EventKind::Crashed { code } => {
            let exit = code.map_or(String::new(), |c| format!(" (exit {c})"));
            (format!("crashed{exit}"), Tone::Bad)
        }
        EventKind::Stopped { reason } => (
            format!("stopped ({})", reason_text(*reason)),
            stopped_tone(*reason),
        ),
        EventKind::CapabilityGranted { cap } => {
            (format!("capability {} granted", cap.0), Tone::Plain)
        }
        EventKind::CapabilityTaken { cap, to } => (
            format!("capability {} taken by {}", cap.0, to.0),
            Tone::Warn,
        ),
        EventKind::CapabilitySlotFreed { cap } => {
            (format!("capability {} slot freed", cap.0), Tone::Dim)
        }
        EventKind::HolderJoined => (format!("{who} joined"), Tone::Dim),
        EventKind::HolderLeft => (format!("{who} left"), Tone::Dim),
        EventKind::NoteChanged { note: Some(note) } => {
            (format!("{who} note: \"{note}\""), Tone::Plain)
        }
        EventKind::NoteChanged { note: None } => (format!("{who} cleared their note"), Tone::Plain),
        EventKind::Lingering { until } => (
            format!("no holders; lingering until {}", clock(*until)),
            Tone::Dim,
        ),
    }
}

fn ready(outcome: ReadinessOutcome) -> (String, Tone) {
    match outcome {
        ReadinessOutcome::Answered => ("ready".to_owned(), Tone::Good),
        ReadinessOutcome::Listening => ("listening but not answering".to_owned(), Tone::Warn),
        ReadinessOutcome::TimedOut => ("did not become ready (timed out)".to_owned(), Tone::Bad),
        ReadinessOutcome::Exited { .. } => ("exited before it was ready".to_owned(), Tone::Bad),
    }
}

fn stopped_tone(reason: StopReason) -> Tone {
    match reason {
        StopReason::LingerEnded | StopReason::Requested | StopReason::Swept => Tone::Grey,
        StopReason::Evicted | StopReason::CapabilityEvicted | StopReason::Forced => Tone::Warn,
    }
}

/// The time of day in UTC, as `HH:MM UTC`.
fn clock(at: Timestamp) -> String {
    let minutes = at.0 / 60_000 % (24 * 60);
    format!("{:02}:{:02} UTC", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests;
