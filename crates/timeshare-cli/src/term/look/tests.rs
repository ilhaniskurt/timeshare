use super::*;

fn hints() -> Hints<'static> {
    Hints {
        json: false,
        term: Some("xterm-256color"),
        no_color: None,
    }
}

#[test]
fn a_terminal_for_a_person_is_rich_with_color() {
    let look = Look::decide(true, false, &hints(), || 100);
    assert_eq!(
        look,
        Look {
            rich: true,
            color: true,
            width: 100
        }
    );
}

#[test]
fn a_stream_that_is_not_a_terminal_is_plain() {
    assert_eq!(Look::decide(false, false, &hints(), || 100), Look::PLAIN);
}

#[test]
fn json_is_plain_on_a_terminal() {
    let h = Hints {
        json: true,
        ..hints()
    };
    assert_eq!(Look::decide(true, false, &h, || 100), Look::PLAIN);
}

#[test]
fn an_agent_is_plain_on_a_terminal() {
    assert_eq!(Look::decide(true, true, &hints(), || 100), Look::PLAIN);
}

#[test]
fn a_dumb_terminal_is_plain() {
    let h = Hints {
        term: Some("dumb"),
        ..hints()
    };
    assert_eq!(Look::decide(true, false, &h, || 100), Look::PLAIN);
}

#[test]
fn an_unset_term_is_not_dumb() {
    let h = Hints {
        term: None,
        ..hints()
    };
    assert!(Look::decide(true, false, &h, || 100).rich);
}

#[test]
fn no_color_keeps_the_layout_and_drops_the_color() {
    let h = Hints {
        no_color: Some("1"),
        ..hints()
    };
    let look = Look::decide(true, false, &h, || 100);
    assert!(look.rich);
    assert!(!look.color);
    assert_eq!(look.width, 100);
}

#[test]
fn an_empty_no_color_is_not_set() {
    let h = Hints {
        no_color: Some(""),
        ..hints()
    };
    assert!(Look::decide(true, false, &h, || 100).color);
}

#[test]
fn an_unknown_width_is_eighty() {
    assert_eq!(Look::decide(true, false, &hints(), || 0).width, 80);
    assert_eq!(Look::PLAIN.width, 80);
}

#[test]
fn the_agent_is_asked_only_when_a_stream_is_a_terminal_and_json_is_off() {
    let ask = |out, err, json| {
        let mut asked = 0;
        let h = Hints { json, ..hints() };
        let screen = Screen::from_parts(
            out,
            err,
            || {
                asked += 1;
                false
            },
            &h,
            |_| 90,
        );
        (asked, screen)
    };
    assert_eq!(ask(false, false, false).0, 0);
    assert_eq!(ask(true, true, true).0, 0);
    assert_eq!(ask(true, true, false).0, 1);
    assert_eq!(ask(false, true, false).0, 1);
}

#[test]
fn each_stream_has_its_own_look() {
    let h = hints();
    let screen = Screen::from_parts(false, true, || false, &h, |_| 90);
    assert_eq!(screen.out, Look::PLAIN);
    assert!(screen.err.rich);
    assert_eq!(screen.err.width, 90);
}

#[test]
fn an_agent_makes_both_streams_plain() {
    let h = hints();
    let screen = Screen::from_parts(true, true, || true, &h, |_| 90);
    assert_eq!(screen.out, Look::PLAIN);
    assert_eq!(screen.err, Look::PLAIN);
}

#[test]
fn the_size_is_asked_only_for_a_rich_stream() {
    let asked = std::cell::RefCell::new(Vec::new());
    let h = hints();
    let ask = |stream| {
        asked.borrow_mut().push(stream);
        90
    };
    let screen = Screen::from_parts(false, true, || false, &h, ask);
    assert_eq!(*asked.borrow(), [Stream::Err]);
    assert_eq!(screen.out, Look::PLAIN);
    asked.borrow_mut().clear();
    let json = Hints {
        json: true,
        ..hints()
    };
    Screen::from_parts(
        true,
        true,
        || false,
        &json,
        |stream| {
            asked.borrow_mut().push(stream);
            90
        },
    );
    Screen::from_parts(
        false,
        false,
        || false,
        &h,
        |stream| {
            asked.borrow_mut().push(stream);
            90
        },
    );
    assert!(asked.borrow().is_empty());
}

#[test]
fn a_descriptor_that_is_no_terminal_has_no_size() -> Result<(), std::io::Error> {
    let file = std::fs::File::open("/dev/null")?;
    assert_eq!(window_size(&file), None);
    Ok(())
}

#[test]
fn a_pty_says_its_size() -> Result<(), nix::Error> {
    let size = winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = nix::pty::openpty(Some(&size), None)?;
    assert_eq!(window_size(&pty.slave), Some((100, 30)));
    Ok(())
}
