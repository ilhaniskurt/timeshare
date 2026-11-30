use super::*;
use crate::view::ansi::Piece;
use crate::view::fixtures::*;
use ratatui::style::{Color, Style};
use timeshare_app::error::AppError;
use timeshare_app::testing::{TestResult, expect_err};
use timeshare_domain::ids::InstanceId;

fn id() -> InstanceId {
    InstanceId("app.web.00000000.0".into())
}

fn piece(text: &str) -> Piece {
    Piece {
        text: text.into(),
        style: Style::default(),
    }
}

fn texts(rows: &[Vec<Piece>]) -> Vec<String> {
    rows.iter()
        .map(|r| r.iter().map(|p| p.text.as_str()).collect())
        .collect()
}

/// A pane of `width` x `height` that has loaded `log` in follow mode.
fn loaded(log: &FakeLog, width: u16, height: u16) -> TestResult<LogPane> {
    let mut pane = LogPane::new(id());
    pane.set_size(width, height);
    let request = pane.want_page(true).ok_or("no first request")?;
    pane.apply_page(log.serve(&request));
    Ok(pane)
}

fn want(pane: &mut LogPane, refresh: bool) -> TestResult<PageRequest> {
    Ok(pane.want_page(refresh).ok_or("no request")?)
}

#[test]
fn wrap_cuts_at_the_width() {
    assert_eq!(wrap_rows(&[piece("0123456789")], 10), 1);
    assert_eq!(wrap_rows(&[piece("01234567890")], 10), 2);
    assert_eq!(texts(&wrap(&[piece("abcdef")], 4)), ["abcd", "ef"]);
}

#[test]
fn an_empty_line_is_one_row() {
    assert_eq!(wrap_rows(&[], 10), 1);
    assert_eq!(texts(&wrap(&[], 10)), [""]);
}

#[test]
fn a_wide_char_moves_to_the_next_row_whole() {
    assert_eq!(texts(&wrap(&[piece("a世世")], 3)), ["a世", "世"]);
    assert_eq!(
        texts(&wrap(&[piece("世")], 1)),
        ["世"],
        "it cannot fit, it still shows"
    );
}

#[test]
fn wrap_keeps_styles_across_rows() {
    let red = Style::default().fg(Color::Red);
    let pieces = [
        Piece {
            text: "ab".into(),
            style: Style::default(),
        },
        Piece {
            text: "cdef".into(),
            style: red,
        },
    ];
    let rows = wrap(&pieces, 3);
    assert_eq!(texts(&rows), ["abc", "def"]);
    assert_eq!(rows[0][1].style, red);
    assert_eq!(rows[1][0].style, red);
    assert_eq!(wrap_rows(&pieces, 3), 2);
}

#[test]
fn a_width_of_zero_counts_as_one() {
    assert_eq!(wrap_rows(&[piece("ab")], 0), 2);
}

#[test]
fn follow_asks_for_the_last_height_lines() -> TestResult {
    let mut pane = LogPane::new(id());
    pane.set_size(20, 5);
    let request = want(&mut pane, true)?;
    assert_eq!(request.from, Anchor::End);
    assert_eq!((request.before, request.after), (15, 0));
    assert!(request.refresh);
    assert_eq!(request.held, Held::default());
    Ok(())
}

#[test]
fn one_request_in_flight_and_the_newest_need_replaces_the_queued_one() -> TestResult {
    let log = FakeLog::numbered(30);
    let mut pane = LogPane::new(id());
    pane.set_size(20, 5);
    let first = want(&mut pane, false)?;
    assert!(pane.want_page(true).is_none());
    assert!(pane.want_page(false).is_none());
    let outcome = pane.apply_page(log.serve(&first));
    let next = outcome.next.ok_or("the queued need was not sent")?;
    assert!(
        next.refresh,
        "a refresh need is kept when a later one has none"
    );
    assert!(next.id > first.id);
    let outcome = pane.apply_page(log.serve(&next));
    assert!(outcome.next.is_none());
    Ok(())
}

#[test]
fn a_stale_result_is_ignored() -> TestResult {
    let log = FakeLog::numbered(30);
    let mut pane = LogPane::new(id());
    pane.set_size(20, 5);
    let request = want(&mut pane, true)?;
    let mut stale = log.serve(&request);
    stale.id += 7;
    let outcome = pane.apply_page(stale);
    assert_eq!(pane.lines(), []);
    assert!(outcome.next.is_none());
    assert!(
        pane.want_page(true).is_none(),
        "the real request is still in flight"
    );
    pane.apply_page(log.serve(&request));
    assert_ne!(pane.lines(), []);
    Ok(())
}

#[test]
fn follow_shows_the_last_rows_and_cuts_a_wrapped_line_at_the_top() -> TestResult {
    let mut log = FakeLog::numbered(3);
    log.push("0123456789abcdefghijklmn");
    let pane = loaded(&log, 8, 3)?;
    assert!(pane.follow());
    assert_eq!(screen(&pane, 8, 3), ["01234567", "89abcdef", "ghijklmn"]);
    let pane = loaded(&log, 8, 2)?;
    assert_eq!(screen(&pane, 8, 2), ["89abcdef", "ghijklmn"]);
    let pane = loaded(&log, 8, 5)?;
    assert_eq!(
        screen(&pane, 8, 5),
        ["line 1", "line 2", "01234567", "89abcdef", "ghijklmn"]
    );
    Ok(())
}

#[test]
fn follow_moves_with_new_output() -> TestResult {
    let mut log = FakeLog::numbered(10);
    let mut pane = loaded(&log, 20, 3)?;
    assert_eq!(screen(&pane, 20, 3), ["line 7", "line 8", "line 9"]);
    log.push("line 10");
    let request = want(&mut pane, true)?;
    pane.apply_page(log.serve(&request));
    assert_eq!(screen(&pane, 20, 3), ["line 8", "line 9", "line 10"]);
    Ok(())
}

#[test]
fn scroll_up_freezes_the_view_by_rows() -> TestResult {
    let mut log = FakeLog::numbered(10);
    log.push("0123456789abcdef");
    let mut pane = loaded(&log, 8, 3)?;
    assert_eq!(screen(&pane, 8, 3), ["line 9", "01234567", "89abcdef"]);
    pane.scroll(-1);
    assert!(!pane.follow());
    assert_eq!(screen(&pane, 8, 3), ["line 8", "line 9", "01234567"]);
    log.push("later");
    let request = want(&mut pane, true)?;
    assert_eq!(request.from, Anchor::Top);
    assert!(request.held.top.is_some());
    pane.apply_page(log.serve(&request));
    assert_eq!(
        screen(&pane, 8, 3),
        ["line 8", "line 9", "01234567"],
        "new output does not move a view that is not following"
    );
    pane.scroll(2);
    assert_eq!(screen(&pane, 8, 3), ["01234567", "89abcdef", "later"]);
    Ok(())
}

#[test]
fn a_row_scroll_can_stop_inside_a_wrapped_line() -> TestResult {
    let mut log = FakeLog::numbered(2);
    log.push("0123456789abcdefghijklmn");
    log.push("end");
    let mut pane = loaded(&log, 8, 2)?;
    assert_eq!(screen(&pane, 8, 2), ["ghijklmn", "end"]);
    pane.scroll(-1);
    assert_eq!(screen(&pane, 8, 2), ["89abcdef", "ghijklmn"]);
    pane.scroll(1);
    assert_eq!(screen(&pane, 8, 2), ["ghijklmn", "end"]);
    Ok(())
}

#[test]
fn scrolling_stops_at_the_start_and_at_the_end_of_the_log() -> TestResult {
    let log = FakeLog::numbered(8);
    let mut pane = loaded(&log, 20, 3)?;
    pane.scroll(-100);
    assert_eq!(screen(&pane, 20, 3), ["line 0", "line 1", "line 2"]);
    pane.scroll(1000);
    assert_eq!(screen(&pane, 20, 3), ["line 5", "line 6", "line 7"]);
    assert!(!pane.follow(), "scrolling down does not start follow");
    Ok(())
}

#[test]
fn scrolling_up_asks_for_a_window_around_the_new_top() -> TestResult {
    let log = FakeLog::numbered(200);
    let mut pane = loaded(&log, 20, 10)?;
    pane.scroll(-15);
    let request = want(&mut pane, false)?;
    assert_eq!(request.from, Anchor::Top);
    assert_eq!((request.before, request.after), (20, 30));
    assert!(!request.refresh);
    let top = log.pos(175);
    assert_eq!(request.held.top, Some(top));
    pane.apply_page(log.serve(&request));
    assert_eq!(pane.lines().first().map(|l| l.line.pos), Some(log.pos(155)));
    assert_eq!(pane.lines().last().map(|l| l.line.pos), Some(log.pos(199)));
    assert_eq!(screen(&pane, 20, 3), ["line 175", "line 176", "line 177"]);
    Ok(())
}

#[test]
fn to_start_jumps_to_position_zero_and_set_follow_returns_to_the_end() -> TestResult {
    let log = FakeLog::numbered(100);
    let mut pane = loaded(&log, 20, 3)?;
    pane.to_start();
    let request = want(&mut pane, false)?;
    assert_eq!(request.held.top, Some(LogPos(0)));
    pane.apply_page(log.serve(&request));
    assert_eq!(screen(&pane, 20, 3), ["line 0", "line 1", "line 2"]);
    pane.set_follow(true);
    let request = want(&mut pane, false)?;
    assert_eq!(request.from, Anchor::End);
    pane.apply_page(log.serve(&request));
    assert_eq!(screen(&pane, 20, 3), ["line 97", "line 98", "line 99"]);
    Ok(())
}

#[test]
fn a_rotation_moves_the_held_positions_and_ends_a_selection_it_cannot_follow() -> TestResult {
    let log = FakeLog::numbered(50);
    let mut pane = loaded(&log, 20, 4)?;
    pane.scroll(-2);
    let request = want(&mut pane, true)?;
    let old_top = request.held.top.ok_or("no top held")?;
    let mut rotated = log.serve(&request);
    let Ok(read) = &mut rotated.page else {
        return Err("no page".into());
    };
    read.rotated = true;
    read.held.top = Some(LogPos(old_top.0 - 100));
    let outcome = pane.apply_page(rotated);
    assert_eq!(pane.top_pos(), Some(LogPos(old_top.0 - 100)));
    assert!(outcome.rotated);
    Ok(())
}

#[test]
fn a_failed_read_is_a_status_and_frees_the_slot() -> TestResult {
    let mut pane = LogPane::new(id());
    let request = want(&mut pane, true)?;
    let outcome = pane.apply_page(PageResult {
        id: request.id,
        page: Err(AppError::Internal("disk gone".into())),
    });
    let status = outcome.status.ok_or("no status")?;
    assert!(status.contains("disk gone"), "{status}");
    assert!(pane.want_page(true).is_some());
    Ok(())
}

#[test]
fn the_first_search_includes_the_top_line_and_n_goes_on_from_the_match() -> TestResult {
    let log = FakeLog::numbered(30);
    let mut pane = loaded(&log, 20, 4)?;
    pane.scroll(-4);
    let first = pane.start_search("LINE 2", Dir::Forward);
    assert_eq!(first.needle, "LINE 2");
    assert_eq!(first.from, log.pos(22));
    assert!(first.inclusive);
    assert_eq!(first.dir, Dir::Forward);
    let outcome = pane.apply_found(log.search(&first));
    assert_eq!(pane.matched(), Some(log.pos(22)));
    assert!(outcome.request.is_none());
    assert!(!pane.follow());
    assert_eq!(pane.top_pos(), Some(log.pos(22)));
    let next = pane.repeat_search(Dir::Forward).ok_or("no repeat")?;
    assert_eq!((next.from, next.inclusive), (log.pos(22), false));
    let back = pane.repeat_search(Dir::Back).ok_or("no repeat")?;
    assert_eq!(
        (back.from, back.inclusive, back.dir),
        (log.pos(22), false, Dir::Back)
    );
    Ok(())
}

#[test]
fn a_search_that_finds_nothing_after_the_top_wraps_once_then_gives_up() -> TestResult {
    let log = FakeLog::numbered(30);
    let mut pane = loaded(&log, 20, 4)?;
    let first = pane.start_search("line 1", Dir::Forward);
    let outcome = pane.apply_found(log.search(&first));
    let wrapped = outcome.request.ok_or("no wrap")?;
    assert_eq!((wrapped.from, wrapped.inclusive), (LogPos(0), true));
    assert!(wrapped.id > first.id);
    let outcome = pane.apply_found(log.search(&wrapped));
    assert!(
        outcome
            .status
            .ok_or("no status")?
            .contains("search wrapped")
    );
    assert_eq!(pane.matched(), Some(log.pos(1)));

    let none = pane.start_search("zzz", Dir::Forward);
    let outcome = pane.apply_found(log.search(&none));
    let wrapped = outcome.request.ok_or("no wrap")?;
    let outcome = pane.apply_found(log.search(&wrapped));
    assert!(outcome.request.is_none());
    assert_eq!(outcome.status.as_deref(), Some("not found: zzz"));
    Ok(())
}

#[test]
fn a_backward_search_wraps_from_the_end() -> TestResult {
    let log = FakeLog::numbered(30);
    let mut pane = loaded(&log, 20, 4)?;
    pane.scroll(-100);
    let first = pane.start_search("line 29", Dir::Back);
    assert!(!first.inclusive);
    let outcome = pane.apply_found(log.search(&first));
    let wrapped = outcome.request.ok_or("no wrap")?;
    assert_eq!((wrapped.from, wrapped.dir), (log.end(), Dir::Back));
    Ok(())
}

#[test]
fn a_second_search_replaces_the_first_and_a_stale_answer_is_ignored() -> TestResult {
    let log = FakeLog::numbered(30);
    let mut pane = loaded(&log, 20, 4)?;
    let first = pane.start_search("line 28", Dir::Forward);
    let second = pane.start_search("line 27", Dir::Forward);
    let outcome = pane.apply_found(log.search(&first));
    assert!(outcome.request.is_none() && outcome.status.is_none());
    assert_eq!(pane.matched(), None);
    pane.apply_found(log.search(&second));
    assert_eq!(pane.matched(), Some(log.pos(27)));
    Ok(())
}

#[test]
fn a_failed_search_is_a_status() -> TestResult {
    let log = FakeLog::numbered(3);
    let mut pane = loaded(&log, 20, 4)?;
    let request = pane.start_search("x", Dir::Forward);
    let outcome = pane.apply_found(SearchResult {
        id: request.id,
        instance: id(),
        found: Err(AppError::Internal("boom".into())),
    });
    assert!(outcome.status.ok_or("no status")?.contains("boom"));
    Ok(())
}

#[test]
fn repeat_without_a_needle_gives_nothing() {
    let mut pane = LogPane::new(id());
    assert!(pane.repeat_search(Dir::Forward).is_none());
}

#[test]
fn selection_collects_lines_in_log_order_and_copies_plain_text() -> TestResult {
    let mut log = FakeLog::numbered(3);
    log.lines.push("\x1b[31mred\x1b[0m text".into());
    let mut pane = loaded(&log, 20, 10)?;
    pane.scroll(-100);
    assert!(pane.begin_selection());
    assert!(pane.selecting());
    assert!(!pane.follow());
    for _ in 0..3 {
        pane.extend_selection(true);
    }
    assert_eq!(pane.selection(), Some((log.pos(0), log.pos(3))));
    let (text, count) = pane.copy_text().ok_or("nothing to copy")?;
    assert_eq!(
        (text.as_str(), count),
        ("line 0\nline 1\nline 2\nred text", 4)
    );
    pane.extend_selection(false);
    let (text, _) = pane.copy_text().ok_or("nothing to copy")?;
    assert_eq!(text, "line 0\nline 1\nline 2");
    pane.end_selection();
    assert!(!pane.selecting());
    assert!(pane.copy_text().is_none());
    Ok(())
}

#[test]
fn selection_upwards_is_still_in_log_order() -> TestResult {
    let log = FakeLog::numbered(10);
    let mut pane = loaded(&log, 20, 10)?;
    assert!(pane.begin_selection());
    pane.extend_selection(true);
    let (text, _) = pane.copy_text().ok_or("nothing")?;
    assert_eq!(text, "line 0\nline 1");
    let mut pane = loaded(&log, 20, 3)?;
    pane.to_start();
    let request = want(&mut pane, false)?;
    pane.apply_page(log.serve(&request));
    pane.scroll(2);
    assert!(pane.begin_selection());
    pane.extend_selection(false);
    let (text, _) = pane.copy_text().ok_or("nothing")?;
    assert_eq!(text, "line 1\nline 2");
    Ok(())
}

#[test]
fn selection_is_capped_and_says_so() -> TestResult {
    let log = FakeLog::numbered(MAX_COPY + 100);
    let mut pane = LogPane::new(id());
    pane.set_size(20, 10);
    let mut request = want(&mut pane, true)?;
    request.before = MAX_COPY + 100;
    pane.apply_page(log.serve(&request));
    pane.scroll(-1_000_000);
    assert!(pane.begin_selection());
    let mut last = None;
    for _ in 0..MAX_COPY + 10 {
        last = pane.extend_selection(true).or(last);
    }
    let (_, count) = pane.copy_text().ok_or("nothing")?;
    assert_eq!(count, MAX_COPY);
    assert!(last.ok_or("no status")?.contains("5000"));
    Ok(())
}

#[test]
fn selection_needs_a_loaded_line_to_start() -> TestResult {
    let mut pane = LogPane::new(id());
    assert!(!pane.begin_selection());
    let _ = expect_err(pane.copy_text().ok_or("none"))?;
    Ok(())
}
