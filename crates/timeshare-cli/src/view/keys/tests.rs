use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn plain(c: char) -> KeyEvent {
    key(KeyCode::Char(c), KeyModifiers::NONE)
}

const MODES: [Mode; 5] = [
    Mode::Normal,
    Mode::Input,
    Mode::Confirm,
    Mode::Profiles,
    Mode::Help,
];

#[test]
fn digits_and_arrows_are_tab_keys_in_normal_mode() {
    assert_eq!(intent(plain('0'), Mode::Normal), Some(Intent::Tab(0)));
    assert_eq!(intent(plain('7'), Mode::Normal), Some(Intent::Tab(7)));
    assert_eq!(
        intent(key(KeyCode::Right, KeyModifiers::NONE), Mode::Normal),
        Some(Intent::NextTab)
    );
    assert_eq!(
        intent(key(KeyCode::Left, KeyModifiers::NONE), Mode::Normal),
        Some(Intent::PrevTab)
    );
    for mode in [Mode::Input, Mode::Confirm, Mode::Profiles, Mode::Help] {
        assert!(
            !matches!(intent(plain('3'), mode), Some(Intent::Tab(_))),
            "{mode:?}"
        );
    }
}

#[test]
fn the_table_of_spec_7_5_in_normal_mode() {
    let cases = [
        (plain('f'), Intent::Follow),
        (plain('/'), Intent::Search),
        (plain('n'), Intent::NextMatch),
        (
            key(KeyCode::Char('N'), KeyModifiers::SHIFT),
            Intent::PrevMatch,
        ),
        (plain('v'), Intent::Select),
        (plain('y'), Intent::Copy),
        (plain('r'), Intent::Restart),
        (plain('j'), Intent::Join),
        (plain('u'), Intent::Profiles),
        (plain('?'), Intent::Help),
        (key(KeyCode::Up, KeyModifiers::NONE), Intent::Up),
        (key(KeyCode::Down, KeyModifiers::NONE), Intent::Down),
        (key(KeyCode::PageUp, KeyModifiers::NONE), Intent::PageUp),
        (key(KeyCode::PageDown, KeyModifiers::NONE), Intent::PageDown),
        (key(KeyCode::Home, KeyModifiers::NONE), Intent::Top),
        (key(KeyCode::End, KeyModifiers::NONE), Intent::Bottom),
        (key(KeyCode::Esc, KeyModifiers::NONE), Intent::Cancel),
        (key(KeyCode::Enter, KeyModifiers::NONE), Intent::Accept),
        (plain('q'), Intent::Quit),
        (key(KeyCode::Char('c'), KeyModifiers::CONTROL), Intent::Quit),
        (
            key(KeyCode::Char('Q'), KeyModifiers::SHIFT),
            Intent::LeaveAndQuit,
        ),
        (
            key(KeyCode::Char('q'), KeyModifiers::CONTROL),
            Intent::LeaveAndQuit,
        ),
    ];
    for (event, want) in cases {
        assert_eq!(intent(event, Mode::Normal), Some(want), "{event:?}");
    }
}

#[test]
fn quit_keys_act_in_every_mode_but_q_types_in_input() {
    for mode in MODES {
        assert_eq!(
            intent(key(KeyCode::Char('c'), KeyModifiers::CONTROL), mode),
            Some(Intent::Quit),
            "{mode:?}"
        );
        assert_eq!(
            intent(key(KeyCode::Char('q'), KeyModifiers::CONTROL), mode),
            Some(Intent::LeaveAndQuit),
            "{mode:?}"
        );
        if mode != Mode::Input {
            assert_eq!(intent(plain('q'), mode), Some(Intent::Quit), "{mode:?}");
            assert_eq!(
                intent(key(KeyCode::Char('Q'), KeyModifiers::SHIFT), mode),
                Some(Intent::LeaveAndQuit),
                "{mode:?}"
            );
        }
    }
    assert_eq!(intent(plain('q'), Mode::Input), Some(Intent::Char('q')));
    assert_eq!(
        intent(key(KeyCode::Char('Q'), KeyModifiers::SHIFT), Mode::Input),
        Some(Intent::Char('Q'))
    );
}

#[test]
fn x_keys_leave_stop_and_quit() {
    for mode in MODES {
        assert_eq!(
            intent(key(KeyCode::Char('x'), KeyModifiers::CONTROL), mode),
            Some(Intent::LeaveStopAndQuit),
            "{mode:?}"
        );
        let shift_x = intent(key(KeyCode::Char('X'), KeyModifiers::SHIFT), mode);
        if mode == Mode::Input {
            assert_eq!(shift_x, Some(Intent::Char('X')));
        } else {
            assert_eq!(shift_x, Some(Intent::LeaveStopAndQuit), "{mode:?}");
        }
    }
    assert_eq!(intent(plain('x'), Mode::Normal), None);
}

#[test]
fn text_input_keys() {
    assert_eq!(intent(plain('x'), Mode::Input), Some(Intent::Char('x')));
    assert_eq!(
        intent(key(KeyCode::Backspace, KeyModifiers::NONE), Mode::Input),
        Some(Intent::Backspace)
    );
    assert_eq!(
        intent(key(KeyCode::Enter, KeyModifiers::NONE), Mode::Input),
        Some(Intent::Accept)
    );
    assert_eq!(
        intent(key(KeyCode::Esc, KeyModifiers::NONE), Mode::Input),
        Some(Intent::Cancel)
    );
    assert_eq!(
        intent(key(KeyCode::Char('a'), KeyModifiers::CONTROL), Mode::Input),
        None,
        "a control key does not type"
    );
}

#[test]
fn confirm_and_profile_keys() {
    assert_eq!(intent(plain('y'), Mode::Confirm), Some(Intent::Yes));
    assert_eq!(
        intent(key(KeyCode::Esc, KeyModifiers::NONE), Mode::Confirm),
        Some(Intent::Cancel)
    );
    assert_eq!(intent(plain('x'), Mode::Confirm), None);
    assert_eq!(intent(plain('y'), Mode::Profiles), None);
    assert_eq!(
        intent(key(KeyCode::Down, KeyModifiers::NONE), Mode::Profiles),
        Some(Intent::Down)
    );
    assert_eq!(
        intent(key(KeyCode::Enter, KeyModifiers::NONE), Mode::Profiles),
        Some(Intent::Accept)
    );
    assert_eq!(intent(plain('?'), Mode::Help), Some(Intent::Cancel));
    assert_eq!(
        intent(key(KeyCode::Esc, KeyModifiers::NONE), Mode::Help),
        Some(Intent::Cancel)
    );
}

#[test]
fn a_key_release_and_an_alt_key_do_nothing() {
    let release = KeyEvent {
        kind: KeyEventKind::Release,
        ..plain('f')
    };
    assert_eq!(intent(release, Mode::Normal), None);
    let alt = key(KeyCode::Char('f'), KeyModifiers::ALT);
    assert_eq!(intent(alt, Mode::Normal), None);
    let repeat = KeyEvent {
        kind: KeyEventKind::Repeat,
        state: KeyEventState::NONE,
        ..key(KeyCode::Down, KeyModifiers::NONE)
    };
    assert_eq!(intent(repeat, Mode::Normal), Some(Intent::Down));
}

#[test]
fn the_help_table_names_every_key_of_the_spec() {
    let keys: Vec<&str> = HELP.iter().map(|r| r.keys).collect();
    for want in ["f", "/", "v", "r", "j", "u", "?", "q", "Ctrl+Q"] {
        assert!(
            keys.iter().any(|k| k.contains(want)),
            "no help row for {want}: {keys:?}"
        );
    }
}
