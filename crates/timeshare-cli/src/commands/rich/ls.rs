//! `ls` as a table: service, state, URL, who holds it and where it runs. What does not fit a
//! column (how long it lingers, a human hold, stale groups, the notes of holders) is a dim row
//! under the instance. A narrow terminal drops the least important columns, and the facts of a
//! dropped column move to that row, so no fact is lost and the URL stays whole.

use super::{
    bold, dim, holder_details, holder_names, holders_line, indented, link, plain, try_row,
    warn_rows,
};
use crate::commands::ls::{ForeignLine, InstanceLine, ListView, time_left};
use crate::term::block::{Block, INDENT};
use crate::term::look::Look;
use crate::term::table::{ALWAYS, Column, fit, home_path, state_dot, state_word_line};
use crate::term::{Line, Tone};
use std::path::Path;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::usecases::list::foreign_listener_text;
use timeshare_domain::ids::ProjectId;
use timeshare_domain::start_order::{name_without, waiting_word};

/// The columns that give way in a narrow terminal, the lowest number first.
const KEEP_CHECKOUT: u8 = 1;
const KEEP_HELD_BY: u8 = 2;
const KEEP_STATE: u8 = 3;

/// How many holders the column names; the note row lists the others.
const NAMED: usize = 2;

/// What `ls` was asked for, and where: it decides what an empty list says.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Scope {
    pub all_projects: bool,
    pub mine: bool,
    pub in_project: bool,
}

/// The rows of `ls`. With `all_projects` the instances are grouped under the name of their
/// project.
pub(crate) fn block(v: &ListView, scope: Scope, look: &Look) -> Block {
    let mut block = Block::new();
    let room = look.width.saturating_sub(INDENT);
    if v.instances.is_empty() {
        empty(&mut block, scope);
    } else {
        let under = if scope.all_projects { 2 } else { 0 };
        let layout = Layout::of(&v.instances, room.saturating_sub(under));
        if scope.all_projects {
            grouped(&mut block, &v.instances, &layout);
        } else {
            group(&mut block, &v.instances, &layout, 0, 0..v.instances.len());
        }
    }
    let foreign: Vec<String> = v.foreign.iter().map(foreign_text).collect();
    if !foreign.is_empty() || !v.warnings.is_empty() {
        block.gap();
    }
    warn_rows(&mut block, &foreign);
    warn_rows(&mut block, &v.warnings);
    block
}

/// Nothing listed: say why, and what helps. Outside a project `up` cannot help.
fn empty(block: &mut Block, scope: Scope) {
    if scope.all_projects {
        block.line(plain("No services are running in any project."));
    } else if !scope.in_project {
        block.line(plain(
            "This directory has no timeshare.toml, so there is no project to list.",
        ));
        block.line(try_row("timeshare ls --all-projects"));
    } else if scope.mine {
        block.line(plain("You hold no running services here."));
        block.line(try_row("timeshare ls"));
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

/// One heading and one table for each project, in the order the projects first appear, all
/// with the columns of one layout so that they do not jump. A project whose name another
/// project shares is told apart by its id.
fn grouped(block: &mut Block, instances: &[InstanceLine], layout: &Layout) {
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
        let of = (0..instances.len()).filter(|n| instances[*n].project == *id);
        group(block, instances, layout, 2, of);
    }
}

/// The header of the layout, then each of the instances `of` with its notes, `under` blanks in.
fn group(
    block: &mut Block,
    instances: &[InstanceLine],
    layout: &Layout,
    under: usize,
    of: impl Iterator<Item = usize>,
) {
    block.line(indented(under, layout.header.clone()));
    for n in of {
        let (Some(instance), Some(row)) = (instances.get(n), layout.rows.get(n)) else {
            continue;
        };
        block.line(indented(under, row.clone()));
        block.facts(under + 2, layout.notes(instance));
    }
}

/// The table of all instances, made once: the columns that fit, and what moved to the notes.
struct Layout {
    header: Line,
    rows: Vec<Line>,
    /// The headers of the columns that are there.
    kept: Vec<&'static str>,
    /// The URL did not fit beside the name: it leads the notes.
    url_moved: bool,
}

impl Layout {
    fn of(instances: &[InstanceLine], room: usize) -> Self {
        let all: Vec<&InstanceLine> = instances.iter().collect();
        let mut fitted = fit(columns(&all, true), true, room);
        let url_moved = fitted.lines.iter().any(|l| l.width() > room);
        if url_moved {
            fitted = fit(columns(&all, false), true, room);
        }
        let mut lines = fitted.lines.into_iter();
        Self {
            header: lines.next().unwrap_or_default(),
            rows: lines.collect(),
            kept: fitted.kept,
            url_moved,
        }
    }

    fn has(&self, header: &str) -> bool {
        self.kept.contains(&header)
    }

    /// What the columns do not show: the URL when it did not fit, the facts of a column that
    /// went (all the holders when the column of holders went), holder details, the holders
    /// that the column does not name, the time left of a linger or a human hold, and stale
    /// groups.
    fn notes(&self, i: &InstanceLine) -> Vec<Line> {
        let mut facts = Vec::new();
        if self.url_moved {
            facts.push(link(&i.url));
        }
        let mut texts = Vec::new();
        if !self.has("STATE") {
            texts.push(waiting_word(i.state, &i.waiting_for));
        }
        if self.has("HELD BY") {
            texts.extend(holder_details(i.holders.get(..NAMED).unwrap_or(&i.holders)));
            if let Some(rest) = i.holders.get(NAMED..).filter(|r| !r.is_empty()) {
                texts.push(format!("also held by {}", holders_line(rest)));
            }
        } else if i.holders.is_empty() {
            texts.push("no holders".to_owned());
        } else {
            texts.push(format!("held by {}", holders_line(&i.holders)));
        }
        if let Some(left) = i.lingering_left_ms {
            texts.push(format!("lingering, {} left", time_left(left)));
        }
        if let Some(left) = i.human_time_left_ms {
            texts.push(format!("human hold, {} left", time_left(left)));
        }
        if let Some(groups) = &i.stale {
            texts.push(format!("stale: {}", groups.join(", ")));
        }
        if !self.has("CHECKOUT") {
            texts.push(place(i));
        }
        facts.extend(texts.into_iter().map(dim));
        facts
    }
}

fn columns(instances: &[&InstanceLine], with_url: bool) -> Vec<Column> {
    let each = |cell: &dyn Fn(&InstanceLine) -> Line| -> Vec<Line> {
        instances.iter().map(|i| cell(i)).collect()
    };
    let mut columns = vec![
        Column::new("SERVICE", ALWAYS, each(&|i| service_name(i))),
        Column::new("STATE", KEEP_STATE, each(&|i| state_cell(i)))
            .compact("", each(&|i| state_dot(i.state))),
    ];
    if with_url {
        columns.push(Column::new("URL", ALWAYS, each(&|i| link(&i.url))));
    }
    columns.push(Column::new(
        "HELD BY",
        KEEP_HELD_BY,
        each(&|i| {
            if i.holders.is_empty() {
                dim("none")
            } else {
                plain(holder_names(&i.holders, NAMED))
            }
        }),
    ));
    columns.push(Column::new(
        "CHECKOUT",
        KEEP_CHECKOUT,
        each(&|i| dim(place(i))),
    ));
    columns
}

/// The service in bold, and `(without api)` after it, dim.
fn service_name(i: &InstanceLine) -> Line {
    let name = bold(&i.service);
    let with = name_without(&i.service, &i.without);
    match with.strip_prefix(i.service.as_str()) {
        Some(rest) if !rest.is_empty() => name.text(Tone::Dim, rest),
        _ => name,
    }
}

/// `● starting`, and `(waiting for api)` after it, dim, for a held instance.
fn state_cell(i: &InstanceLine) -> Line {
    let word = state_word_line(i.state);
    let with = waiting_word(i.state, &i.waiting_for);
    match with.strip_prefix(i.state) {
        Some(rest) if !rest.is_empty() => word.text(Tone::Dim, rest),
        _ => word,
    }
}

/// The worktree branch, or the path of the checkout with the home directory as `~`, and
/// `variant NAME` after it for an instance in a variant.
fn place(i: &InstanceLine) -> String {
    let place = match (&i.branch, i.worktree) {
        (Some(branch), true) => format!("worktree {branch}"),
        _ => home_path(Path::new(&i.checkout)),
    };
    match &i.variant {
        Some(variant) => format!("{place}  variant {variant}"),
        None => place,
    }
}

#[cfg(test)]
mod tests;
