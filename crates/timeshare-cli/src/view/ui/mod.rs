//! The rendering of the viewer. `draw` only reads the model and hands back the hit map of the
//! tab bar. The screen is the tab bar, a rule, the body, a rule and the footer; `areas` and
//! `pane_size` are the one place that says how big each part is, for the model as well as
//! for the drawing.

pub(crate) mod grid;
pub(crate) mod home;
pub(crate) mod log;
pub(crate) mod overlay;
pub(crate) mod process;
pub(crate) mod tab_bar;
pub(crate) mod text;

#[cfg(test)]
mod support;
#[cfg(test)]
mod tests;

use crate::view::log_pane::LogPane;
use crate::view::model::{HitMap, Model};
use crate::view::ui::text::{dim, line_of, piece, plain, put, put_right};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use timeshare_app::usecases::project_view::Relation;
use timeshare_domain::dev_run::DevRunFailure;
use timeshare_domain::instance::InstanceState;

/// From this width the info panel of a process is at the right, else at the bottom.
pub(crate) const SIDE_PANEL_MIN: u16 = 110;

/// The blank columns at the left of every part of the screen.
pub(crate) const GUTTER: u16 = 1;

/// The right side of the footer.
const FOOTER_RIGHT: &str = "q quit · ^Q leave + quit";

/// The parts of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Areas {
    pub(crate) tabs: Rect,
    pub(crate) top_rule: Rect,
    pub(crate) body: Rect,
    pub(crate) bottom_rule: Rect,
    pub(crate) footer: Rect,
}

/// The parts of a screen of `size`. On a small screen the footer and the rules go first:
/// the tab bar has the first row, the footer the last one, the rules need three rows of body
/// together.
pub(crate) fn areas((width, height): (u16, u16)) -> Areas {
    let tabs_h = height.min(1);
    let left = height - tabs_h;
    let footer_h = left.min(1);
    let left = left - footer_h;
    let (rule, body_h) = if left >= 3 { (1, left - 2) } else { (0, left) };
    let body_y = tabs_h + rule;
    Areas {
        tabs: Rect::new(0, 0, width, tabs_h),
        top_rule: Rect::new(0, tabs_h, width, rule),
        body: Rect::new(0, body_y, width, body_h),
        bottom_rule: Rect::new(0, body_y + body_h, width, rule),
        footer: Rect::new(0, height - footer_h, width, footer_h),
    }
}

/// The size of the log area of a process tab on a screen of `size`: `has_instance` is for a
/// tab that shows an instance (it has the panel), `failure` is the failure text above the log.
pub(crate) fn pane_size(
    size: (u16, u16),
    has_instance: bool,
    failure: Option<&DevRunFailure>,
) -> (u16, u16) {
    let body = areas(size).body;
    let log = process::areas(body, size.1, has_instance, failure).log;
    (log.width, log.height)
}

/// Draws the screen and returns where the tabs are.
pub(crate) fn draw(frame: &mut Frame<'_>, model: &Model) -> HitMap {
    let screen = frame.area();
    let a = areas((screen.width, screen.height));
    let hits = tab_bar::draw(frame, a.tabs, model);
    rule(frame, a.top_rule);
    rule(frame, a.bottom_rule);
    if model.selected() == 0 {
        home::draw(frame, a.body, model);
    } else {
        process::draw(frame, a.body, screen.height, model);
    }
    footer(frame, a.footer, model);
    overlay::draw(frame, a.body, a.footer, model);
    hits
}

fn rule(frame: &mut Frame<'_>, area: Rect) {
    let area = frame.buffer_mut().area.intersection(area);
    if area.area() > 0 {
        let line = "─".repeat(usize::from(area.width));
        frame.buffer_mut().set_string(area.x, area.y, line, dim());
    }
}

/// The keys at the left and the quit keys at the right. A status, or else a warning,
/// replaces the keys.
fn footer(frame: &mut Frame<'_>, area: Rect, model: &Model) {
    let right = line_of(vec![piece(FOOTER_RIGHT, dim())]);
    let right_w = u16::try_from(right.width()).unwrap_or(u16::MAX);
    let left_area = if area.width >= right_w.saturating_add(12) {
        put_right(frame.buffer_mut(), area, &right);
        Rect::new(
            area.x + GUTTER,
            area.y,
            area.width - right_w - 1 - GUTTER,
            area.height,
        )
    } else {
        Rect::new(
            area.x + GUTTER.min(area.width),
            area.y,
            area.width.saturating_sub(GUTTER),
            area.height,
        )
    };
    let left = if let Some(status) = model.status() {
        vec![plain(status)]
    } else if let Some(warning) = model.warning() {
        vec![piece(warning, Style::new().fg(Color::Yellow))]
    } else {
        vec![piece(keys(model), dim())]
    };
    put(frame.buffer_mut(), left_area, &[line_of(left)]);
}

/// The keys of the selected tab.
fn keys(model: &Model) -> &'static str {
    let index = model.selected();
    if index == 0 {
        return "←→ 0-9 tabs · u launch · ? help";
    }
    if model.pane().is_some_and(LogPane::selecting) {
        return "↑↓ extend · y copy · Esc cancel";
    }
    let gone = model.tabs().get(index).is_none_or(|t| t.gone);
    let Some(row) = model.tabs().row(index) else {
        return "←→ 0-9 tabs · ? help";
    };
    let running = matches!(
        row.instance.state,
        InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting
    );
    if gone || !running {
        "←→ 0-9 tabs · / search · ? help"
    } else if row.relation == Relation::ViewOnly {
        "←→ 0-9 tabs · j join · / search · ? help"
    } else {
        "←→ 0-9 tabs · r restart · / search · f follow · ? help"
    }
}
