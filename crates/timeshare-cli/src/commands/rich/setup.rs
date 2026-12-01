//! `setup`: what the plugin of a harness is, or what was done to it.

use super::{bold, dim, done_row, facts, marked, plain, try_row, warn_rows};
use crate::commands::setup::{RESTART, SetupResult, SetupView};
use crate::term::block::Block;
use crate::term::table::mark;

pub(crate) fn block(v: &SetupView) -> Block {
    let mut block = Block::new();
    let h = v.harness;
    let m = v.marketplace.as_deref().unwrap_or("an unknown source");
    let from = || dim(format!(" from {m}"));
    match v.result {
        SetupResult::Installed => {
            done_row(&mut block, bold(h).append(plain(" set up")).append(from()));
        }
        SetupResult::Replaced => done_row(
            &mut block,
            bold(h)
                .append(plain(" replaced"))
                .append(dim(format!(" with {m}"))),
        ),
        SetupResult::AlreadySetUp => done_row(
            &mut block,
            bold(h).append(plain(" already set up")).append(from()),
        ),
        SetupResult::Removed => done_row(&mut block, bold(h).append(plain(" removed"))),
        SetupResult::Declined => {
            block.line(bold(h).append(dim(": nothing changed")));
        }
        SetupResult::NotSetUp => {
            block.line(marked(
                mark::pending(),
                bold(h).append(plain(" not set up")),
            ));
            block.gap();
            block.line(try_row(&format!("timeshare setup {h}")));
        }
        SetupResult::Partial => {
            block.wrapped(
                marked(
                    mark::warn(),
                    bold(h).append(plain(" marketplace added")).append(from()),
                ),
                2,
            );
            block.wrapped_in(2, dim("The plugin is not installed."), 0);
            block.gap();
            block.line(try_row(&format!("timeshare setup {h}")));
        }
        SetupResult::SetUp => {
            done_row(&mut block, bold(h).append(plain(" set up")));
            let version = v.plugin_version.as_deref().unwrap_or("unknown version");
            facts(
                &mut block,
                2,
                vec![
                    ("plugin".to_owned(), plain(version)),
                    ("marketplace".to_owned(), plain(m)),
                ],
            );
        }
    }
    if v.restart {
        warn_rows(&mut block, &[RESTART.to_owned()]);
    }
    block
}

#[cfg(test)]
mod tests;
