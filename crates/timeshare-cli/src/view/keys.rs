//! The key table of spec 7.5 in one place: a key and the mode of the viewer give an
//! intent, and the help screen is drawn from [`HELP`].

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// What the keys mean now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Normal,
    /// The search box is open: characters type.
    Input,
    /// The restart question is open.
    Confirm,
    /// The profile list of Home is open.
    Profiles,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Intent {
    /// `q` and Ctrl+C.
    Quit,
    /// `Q` and Ctrl+Q.
    LeaveAndQuit,
    /// `X` and Ctrl+X.
    LeaveStopAndQuit,
    Tab(usize),
    NextTab,
    PrevTab,
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
    Follow,
    Search,
    NextMatch,
    PrevMatch,
    Select,
    Copy,
    Restart,
    Join,
    Profiles,
    Help,
    /// Enter.
    Accept,
    /// Esc, and `?` in the help.
    Cancel,
    /// `y` in a question.
    Yes,
    Char(char),
    Backspace,
}

/// One row of the help screen.
pub(crate) struct HelpRow {
    pub(crate) keys: &'static str,
    pub(crate) action: &'static str,
}

const fn help(keys: &'static str, action: &'static str) -> HelpRow {
    HelpRow { keys, action }
}

/// The keys, in the order of spec 7.5.
pub(crate) const HELP: &[HelpRow] = &[
    help(
        "0-9  \u{2190}  \u{2192}",
        "Tabs (above 9 only the arrows or a click)",
    ),
    help("\u{2191} \u{2193} PgUp PgDn Home End, wheel", "Scroll"),
    help("f", "Follow the end of the log"),
    help(
        "/  n  N",
        "Search the whole history (case-insensitive); next; previous",
    ),
    help("v  y", "Select lines, then copy them (Esc ends)"),
    help(
        "r",
        "Restart (asks first when another session holds it; needs a claim)",
    ),
    help("j", "Join a view-only instance that runs"),
    help("u", "Home: profiles, Enter launches"),
    help("?", "This help"),
    help("q  Ctrl+C", "Quit; claims and processes stay"),
    help(
        "Q  Ctrl+Q",
        "Cancel launches, leave everything held in this project, quit",
    ),
    help(
        "X  Ctrl+X",
        "Leave everything, stop what you started and nobody holds, quit",
    ),
];

/// The intent of `key` in `mode`. Ctrl+C, Ctrl+Q and Ctrl+X act in every mode; a key release
/// and an Alt key do nothing.
pub(crate) fn intent(key: KeyEvent, mode: Mode) -> Option<Intent> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        let KeyCode::Char(c) = key.code else {
            return None;
        };
        return match c.to_ascii_lowercase() {
            'c' => Some(Intent::Quit),
            'q' => Some(Intent::LeaveAndQuit),
            'x' => Some(Intent::LeaveStopAndQuit),
            _ => None,
        };
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    match mode {
        Mode::Input => input(key.code),
        Mode::Confirm => confirm(key.code),
        Mode::Profiles => profiles(key.code),
        Mode::Help => help_keys(key.code),
        Mode::Normal => normal(key.code),
    }
}

/// `q`, `Q` and `X` quit in every mode that is not a text box.
fn quit_char(c: char) -> Option<Intent> {
    match c {
        'q' => Some(Intent::Quit),
        'Q' => Some(Intent::LeaveAndQuit),
        'X' => Some(Intent::LeaveStopAndQuit),
        _ => None,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a key that the mode does not use does nothing"
)]
fn input(code: KeyCode) -> Option<Intent> {
    match code {
        KeyCode::Char(c) => Some(Intent::Char(c)),
        KeyCode::Backspace => Some(Intent::Backspace),
        KeyCode::Enter => Some(Intent::Accept),
        KeyCode::Esc => Some(Intent::Cancel),
        _ => None,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a key that the mode does not use does nothing"
)]
fn confirm(code: KeyCode) -> Option<Intent> {
    match code {
        KeyCode::Char('y') => Some(Intent::Yes),
        KeyCode::Char(c) => quit_char(c),
        KeyCode::Esc => Some(Intent::Cancel),
        _ => None,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a key that the mode does not use does nothing"
)]
fn profiles(code: KeyCode) -> Option<Intent> {
    match code {
        KeyCode::Up => Some(Intent::Up),
        KeyCode::Down => Some(Intent::Down),
        KeyCode::Enter => Some(Intent::Accept),
        KeyCode::Esc => Some(Intent::Cancel),
        KeyCode::Char(c) => quit_char(c),
        _ => None,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a key that the mode does not use does nothing"
)]
fn help_keys(code: KeyCode) -> Option<Intent> {
    match code {
        KeyCode::Esc | KeyCode::Char('?') => Some(Intent::Cancel),
        KeyCode::Char(c) => quit_char(c),
        _ => None,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a key that the mode does not use does nothing"
)]
fn normal(code: KeyCode) -> Option<Intent> {
    match code {
        KeyCode::Char(c) => normal_char(c),
        KeyCode::Right => Some(Intent::NextTab),
        KeyCode::Left => Some(Intent::PrevTab),
        KeyCode::Up => Some(Intent::Up),
        KeyCode::Down => Some(Intent::Down),
        KeyCode::PageUp => Some(Intent::PageUp),
        KeyCode::PageDown => Some(Intent::PageDown),
        KeyCode::Home => Some(Intent::Top),
        KeyCode::End => Some(Intent::Bottom),
        KeyCode::Enter => Some(Intent::Accept),
        KeyCode::Esc => Some(Intent::Cancel),
        _ => None,
    }
}

fn normal_char(c: char) -> Option<Intent> {
    if let Some(digit) = c.to_digit(10) {
        return Some(Intent::Tab(usize::try_from(digit).ok()?));
    }
    match c {
        'f' => Some(Intent::Follow),
        '/' => Some(Intent::Search),
        'n' => Some(Intent::NextMatch),
        'N' => Some(Intent::PrevMatch),
        'v' => Some(Intent::Select),
        'y' => Some(Intent::Copy),
        'r' => Some(Intent::Restart),
        'j' => Some(Intent::Join),
        'u' => Some(Intent::Profiles),
        '?' => Some(Intent::Help),
        other => quit_char(other),
    }
}

#[cfg(test)]
mod tests;
