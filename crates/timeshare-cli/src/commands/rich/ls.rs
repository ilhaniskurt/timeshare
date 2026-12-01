//! `ls` as a table: service, state, URL, who holds it and where it runs. What does not fit a
//! column (how long it lingers, a human hold, stale groups, the notes of holders) is a dim row
//! under the instance. A narrow terminal drops the least important columns, and the facts of a
//! dropped column move to that row, so no fact is lost and the URL stays whole.

use super::{
    bold, dim, holder_details, holder_names, holders_line, indented, link, note_row, plain,
    try_row, warn_rows,
};
use crate::commands::ls::{ForeignLine, InstanceLine, ListView, time_left};
use crate::term::block::{Block, INDENT};
use crate::term::look::Look;
use crate::term::table::{ALWAYS, Column, fit, home_path, state_dot, state_word_line};
use std::path::Path;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::usecases::list::foreign_listener_text;
use timeshare_domain::ids::ProjectId;

/// The columns that give way in a narrow terminal, the lowest number first.
const KEEP_CHECKOUT: u8 = 1;
const KEEP_HELD_BY: u8 = 2;
const KEEP_STATE: u8 = 3;

/// The rows of `ls`. With `all_projects` the instances are grouped under the name of their
/// project.
pub(crate) fn block(v: &ListView, all_projects: bool, look: &Look) -> Block {
    let mut block = Block::new();
    let room = look.width.saturating_sub(INDENT);
    if v.instances.is_empty() {
        empty(&mut block, all_projects);
    } else if all_projects {
        grouped(&mut block, &v.instances, room);
    } else {
        let all: Vec<&InstanceLine> = v.instances.iter().collect();
        table(&mut block, &all, room, 0);
    }
    let foreign: Vec<String> = v.foreign.iter().map(foreign_text).collect();
    if !foreign.is_empty() || !v.warnings.is_empty() {
        block.gap();
    }
    warn_rows(&mut block, &foreign);
    warn_rows(&mut block, &v.warnings);
    block
}

fn empty(block: &mut Block, all_projects: bool) {
    if all_projects {
        block.line(plain("No services are running in any project."));
    } else {
        block.line(plain("No shared services are running here yet."));
        block.line(try_row("timeshare up"));
    }
}

fn foreign_text(f: &ForeignLine) -> String {
    let info = ListenerInfo {
        pid: f.pid,
        cmd: f.cmd.clone(),
    };
    foreign_listener_text(f.port, &info)
}

/// One heading and one table for each project, in the order the projects first appear. A
/// project whose name another project shares is told apart by its id.
fn grouped(block: &mut Block, instances: &[InstanceLine], room: usize) {
    let mut projects: Vec<&str> = Vec::new();
    for i in instances {
        if !projects.contains(&i.project.as_str()) {
            projects.push(&i.project);
        }
    }
    let named = |id: &str| ProjectId(id.to_owned()).name().to_owned();
    for (at, id) in projects.iter().enumerate() {
        if at > 0 {
            block.gap();
        }
        let shared = projects.iter().filter(|o| named(o) == named(id)).count() > 1;
        block.line(bold(if shared { (*id).to_owned() } else { named(id) }));
        let of: Vec<&InstanceLine> = instances.iter().filter(|i| i.project == *id).collect();
        table(block, &of, room, 2);
    }
}

/// The table of `instances` indented by `under`, each row followed by its notes.
fn table(block: &mut Block, instances: &[&InstanceLine], room: usize, under: usize) {
    let fitted = fit(columns(instances), true, room.saturating_sub(under));
    let kept = |header: &str| fitted.kept.contains(&header);
    let (state, held, place) = (kept("STATE"), kept("HELD BY"), kept("CHECKOUT"));
    let mut lines = fitted.lines.into_iter();
    if let Some(header) = lines.next() {
        block.line(indented(under, header));
    }
    for (instance, row) in instances.iter().zip(lines) {
        block.line(indented(under, row));
        let notes = notes(instance, state, held, place);
        if !notes.is_empty() {
            note_row(block, under + 2, &notes.join(" · "));
        }
    }
}

fn columns(instances: &[&InstanceLine]) -> Vec<Column> {
    let each = |cell: &dyn Fn(&InstanceLine) -> crate::term::Line| -> Vec<_> {
        instances.iter().map(|i| cell(i)).collect()
    };
    vec![
        Column::new("SERVICE", ALWAYS, each(&|i| bold(&i.service))),
        Column::new("STATE", KEEP_STATE, each(&|i| state_word_line(i.state)))
            .compact("", each(&|i| state_dot(i.state))),
        Column::new("URL", ALWAYS, each(&|i| link(&i.url))),
        Column::new(
            "HELD BY",
            KEEP_HELD_BY,
            each(&|i| {
                if i.holders.is_empty() {
                    dim("none")
                } else {
                    plain(holder_names(&i.holders, 2))
                }
            }),
        ),
        Column::new("CHECKOUT", KEEP_CHECKOUT, each(&|i| dim(place(i)))),
    ]
}

/// The worktree branch, or the path of the checkout with the home directory as `~`.
fn place(i: &InstanceLine) -> String {
    match (&i.branch, i.worktree) {
        (Some(branch), true) => format!("worktree {branch}"),
        _ => home_path(Path::new(&i.checkout)),
    }
}

/// What the columns do not show: the facts of a column that went (the holders with their notes
/// when the column of holders went), then holder details, the time left of a linger or a human hold, and stale groups.
fn notes(i: &InstanceLine, state: bool, held: bool, place_kept: bool) -> Vec<String> {
    let mut parts = Vec::new();
    if !state {
        parts.push(i.state.to_owned());
    }
    if held {
        parts.extend(holder_details(&i.holders));
    } else if i.holders.is_empty() {
        parts.push("no holders".to_owned());
    } else {
        parts.push(format!("held by {}", holders_line(&i.holders)));
    }
    if let Some(left) = i.lingering_left_ms {
        parts.push(format!("lingering, {} left", time_left(left)));
    }
    if let Some(left) = i.human_time_left_ms {
        parts.push(format!("human hold, {} left", time_left(left)));
    }
    if let Some(groups) = &i.stale {
        parts.push(format!("stale: {}", groups.join(", ")));
    }
    if !place_kept {
        parts.push(place(i));
    }
    parts
}

#[cfg(test)]
mod tests;
