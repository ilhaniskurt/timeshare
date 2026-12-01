//! `update`: the block that says what it would do (`--check`, and before the question), and the
//! summary of what it did. Both are label and value rows with a mark that says if the row is
//! fine. The live progress of the work is not here: this text is static.

use super::{
    bold, dim, done_row, first_line, indented, marked, plain, rest_rows, try_row, warn_rows,
};
use crate::commands::plural;
use crate::commands::update::{
    RERUN, Rebuilt, Summary, binary_action, plugin_action, rebuilt, running_parts, schema_text,
};
use crate::term::block::Block;
use crate::term::look::Look;
use crate::term::table::mark;
use crate::term::{Line, Tone};
use timeshare_app::usecases::setup::describe_source;
use timeshare_app::usecases::update::{UpdateCheck, UpdateReport};
use timeshare_domain::install::{BinaryStep, HarnessStatus, PluginStep, SchemaCheck};

/// The width of the label of a part, and the blanks in front of what is under it.
const KEY: usize = 9;
const UNDER: usize = KEY + 2;
/// Below this many columns a part is a label row with its value under it.
const STACK_BELOW: usize = 64;

/// The rows of the parts of an install: a mark, the part, what it is now, and dim rows of what
/// update does. In a narrow terminal the label has its own row and the rest sits under it.
struct Parts {
    block: Block,
    stacked: bool,
}

impl Parts {
    fn new(width: usize) -> Self {
        Self {
            block: Block::new(),
            stacked: width < STACK_BELOW,
        }
    }

    /// Where what is under a part starts.
    fn under(&self) -> usize {
        if self.stacked { 4 } else { UNDER }
    }

    fn part(&mut self, mark: Line, name: &str, now: Line, update: Option<String>) {
        let under = self.under();
        if self.stacked {
            self.block.line(marked(mark, dim(name)));
            self.block.wrapped_in(under, now, 0);
        } else {
            let label = Line::new().text(Tone::Dim, format!("{name:<KEY$}"));
            self.block.wrapped(marked(mark, label).append(now), UNDER);
        }
        if let Some(update) = update {
            self.update_row(&update);
        }
    }

    /// What update does with the part above, dim.
    fn update_row(&mut self, update: &str) {
        let under = self.under();
        self.block
            .wrapped_in(under, dim(format!("update: {update}")), 8);
    }

    /// The lines after the first of an outside text, under the value.
    fn rest(&mut self, text: &str) {
        let under = self.under();
        rest_rows(&mut self.block, under, text);
    }

    fn line(&mut self, line: Line) {
        self.block.line(line);
    }
}

/// `✔` when the plugin is there, `○` when it is not wanted or not set up, `!` when it needs a
/// look: half installed, or its state could not be read.
fn plugin_mark(check: &UpdateCheck) -> Line {
    match (&check.harness, &check.harness_error) {
        (_, Some(_)) | (Some((_, HarnessStatus::Partial { .. })), None) => mark::warn(),
        (Some((_, HarnessStatus::Installed { .. })), None) => mark::ok(),
        (Some((_, HarnessStatus::NotInstalled)) | None, None) => mark::pending(),
    }
}

/// The parts of the install and what `update` would do to each, for a terminal of `width`
/// columns.
pub(crate) fn check_block(check: &UpdateCheck, width: usize) -> Block {
    let mut parts = Parts::new(width);
    let binary_mark = if matches!(check.plan.binary, BinaryStep::Refuse(_)) {
        mark::fail()
    } else {
        mark::ok()
    };
    parts.part(
        binary_mark,
        "binary",
        plain(&check.install_line).append(dim(format!("   {}", check.version))),
        Some(binary_action(&check.plan.binary)),
    );
    let (plugin, why) = plugin_now(check);
    parts.part(plugin_mark(check), "plugin", plugin, None);
    if let Some(why) = why {
        parts.rest(&why);
    }
    parts.update_row(&plugin_action(&check.plan.plugin));
    state_part(&mut parts, check);
    let running = running_parts(check);
    if running.is_empty() {
        parts.part(mark::ok(), "running", dim("none"), None);
    } else {
        parts.part(mark::warn(), "running", plain(running.join(", ")), None);
    }
    parts.block
}

/// What the plugin is now, and the lines after the first of the reason that its state could
/// not be read, if that has several.
fn plugin_now(check: &UpdateCheck) -> (Line, Option<String>) {
    let now = match &check.harness {
        Some((
            name,
            HarnessStatus::Installed {
                marketplace,
                plugin_version,
            },
        )) => plain(format!(
            "{name}: {}",
            plugin_version.as_deref().unwrap_or("unknown version")
        ))
        .append(dim(format!(
            "   (marketplace: {})",
            describe_source(marketplace)
        ))),
        Some((name, HarnessStatus::Partial { marketplace })) => {
            plain(format!("{name}: not installed")).append(dim(format!(
                "   (marketplace: {})",
                describe_source(marketplace)
            )))
        }
        _ if check.harness_error.is_some() => {
            let why = check.harness_error.as_deref().unwrap_or_default();
            plain(format!("skipped ({})", first_line(why)))
        }
        _ if check.plan.plugin == PluginStep::Skip => plain("skipped"),
        _ => plain("not set up"),
    };
    (now, check.harness_error.clone())
}

fn state_part(parts: &mut Parts, check: &UpdateCheck) {
    if check.other_schema.is_empty() {
        let mark = match check.schema {
            SchemaCheck::Differs { .. } => mark::warn(),
            SchemaCheck::Unknown => mark::pending(),
            SchemaCheck::Same(_) => mark::ok(),
        };
        parts.part(mark, "state", plain(schema_text(&check.schema)), None);
        return;
    }
    let found: Vec<String> = check.other_schema.keys().map(u32::to_string).collect();
    parts.part(
        mark::warn(),
        "state",
        plain(format!(
            "found schema {} files; this timeshare uses schema {}",
            found.join(", "),
            check.state_schema
        )),
        Some(schema_text(&check.schema)),
    );
}

/// What `update` did.
pub(crate) fn summary(
    check: &UpdateCheck,
    report: &UpdateReport,
    s: &Summary,
    width: usize,
) -> Block {
    let mut parts = Parts::new(width);
    match (&report.binary, &s.new_version) {
        (_, Some(new)) => {
            let now = match rebuilt(check, new) {
                Rebuilt::Same(commit) => {
                    plain("rebuilt, same commit").append(dim(format!(" ({commit})")))
                }
                Rebuilt::FromTo(from, to) => dim(format!("{from} → ")).append(bold(&to)),
            };
            parts.part(mark::ok(), "binary", now, None);
        }
        (Some(b), None) => parts.part(
            mark::ok(),
            "binary",
            plain("already up to date").append(dim(format!(" ({})", b.version))),
            None,
        ),
        (None, None) if check.plan.binary == BinaryStep::Current => {
            parts.part(mark::ok(), "binary", plain("already up to date"), None);
        }
        (None, None) => parts.part(mark::pending(), "binary", dim("not changed"), None),
    }
    if !matches!(check.schema, SchemaCheck::Unknown) {
        parts.part(mark::ok(), "state", plain(schema_text(&check.schema)), None);
    }
    plugin_part(&mut parts, check, s);
    let mut next = Block::new();
    if s.restart {
        warn_rows(&mut next, &["restart Claude Code".to_owned()]);
    }
    let still = report.still_running.len();
    if still > 0 && s.new_version.is_some() {
        let keeps = if still == 1 { "keeps" } else { "keep" };
        warn_rows(
            &mut next,
            &[format!(
                "{still} running instance{} {keeps} the old binary until restarted",
                plural(still)
            )],
        );
        next.long(2, try_row("timeshare restart <service>"));
    }
    if s.failed_after_binary {
        warn_rows(
            &mut next,
            &["the binary is updated; the plugin step failed".to_owned()],
        );
        next.long(2, try_row(RERUN));
    }
    let mut block = parts.block;
    if !next.is_empty() {
        block.gap();
        block.append(next);
    }
    block
}

fn plugin_part(parts: &mut Parts, check: &UpdateCheck, s: &Summary) {
    if let Some(e) = &s.plugin_error {
        let failed = format!("failed: {e}");
        parts.part(mark::fail(), "plugin", plain(first_line(&failed)), None);
        parts.rest(&failed);
        return;
    }
    match &check.plan.plugin {
        PluginStep::Reinstall => parts.part(mark::ok(), "plugin", plain("reinstalled"), None),
        PluginStep::Update { .. } => parts.part(mark::ok(), "plugin", plain("updated"), None),
        PluginStep::Current => {
            parts.part(mark::ok(), "plugin", plain("already up to date"), None);
        }
        PluginStep::NotSetUp => {
            parts.part(mark::pending(), "plugin", dim("not set up"), None);
            parts.line(indented(parts.under(), try_row("timeshare setup cc")));
        }
        PluginStep::Unfinished => {
            parts.part(mark::warn(), "plugin", plain("not installed"), None);
            parts.line(indented(parts.under(), try_row("timeshare setup cc")));
        }
        PluginStep::Skip => {
            if let Some(why) = &check.harness_error {
                let skipped = format!("skipped ({why})");
                parts.part(mark::warn(), "plugin", plain(first_line(&skipped)), None);
                parts.rest(&skipped);
            }
        }
    }
}

/// `--check` plus what the check found when there is nothing to do.
pub(crate) fn nothing_to_do(check: &UpdateCheck, width: usize) -> Block {
    let mut block = check_block(check, width);
    block.gap();
    done_row(&mut block, plain("nothing to update"));
    block
}

/// The user answered No to the question.
pub(crate) fn declined() -> Block {
    let mut block = Block::new();
    block.line(dim("Nothing changed."));
    block
}

/// The update stopped before it changed anything; `message` says what to do.
pub(crate) fn cancelled(message: &str) -> Block {
    let mut block = Block::new();
    warn_rows(&mut block, &[message.to_owned()]);
    block
}

/// What `update` shows a person at the end, kept as data until the width is known.
#[derive(Clone, Debug)]
pub(crate) enum Shown {
    Check(UpdateCheck),
    NothingToDo(UpdateCheck),
    Declined,
    Cancelled(String),
    Summary {
        check: UpdateCheck,
        report: UpdateReport,
        summary: Summary,
    },
}

impl Shown {
    /// The text for a terminal that has `look`.
    pub(crate) fn render(&self, look: &Look) -> String {
        let width = look.width;
        match self {
            Self::Check(check) => check_block(check, width),
            Self::NothingToDo(check) => nothing_to_do(check, width),
            Self::Declined => declined(),
            Self::Cancelled(message) => cancelled(message),
            Self::Summary {
                check,
                report,
                summary: s,
            } => summary(check, report, s, width),
        }
        .render(look)
    }
}

#[cfg(test)]
mod tests;
