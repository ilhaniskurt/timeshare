//! `update`: the block that says what it would do (`--check`, and before the question), and the
//! summary of what it did. Both are label and value rows with a mark that says if the row is
//! fine. The live progress of the work is not here: this text is static.

use super::{bold, dim, done_row, indented, marked, plain, try_row, warn_rows};
use crate::commands::plural;
use crate::commands::update::{RERUN, Summary, binary_action, plugin_action, schema_text};
use crate::term::block::Block;
use crate::term::table::mark;
use crate::term::{Line, Tone};
use timeshare_app::usecases::setup::describe_source;
use timeshare_app::usecases::update::{UpdateCheck, UpdateReport};
use timeshare_domain::install::{BinaryStep, HarnessStatus, PluginStep, SchemaCheck};

/// The width of the label of a part, and the blanks in front of what is under it.
const KEY: usize = 9;
const UNDER: usize = KEY + 2;

/// A row of the check: a mark, the part, what it is now, and a dim row of what update does.
fn part(block: &mut Block, mark: Line, name: &str, now: Line, update: Option<String>) {
    let row = marked(mark, Line::new().text(Tone::Dim, format!("{name:<KEY$}"))).append(now);
    block.wrapped(row, UNDER);
    if let Some(update) = update {
        block.wrapped_in(UNDER, dim(format!("update: {update}")), 8);
    }
}

/// The parts of the install and what `update` would do to each.
pub(crate) fn check_block(check: &UpdateCheck) -> Block {
    let mut block = Block::new();
    let binary_mark = if matches!(check.plan.binary, BinaryStep::Refuse(_)) {
        mark::fail()
    } else {
        mark::ok()
    };
    part(
        &mut block,
        binary_mark,
        "binary",
        plain(&check.install_line).append(dim(format!("   {}", check.version))),
        Some(binary_action(&check.plan.binary)),
    );
    let plugin = plugin_now(check);
    let plugin_mark = if matches!(check.harness, Some((_, HarnessStatus::Installed { .. }))) {
        mark::ok()
    } else {
        mark::warn()
    };
    part(
        &mut block,
        plugin_mark,
        "plugin",
        plugin,
        Some(plugin_action(&check.plan.plugin)),
    );
    state_part(&mut block, check);
    let n = check.running.len();
    let mut running = Vec::new();
    if n > 0 {
        running.push(format!(
            "{n} instance{} (they keep the old binary until restarted)",
            plural(n)
        ));
    }
    running.extend(
        check
            .other_schema
            .iter()
            .map(|(schema, k)| format!("{k} unreadable, schema {schema}")),
    );
    if running.is_empty() {
        part(&mut block, mark::ok(), "running", dim("none"), None);
    } else {
        part(
            &mut block,
            mark::warn(),
            "running",
            plain(running.join(", ")),
            None,
        );
    }
    block
}

fn plugin_now(check: &UpdateCheck) -> Line {
    match &check.harness {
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
        _ if check.harness_error.is_some() => plain(format!(
            "skipped ({})",
            check.harness_error.as_deref().unwrap_or_default()
        )),
        _ if check.plan.plugin == PluginStep::Skip => plain("skipped"),
        _ => plain("not set up"),
    }
}

fn state_part(block: &mut Block, check: &UpdateCheck) {
    if check.other_schema.is_empty() {
        let differs = matches!(check.schema, SchemaCheck::Differs { .. });
        let mark = if differs { mark::warn() } else { mark::ok() };
        part(
            block,
            mark,
            "state",
            plain(schema_text(&check.schema)),
            None,
        );
        return;
    }
    let found: Vec<String> = check.other_schema.keys().map(u32::to_string).collect();
    part(
        block,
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
pub(crate) fn summary(check: &UpdateCheck, report: &UpdateReport, s: &Summary) -> Block {
    let mut block = Block::new();
    match (&report.binary, &s.new_version) {
        (_, Some(new)) => part(
            &mut block,
            mark::ok(),
            "binary",
            dim(format!("{} → ", check.version)).append(bold(new)),
            None,
        ),
        (Some(b), None) => part(
            &mut block,
            mark::ok(),
            "binary",
            plain("already up to date").append(dim(format!(" ({})", b.version))),
            None,
        ),
        (None, None) => part(
            &mut block,
            mark::pending(),
            "binary",
            dim("not changed"),
            None,
        ),
    }
    if !matches!(check.schema, SchemaCheck::Unknown) {
        part(
            &mut block,
            mark::ok(),
            "state",
            plain(schema_text(&check.schema)),
            None,
        );
    }
    plugin_part(&mut block, check, s);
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
        next.line(indented(2, try_row("timeshare restart <service>")));
    }
    if s.failed_after_binary {
        warn_rows(
            &mut next,
            &["the binary is updated; the plugin step failed".to_owned()],
        );
        next.line(indented(2, try_row(RERUN)));
    }
    if !next.is_empty() {
        block.gap();
        block.append(next);
    }
    block
}

fn plugin_part(block: &mut Block, check: &UpdateCheck, s: &Summary) {
    if let Some(e) = &s.plugin_error {
        part(
            block,
            mark::fail(),
            "plugin",
            plain(format!("failed: {e}")),
            None,
        );
        return;
    }
    match &check.plan.plugin {
        PluginStep::Reinstall => part(block, mark::ok(), "plugin", plain("reinstalled"), None),
        PluginStep::Update { .. } => part(block, mark::ok(), "plugin", plain("updated"), None),
        PluginStep::NotSetUp => {
            part(block, mark::pending(), "plugin", dim("not set up"), None);
            block.line(indented(UNDER, try_row("timeshare setup cc")));
        }
        PluginStep::Unfinished => {
            part(block, mark::warn(), "plugin", plain("not installed"), None);
            block.line(indented(UNDER, try_row("timeshare setup cc")));
        }
        PluginStep::Skip => {
            if let Some(why) = &check.harness_error {
                part(
                    block,
                    mark::warn(),
                    "plugin",
                    plain(format!("skipped ({why})")),
                    None,
                );
            }
        }
    }
}

/// `--check` plus what the check found when there is nothing to do.
pub(crate) fn nothing_to_do(check: &UpdateCheck) -> Block {
    let mut block = check_block(check);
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

#[cfg(test)]
mod tests;
