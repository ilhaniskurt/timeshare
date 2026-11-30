//! The text `dev` and `dev down` print.

use crate::commands::{HolderView, holders_text, plural, warning_lines};
use serde::Serialize;
use timeshare_app::usecases::dev::DownReport;
use timeshare_domain::instance::{Instance, InstanceState, ReadinessOutcome};

/// `1. api https://localhost:7078 ● ready · 2 holders`. The dot shows only when ready.
pub(crate) fn list_line(
    n: usize,
    service: &str,
    url: &str,
    status: &str,
    holders: usize,
) -> String {
    let dot = if status == "ready" { "● " } else { "" };
    let s = plural(holders);
    format!("{n}. {service} {url} {dot}{status} · {holders} holder{s}")
}

/// The one word for how an instance is doing; `gone` when it is no longer stored.
pub(crate) fn status_word(inst: Option<&Instance>) -> &'static str {
    let Some(inst) = inst else {
        return "gone";
    };
    match (inst.state, inst.readiness) {
        (InstanceState::Ready, Some(outcome @ ReadinessOutcome::Listening))
        | (
            InstanceState::Starting,
            Some(outcome @ (ReadinessOutcome::TimedOut | ReadinessOutcome::Exited { .. })),
        ) => outcome.word(),
        (state, _) => state.as_str(),
    }
}

/// `── api (https://localhost:7078) ──`: printed in place of clearing the screen.
pub(crate) fn header(service: &str, url: &str) -> String {
    format!("── {service} ({url}) ──")
}

/// The line prefix of the interleaved view: `api │ `.
pub(crate) fn prefix(service: &str) -> String {
    format!("{service} │ ")
}

/// A partial line longer than this is printed without waiting for its end.
const MAX_PENDING: usize = 4096;

/// Appends `bytes` to `pending` and takes out every complete line, each ending in `\n`.
/// A line ends at `\n`, `\r\n` or a lone `\r` (a progress update, printed with `\n`).
/// A partial last line stays in `pending` until it ends or grows past 4 KiB.
pub(crate) fn take_lines(pending: &mut Vec<u8>, bytes: &[u8]) -> Vec<Vec<u8>> {
    pending.extend_from_slice(bytes);
    let mut lines = Vec::new();
    while let Some(end) = pending.iter().position(|b| *b == b'\n' || *b == b'\r') {
        if pending[end] == b'\n' || pending.get(end + 1) == Some(&b'\n') {
            let through = if pending[end] == b'\n' { end } else { end + 1 };
            lines.push(pending.drain(..=through).collect());
        } else if end + 1 < pending.len() {
            let mut line: Vec<u8> = pending.drain(..=end).collect();
            line.pop();
            line.push(b'\n');
            lines.push(line);
        } else {
            // A `\r` at the end may be the start of `\r\n`: wait for the next byte.
            break;
        }
    }
    if pending.len() > MAX_PENDING {
        let mut line = std::mem::take(pending);
        line.push(b'\n');
        lines.push(line);
    }
    lines
}

/// `api holders: you (human), s-ab12 "editing map SSE"`.
pub(crate) fn holders_line(service: &str, holders: &[HolderView]) -> String {
    if holders.is_empty() {
        return format!("{service} holders: none");
    }
    format!("{service} holders: {}", holders_text(holders))
}

/// `dev down` as JSON.
#[derive(Serialize)]
pub struct DownView {
    stopped: Vec<StoppedView>,
    kept: Vec<KeptView>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct StoppedView {
    service: String,
    instance: String,
}

#[derive(Serialize)]
struct KeptView {
    service: String,
    instance: String,
    holders: Vec<HolderView>,
}

/// The view of a `dev down` report.
pub fn down_view(r: &DownReport) -> DownView {
    DownView {
        stopped: r
            .stopped
            .iter()
            .map(|t| StoppedView {
                service: t.service.0.clone(),
                instance: t.instance.0.clone(),
            })
            .collect(),
        kept: r
            .kept
            .iter()
            .map(|(t, holders)| KeptView {
                service: t.service.0.clone(),
                instance: t.instance.0.clone(),
                holders: holders.iter().map(HolderView::from).collect(),
            })
            .collect(),
        warnings: r.warnings.clone(),
    }
}

/// `stopped: api, web`, `kept: api (held by s-ab12 "note")`, then `  warning: …` lines.
pub fn down_text(v: &DownView) -> String {
    let mut out = Vec::new();
    if !v.stopped.is_empty() {
        let names: Vec<&str> = v.stopped.iter().map(|s| s.service.as_str()).collect();
        out.push(format!("stopped: {}", names.join(", ")));
    }
    if !v.kept.is_empty() {
        let each: Vec<String> = v
            .kept
            .iter()
            .map(|k| format!("{} (held by {})", k.service, holders_text(&k.holders)))
            .collect();
        out.push(format!("kept: {}", each.join(", ")));
    }
    if out.is_empty() {
        out.push("nothing to stop".into());
    }
    let mut warnings = Vec::new();
    warning_lines(&mut warnings, &v.warnings);
    out.extend(warnings.into_iter().map(|w| format!("  {w}")));
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_line_dot_only_when_ready() {
        assert_eq!(
            list_line(1, "api", "https://localhost:7078", "ready", 2),
            "1. api https://localhost:7078 ● ready · 2 holders"
        );
        assert_eq!(
            list_line(2, "web", "http://localhost:5173", "crashed", 1),
            "2. web http://localhost:5173 crashed · 1 holder"
        );
    }

    #[test]
    fn partial_lines_wait_for_their_newline() {
        let mut pending = Vec::new();
        assert_eq!(take_lines(&mut pending, b"par"), Vec::<Vec<u8>>::new());
        assert_eq!(
            take_lines(&mut pending, b"tial\nnext\nhal"),
            vec![b"partial\n".to_vec(), b"next\n".to_vec()]
        );
        assert_eq!(pending, b"hal");
    }

    #[test]
    fn carriage_returns_end_lines_too() {
        let mut pending = Vec::new();
        assert_eq!(
            take_lines(&mut pending, b"10%\r20%\rdone\r\nnext\r"),
            vec![b"10%\n".to_vec(), b"20%\n".to_vec(), b"done\r\n".to_vec()]
        );
        // The last `\r` waits: it may be the start of `\r\n`.
        assert_eq!(pending, b"next\r");
        assert_eq!(take_lines(&mut pending, b"\n"), vec![b"next\r\n".to_vec()]);
    }

    #[test]
    fn a_long_partial_line_is_flushed() {
        let mut pending = Vec::new();
        let long = vec![b'x'; MAX_PENDING + 1];
        let lines = take_lines(&mut pending, &long);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].len(), MAX_PENDING + 2);
        assert_eq!(pending, Vec::<u8>::new());
    }
}
