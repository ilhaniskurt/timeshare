use super::*;
use proptest::prelude::*;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use timeshare_app::deps::Deps;
use timeshare_app::ports::logs::{LogPart, LogSink};
use timeshare_app::ports::store::StoreError;
use timeshare_app::testing::{TestResult, World, expect_err};
use timeshare_domain::ids::InstanceId;
use timeshare_domain::time::Timestamp;
use timeshare_infra::FileLogSink;

fn id() -> InstanceId {
    InstanceId("app.web.00000000.0".into())
}

/// A log with `rotated` as the rotated copy and `current` as the log.
fn fixture(rotated: &str, current: &str) -> TestResult<(World, LogHistory)> {
    let world = World::new();
    if !rotated.is_empty() {
        world.logs().append_partial(&id(), rotated);
        world.logs().rotate(&id());
    }
    world.logs().append_partial(&id(), current);
    let history = LogHistory::open(&world.deps(), &id())?;
    Ok((world, history))
}

fn all(history: &LogHistory) -> TestResult<Vec<HistoryLine>> {
    Ok(history.lines_from(history.start(), usize::MAX)?)
}

fn texts(lines: &[HistoryLine]) -> Vec<String> {
    lines
        .iter()
        .map(|l| String::from_utf8_lossy(&l.bytes).into_owned())
        .collect()
}

fn none() -> Vec<String> {
    Vec::new()
}

#[test]
fn lines_span_the_rotated_and_the_current_file() -> TestResult {
    let (_world, history) = fixture("one\ntwo\n", "three\nfour\n")?;
    let lines = all(&history)?;
    assert_eq!(texts(&lines), ["one", "two", "three", "four"]);
    let positions: Vec<u64> = lines.iter().map(|l| l.pos.0).collect();
    assert_eq!(positions, [0, 4, 8, 14]);
    assert_eq!(history.end(), LogPos(19));
    assert_eq!(texts(&history.lines_from(LogPos(8), 1)?), ["three"]);
    assert_eq!(texts(&history.lines_before(LogPos(8), 2)?), ["one", "two"]);
    assert_eq!(texts(&history.lines_before(LogPos(8), 1)?), ["two"]);
    assert_eq!(texts(&history.lines_before(history.end(), 9)?).len(), 4);
    Ok(())
}

#[test]
fn a_line_can_span_the_rotation() -> TestResult {
    let (_world, history) = fixture("one\ntw", "o\nthree")?;
    assert_eq!(texts(&all(&history)?), ["one", "two", "three"]);
    assert_eq!(
        texts(&history.lines_before(history.end(), 2)?),
        ["two", "three"]
    );
    Ok(())
}

#[test]
fn the_ends_of_the_history_are_empty() -> TestResult {
    let (_world, history) = fixture("a\n", "b\n")?;
    assert_eq!(texts(&history.lines_before(history.start(), 5)?), none());
    assert_eq!(texts(&history.lines_from(history.end(), 5)?), none());
    assert_eq!(texts(&history.lines_from(history.start(), 0)?), none());
    assert_eq!(texts(&history.lines_before(history.end(), 0)?), none());
    let (_world, empty) = fixture("", "")?;
    assert_eq!((empty.start(), empty.end()), (LogPos(0), LogPos(0)));
    assert_eq!(texts(&all(&empty)?), none());
    assert_eq!(texts(&empty.lines_before(empty.end(), 3)?), none());
    Ok(())
}

#[test]
fn carriage_return_ends_a_line() -> TestResult {
    let (_world, history) = fixture("", "a\rb\r\nc\r\r\nd\n\ne")?;
    assert_eq!(texts(&all(&history)?), ["a", "b", "c", "", "d", "", "e"]);
    let back = history.lines_before(history.end(), 100)?;
    assert_eq!(texts(&back), ["a", "b", "c", "", "d", "", "e"]);
    Ok(())
}

#[test]
fn a_line_of_escape_codes_still_is_a_line() -> TestResult {
    let (_world, history) = fixture("", "\x1b[2J\nx\n")?;
    assert_eq!(texts(&all(&history)?), ["\x1b[2J", "x"]);
    Ok(())
}

#[test]
fn a_carriage_return_at_the_end_does_not_make_an_extra_line_later() -> TestResult {
    let (world, mut history) = fixture("", "a\r")?;
    assert_eq!(texts(&all(&history)?), ["a"]);
    let held = history.end();
    assert_eq!(held, LogPos(2));
    world.logs().append_partial(&id(), "\nb");
    assert_eq!(history.refresh()?, Change::Grew);
    let lines = all(&history)?;
    assert_eq!(texts(&lines), ["a", "b"]);
    assert_eq!(lines[1].pos, LogPos(3));
    // The position held before the newline arrived still works.
    assert_eq!(texts(&history.lines_from(held, 5)?), ["b"]);
    assert_eq!(texts(&history.lines_before(held, 5)?), ["a"]);
    assert_eq!(texts(&history.lines_before(LogPos(3), 5)?), ["a"]);
    Ok(())
}

#[test]
fn partial_last_line_is_returned() -> TestResult {
    let (world, mut history) = fixture("", "one\ntw")?;
    let lines = all(&history)?;
    assert_eq!(texts(&lines), ["one", "tw"]);
    assert_eq!(lines[1].pos, LogPos(4));
    world.logs().append_partial(&id(), "o\nthree\n");
    assert_eq!(history.refresh()?, Change::Grew);
    let grown = all(&history)?;
    assert_eq!(texts(&grown), ["one", "two", "three"]);
    assert_eq!(grown[1].pos, LogPos(4));
    Ok(())
}

#[test]
fn the_snapshot_ends_where_the_refresh_ended() -> TestResult {
    let (world, history) = fixture("", "one\ntw")?;
    world.logs().append_partial(&id(), "o\nmore\n");
    assert_eq!(texts(&all(&history)?), ["one", "tw"]);
    Ok(())
}

#[test]
fn refresh_tells_same_grew_and_rotated() -> TestResult {
    let (world, mut history) = fixture("", "one\n")?;
    assert_eq!(history.refresh()?, Change::Same);
    world.logs().append(&id(), "two");
    assert_eq!(history.refresh()?, Change::Grew);
    world.logs().rotate(&id());
    assert_eq!(history.refresh()?, Change::Rotated);
    assert_eq!(history.refresh()?, Change::Same);
    Ok(())
}

#[test]
fn rotation_is_seen_when_the_log_grew_past_its_old_size() -> TestResult {
    let (world, mut history) = fixture("", "a\n")?;
    world.logs().rotate(&id());
    world.logs().append(&id(), "bbbbbbbbbbbb");
    // The rotated copy has another size, and the log did not shrink: this may be a copy
    // in progress. The second refresh sees the size of the copy at rest.
    assert_eq!(history.refresh()?, Change::Same);
    assert_eq!(history.refresh()?, Change::Rotated);
    assert_eq!(texts(&all(&history)?), ["a", "bbbbbbbbbbbb"]);
    Ok(())
}

#[test]
fn rotation_while_scrolled_keeps_the_line() -> TestResult {
    let (world, mut history) = fixture("", "one\ntwo\nthree\n")?;
    let held = all(&history)?[1].pos;
    world.logs().rotate(&id());
    world.logs().append(&id(), "four");
    assert_eq!(history.refresh()?, Change::Rotated);
    let moved = history.rebase(held);
    assert_eq!(texts(&history.lines_from(moved, 2)?), ["two", "three"]);
    assert_eq!(
        texts(&history.lines_from(history.rebase(LogPos(0)), 1)?),
        ["one"]
    );

    // With a rotated part before the rotation, the line moves by its length.
    let (world, mut history) = fixture("r1\nr2\n", "a\nb\n")?;
    let held = all(&history)?[3].pos;
    world.logs().rotate(&id());
    assert_eq!(history.refresh()?, Change::Rotated);
    assert_eq!(history.rebase(held), LogPos(2));
    assert_eq!(texts(&history.lines_from(history.rebase(held), 1)?), ["b"]);
    Ok(())
}

#[test]
fn rotation_is_seen_when_only_the_current_file_shrank() -> TestResult {
    // The rotated copy has the same size before and after.
    let (world, mut history) = fixture("ab\n", "cd\n")?;
    world.logs().rotate(&id());
    assert_eq!(history.refresh()?, Change::Rotated);
    assert_eq!(history.rebase(LogPos(3)), history.start());
    assert_eq!(texts(&all(&history)?), ["cd"]);
    Ok(())
}

#[test]
fn second_rotation_moves_to_the_start() -> TestResult {
    let (world, mut history) = fixture("r1\n", "a\nb\n")?;
    let held = all(&history)?[1].pos;
    world.logs().rotate(&id());
    assert_eq!(history.refresh()?, Change::Rotated);
    let first = history.rebase(held);
    assert_eq!(texts(&history.lines_from(first, 1)?), ["a"]);
    // A position in the part that the rotation deletes goes to the start.
    assert_eq!(history.rebase(LogPos(0)), history.start());

    world.logs().append(&id(), "c");
    world.logs().rotate(&id());
    // The log was empty before and is empty now: only the rotated copy tells.
    assert_eq!(history.refresh()?, Change::Same);
    assert_eq!(history.refresh()?, Change::Rotated);
    let second = history.rebase(first);
    assert_eq!(second, history.start());
    assert_eq!(texts(&history.lines_from(second, 1)?), ["c"]);
    Ok(())
}

#[test]
fn two_rotations_in_a_row_each_move_by_their_own_rotated_copy() -> TestResult {
    let (world, mut history) = fixture("r1\n", "a\nb\n")?;
    world.logs().rotate(&id());
    assert_eq!(history.refresh()?, Change::Rotated);
    world.logs().append_partial(&id(), "c\nd\n");
    assert_eq!(history.refresh()?, Change::Grew);
    let held = history.lines_before(history.end(), 1)?[0].pos;
    assert_eq!(held, LogPos(6));

    world.logs().rotate(&id());
    assert_eq!(history.refresh()?, Change::Rotated);
    assert_eq!(history.rebase(held), LogPos(2));
    assert_eq!(texts(&history.lines_from(history.rebase(held), 1)?), ["d"]);
    Ok(())
}

#[test]
fn a_copy_that_went_away_does_not_count_as_standing_still() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (log, rotated) = real_files(dir.path())?;
    let text = numbered(0..40);
    let older = numbered(0..3);
    fs::write(&log, &text)?;
    fs::write(&rotated, &older)?;
    let mut history = real_history(dir.path())?;

    fs::write(&rotated, &text)?;
    assert_eq!(history.refresh()?, Change::Same);
    fs::write(&rotated, &older)?;
    assert_eq!(history.refresh()?, Change::Same);
    // The same size as the first time is a new sighting, not a second one.
    fs::write(&rotated, &text)?;
    assert_eq!(history.refresh()?, Change::Same);
    fs::File::options().write(true).open(&log)?.set_len(0)?;
    assert_eq!(history.refresh()?, Change::Rotated);
    assert_eq!(history.refresh()?, Change::Same);
    Ok(())
}

#[test]
fn one_giant_line_is_cut_into_pieces() -> TestResult {
    const SIZE: usize = 5 * 1024 * 1024;
    for unit in ["x", "\u{e9}"] {
        let (_world, history) = fixture("", &unit.repeat(SIZE / unit.len()))?;
        let lines = all(&history)?;
        assert!(lines.iter().all(|l| l.bytes.len() <= MAX_LINE));
        assert!(lines.iter().all(|l| std::str::from_utf8(&l.bytes).is_ok()));
        assert_eq!(lines.iter().map(|l| l.bytes.len()).sum::<usize>(), SIZE);
        assert!(
            lines
                .windows(2)
                .all(|w| w[0].pos.0 + w[0].bytes.len() as u64 == w[1].pos.0)
        );
        let tail = history.lines_before(history.end(), 5)?;
        assert_eq!(tail, lines[lines.len() - 5..]);
        let middle = &lines[100..105];
        assert_eq!(history.lines_from(middle[0].pos, 5)?, middle);
        assert_eq!(history.lines_before(middle[4].pos, 4)?, middle[..4]);
    }
    Ok(())
}

fn search_log() -> TestResult<(World, LogHistory)> {
    fixture(
        "",
        "alpha\n\x1b[31mBe\x1b[0mTa\nGAMMA \u{c9}t\u{e9}\nbeta again\n",
    )
}

#[test]
fn search_is_case_insensitive_and_ignores_colors() -> TestResult {
    let (_world, history) = search_log()?;
    let lines = all(&history)?;
    let (second, third, fourth) = (lines[1].pos, lines[2].pos, lines[3].pos);
    assert_eq!(
        history.search("beta", history.start(), Dir::Forward)?,
        Some(second)
    );
    assert_eq!(history.search("BETA", second, Dir::Forward)?, Some(fourth));
    assert_eq!(history.search("beta", fourth, Dir::Forward)?, None);
    assert_eq!(
        history.search("beta", history.end(), Dir::Back)?,
        Some(fourth)
    );
    assert_eq!(history.search("beta", fourth, Dir::Back)?, Some(second));
    assert_eq!(history.search("beta", second, Dir::Back)?, None);
    assert_eq!(
        history.search("\u{e9}T\u{c9}", history.start(), Dir::Forward)?,
        Some(third)
    );
    assert_eq!(
        history.search("gamma", history.start(), Dir::Forward)?,
        Some(third)
    );
    assert_eq!(history.search("", history.start(), Dir::Forward)?, None);
    assert_eq!(
        history.search("nowhere", history.start(), Dir::Forward)?,
        None
    );
    // The match is in the text, not in the escape codes.
    assert_eq!(history.search("31m", history.start(), Dir::Forward)?, None);
    Ok(())
}

#[test]
fn search_finds_a_match_across_a_chunk_edge() -> TestResult {
    // 655 lines of 100 bytes, then a line that starts 36 bytes before the 64 KiB edge.
    let filler = format!("{}\n", "x".repeat(99)).repeat(655);
    let line = format!("{}needle\n", "y".repeat(33));
    let (_world, history) = fixture("", &format!("{filler}{line}tail\n"))?;
    let pos = LogPos(65_500);
    assert_eq!(
        history.search("needle", history.start(), Dir::Forward)?,
        Some(pos)
    );
    assert_eq!(
        history.search("needle", history.end(), Dir::Back)?,
        Some(pos)
    );
    assert_eq!(
        history.search("yneedle", LogPos(1), Dir::Forward)?,
        Some(pos)
    );

    // A backward scan reads windows from the end: here the first one starts inside "needle".
    let more = format!(
        "{}{}\n",
        format!("{}\n", "z".repeat(99)).repeat(655),
        "k".repeat(30)
    );
    let (_world, history) = fixture("", &format!("{filler}{line}{more}"))?;
    assert_eq!(history.end(), LogPos(65_500 + 40 + 65_500 + 31));
    assert_eq!(
        history.search("needle", history.end(), Dir::Back)?,
        Some(pos)
    );
    assert_eq!(
        history.search("needle", history.start(), Dir::Forward)?,
        Some(pos)
    );
    let back = history.lines_before(history.end(), 700)?;
    assert_eq!(back.len(), 700);
    assert_eq!(back[43].pos, pos);
    assert_eq!(back[699].bytes, "k".repeat(30).into_bytes());
    Ok(())
}

#[test]
fn search_works_over_a_log_in_two_files() -> TestResult {
    let (_world, history) = fixture("one\nneedle\n", "two\nneedle too\n")?;
    let lines = all(&history)?;
    assert_eq!(
        history.search("needle", history.start(), Dir::Forward)?,
        Some(lines[1].pos)
    );
    assert_eq!(
        history.search("needle", lines[1].pos, Dir::Forward)?,
        Some(lines[3].pos)
    );
    assert_eq!(
        history.search("needle", lines[3].pos, Dir::Back)?,
        Some(lines[1].pos)
    );
    Ok(())
}

#[test]
fn search_over_a_large_log_on_disk() -> TestResult {
    const LINES: usize = 200_000;
    let dir = tempfile::tempdir()?;
    let sink = FileLogSink::new(dir.path().to_path_buf());
    let line = format!("{}\n", "x".repeat(79));
    let mut text = line.repeat(LINES);
    text.push_str("the NEEDLE line\n");
    text.push_str(&line);
    fs::create_dir_all(dir.path().join("logs"))?;
    fs::write(dir.path().join("logs/a.log"), &text)?;
    let mut deps = World::new().deps();
    deps.logs = Arc::new(sink);
    let history = LogHistory::open(&deps, &InstanceId("a".into()))?;
    let found = history.search("needle", history.start(), Dir::Forward)?;
    assert_eq!(found, Some(LogPos(80 * LINES as u64)));
    assert_eq!(history.search("needle", history.end(), Dir::Back)?, found);
    assert_eq!(
        history.search("absent", history.start(), Dir::Forward)?,
        None
    );
    assert_eq!(history.search("absent", history.end(), Dir::Back)?, None);
    Ok(())
}

#[test]
fn a_log_that_shrinks_after_a_refresh_is_an_error_not_a_panic() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut deps = World::new().deps();
    deps.logs = Arc::new(FileLogSink::new(dir.path().to_path_buf()));
    let path = dir.path().join("logs/a.log");
    fs::create_dir_all(dir.path().join("logs"))?;
    fs::write(&path, "line\n".repeat(1000))?;
    let history = LogHistory::open(&deps, &InstanceId("a".into()))?;
    fs::write(&path, "line\n")?;
    let _ = expect_err(history.lines_before(history.end(), 3))?;
    assert_eq!(history.lines_from(history.start(), 10)?.len(), 1);
    Ok(())
}

#[test]
fn the_history_can_move_to_a_worker_thread() -> TestResult {
    let (_world, history) = fixture("a\n", "b\n")?;
    let lines = std::thread::spawn(move || history.lines_from(LogPos(0), 9)).join();
    assert_eq!(lines.map_err(|_| "the worker panicked")??.len(), 2);
    Ok(())
}

/// The lines of `data` by the rule: `\n`, `\r\n` and `\r` end a line; no empty last line.
fn reference(data: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut cur = Vec::new();
    let mut bytes = data.iter().peekable();
    while let Some(b) = bytes.next() {
        match b {
            b'\n' => lines.push(std::mem::take(&mut cur)),
            b'\r' => {
                bytes.next_if_eq(&&b'\n');
                lines.push(std::mem::take(&mut cur));
            }
            b => cur.push(*b),
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Joins the pieces of one line again: a piece that ends where the next starts.
fn merged(lines: &[HistoryLine]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut prev_end = None;
    for line in lines {
        match (out.last_mut(), prev_end) {
            (Some(last), Some(end)) if end == line.pos.0 => last.extend_from_slice(&line.bytes),
            _ => out.push(line.bytes.clone()),
        }
        prev_end = Some(line.pos.0 + line.bytes.len() as u64);
    }
    out
}

fn log_text() -> impl Strategy<Value = String> {
    let length = prop_oneof![9 => 0usize..40, 1 => MAX_LINE - 6..MAX_LINE * 2 + 40];
    let line = (
        length,
        prop::sample::select(vec!["a", "\u{e9}", "\u{4e16}", "\u{1f600}"]),
        prop::sample::select(vec!["\n", "\r", "\r\n"]),
    )
        .prop_map(|(n, unit, end)| format!("{}{end}", unit.repeat(n)));
    (
        prop::collection::vec(line, 0..8),
        prop::option::of("[a-z\u{e9}]{0,30}"),
    )
        .prop_map(|(lines, last)| lines.concat() + &last.unwrap_or_default())
}

fn fail(e: impl std::fmt::Debug) -> TestCaseError {
    TestCaseError::fail(format!("{e:?}"))
}

/// `text` cut at a character, chosen by `split`.
fn halves(text: &str, split: usize) -> (&str, &str) {
    let at = split % (text.chars().count() + 1);
    let cut = text
        .char_indices()
        .map(|(i, _)| i)
        .nth(at)
        .unwrap_or(text.len());
    text.split_at(cut)
}

fn check_paging(history: &LogHistory, data: &[u8], step: usize) -> TestResult {
    let lines = all(history)?;
    assert_eq!(merged(&lines), reference(data));
    for line in &lines {
        assert!(line.bytes.len() <= MAX_LINE);
    }
    assert!(lines.windows(2).all(|w| w[0].pos < w[1].pos));

    let mut chain = Vec::new();
    let mut pos = history.end();
    while pos > history.start() {
        let page = history.lines_before(pos, step)?;
        assert!(!page.is_empty() && page.len() <= step);
        pos = page[0].pos;
        chain.splice(0..0, page);
    }
    assert_eq!(chain, lines);

    for (i, line) in lines.iter().enumerate() {
        let from: Range<usize> = i..(i + step).min(lines.len());
        assert_eq!(history.lines_from(line.pos, step)?, lines[from]);
        let before = history.lines_before(line.pos, step)?;
        assert_eq!(before, lines[i.saturating_sub(step)..i]);
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn paging_back_and_forth_gives_the_same_lines(text in log_text(), step in 1usize..6) {
        let (_world, history) = fixture("", &text).map_err(fail)?;
        check_paging(&history, text.as_bytes(), step).map_err(fail)?;
        let pieces = all(&history).map_err(fail)?;
        prop_assert!(pieces.iter().all(|p| std::str::from_utf8(&p.bytes).is_ok()));
    }

    #[test]
    fn the_same_text_in_two_files_gives_the_same_lines(
        text in log_text(),
        split in 0usize..2000,
    ) {
        let (rotated, current) = halves(&text, split);
        let (_world, history) = fixture(rotated, current).map_err(fail)?;
        check_paging(&history, text.as_bytes(), 3).map_err(fail)?;
    }

    #[test]
    fn a_growing_log_keeps_the_positions_of_its_lines(text in log_text(), split in 0usize..2000) {
        let (head, tail) = halves(&text, split);
        let (world, mut history) = fixture("", head).map_err(fail)?;
        let before = all(&history).map_err(fail)?;
        world.logs().append_partial(&id(), tail);
        history.refresh().map_err(fail)?;
        let after = all(&history).map_err(fail)?;
        prop_assert_eq!(merged(&after), reference(text.as_bytes()));
        prop_assert!(after.len() >= before.len());
        for (i, line) in before.iter().enumerate() {
            prop_assert_eq!(line.pos, after[i].pos);
            if i + 1 < before.len() {
                prop_assert_eq!(&line.bytes, &after[i].bytes);
            }
        }
    }
}

/// The real log files of one instance `a` in `dir`.
fn real_files(dir: &Path) -> TestResult<(PathBuf, PathBuf)> {
    let logs = dir.join("logs");
    fs::create_dir_all(&logs)?;
    Ok((logs.join("a.log"), logs.join("a.log.1")))
}

fn real_deps(dir: &Path) -> Deps {
    let mut deps = World::new().deps();
    deps.logs = Arc::new(FileLogSink::new(dir.to_path_buf()));
    deps
}

fn real_history(dir: &Path) -> TestResult<LogHistory> {
    Ok(LogHistory::open(&real_deps(dir), &InstanceId("a".into()))?)
}

fn numbered(lines: Range<usize>) -> Vec<u8> {
    lines
        .map(|n| format!("line {n:02}\n").into_bytes())
        .collect::<Vec<_>>()
        .concat()
}

/// Reads in a state that is no snapshot of one moment: they may fail, but they return.
fn reads_return(history: &LogHistory) {
    let end = history.end();
    let outcomes = [
        history.lines_from(history.start(), 100).is_ok(),
        history.lines_before(end, 100).is_ok(),
        history
            .search("line 3", history.start(), Dir::Forward)
            .is_ok(),
        history.search("line 3", end, Dir::Back).is_ok(),
    ];
    assert_eq!(outcomes.len(), 4);
}

/// The files that `rotate_if_large` writes, one state at a time: the copy (empty, half,
/// whole), then the truncate, and then perhaps new output that is as large as the log was.
fn rotate_by_hand(older: Option<&[u8]>, refresh_during_copy: bool, grown_past: bool) -> TestResult {
    let dir = tempfile::tempdir()?;
    let (log, rotated) = real_files(dir.path())?;
    let text = numbered(0..40);
    fs::write(&log, &text)?;
    if let Some(older) = older {
        fs::write(&rotated, older)?;
    }
    let mut history = real_history(dir.path())?;
    // The last one: an older copy can have the same lines.
    let held = all(&history)?
        .into_iter()
        .rfind(|l| l.bytes == b"line 20")
        .ok_or("the line is in the log")?
        .pos;
    let mut seen = Vec::new();

    fs::write(&rotated, &text[..text.len() / 2])?;
    if refresh_during_copy {
        // Twice: a copy that has not grown between two refreshes is not at rest yet,
        // because it is smaller than the log.
        seen.push(history.refresh()?);
        seen.push(history.refresh()?);
        reads_return(&history);
    }
    fs::write(&rotated, &text)?;
    if refresh_during_copy {
        seen.push(history.refresh()?);
        reads_return(&history);
    }
    fs::File::options().write(true).open(&log)?.set_len(0)?;
    if grown_past {
        fs::write(&log, numbered(50..90))?;
    }
    for _ in 0..3 {
        seen.push(history.refresh()?);
    }

    let rotations = seen.iter().filter(|c| **c == Change::Rotated).count();
    assert_eq!(rotations, 1, "{seen:?}");
    assert_eq!(
        texts(&history.lines_from(history.rebase(held), 1)?),
        ["line 20"]
    );
    Ok(())
}

#[test]
fn a_rotation_in_progress_is_one_rotation() -> TestResult {
    let shorter = numbered(0..3);
    let longer = numbered(0..90);
    let equal = numbered(0..40);
    for (name, older) in [
        ("no older copy", None),
        ("shorter", Some(&shorter[..])),
        ("longer", Some(&longer[..])),
        ("equal", Some(&equal[..])),
    ] {
        for refresh_during_copy in [true, false] {
            rotate_by_hand(older, refresh_during_copy, false).map_err(|e| {
                format!("{name}, refresh in the copy: {refresh_during_copy}: {e:?}")
            })?;
        }
    }
    Ok(())
}

#[test]
fn a_log_that_grew_past_its_old_size_after_the_truncate_is_one_rotation() -> TestResult {
    // An older copy of exactly the size of the new one is not told from no rotation at all.
    let shorter = numbered(0..3);
    let longer = numbered(0..90);
    for (name, older) in [
        ("no older copy", None),
        ("shorter", Some(&shorter[..])),
        ("longer", Some(&longer[..])),
    ] {
        for refresh_during_copy in [true, false] {
            rotate_by_hand(older, refresh_during_copy, true).map_err(|e| {
                format!("{name}, refresh in the copy: {refresh_during_copy}: {e:?}")
            })?;
        }
    }
    Ok(())
}

/// A sink that counts the reads of the log.
struct Counting {
    inner: Arc<dyn LogSink>,
    reads: AtomicUsize,
}

impl LogSink for Counting {
    fn path(&self, id: &InstanceId) -> PathBuf {
        self.inner.path(id)
    }
    fn tail(&self, id: &InstanceId, n: usize) -> Result<Vec<String>, StoreError> {
        self.inner.tail(id, n)
    }
    fn read_from(&self, id: &InstanceId, offset: u64) -> Result<(Vec<u8>, u64), StoreError> {
        self.inner.read_from(id, offset)
    }
    fn end_offset(&self, id: &InstanceId) -> Result<u64, StoreError> {
        self.inner.end_offset(id)
    }
    fn part_len(&self, id: &InstanceId, part: LogPart) -> Result<u64, StoreError> {
        self.inner.part_len(id, part)
    }
    fn read_part(
        &self,
        id: &InstanceId,
        part: LogPart,
        offset: u64,
        max: usize,
    ) -> Result<Vec<u8>, StoreError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.read_part(id, part, offset, max)
    }
    fn rotate_if_large(&self, id: &InstanceId) -> Result<(), StoreError> {
        self.inner.rotate_if_large(id)
    }
    fn list(&self) -> Result<Vec<(InstanceId, Timestamp)>, StoreError> {
        self.inner.list()
    }
    fn delete(&self, id: &InstanceId, listed_mtime: Timestamp) -> Result<(), StoreError> {
        self.inner.delete(id, listed_mtime)
    }
    fn mark(&self, id: &InstanceId, line: &str) -> Result<(), StoreError> {
        self.inner.mark(id, line)
    }
}

#[test]
fn a_backward_page_of_short_lines_reads_a_window_at_a_time() -> TestResult {
    const LINES: usize = 20_000;
    let world = World::new();
    let text = (0..LINES)
        .map(|n| format!("line {n:04}\n"))
        .collect::<Vec<_>>()
        .concat();
    world.logs().append_partial(&id(), &text);
    let counting = Arc::new(Counting {
        inner: world.deps().logs,
        reads: AtomicUsize::new(0),
    });
    let mut deps = world.deps();
    deps.logs = Arc::<Counting>::clone(&counting);
    let history = LogHistory::open(&deps, &id())?;

    let page = history.lines_before(history.end(), LINES)?;
    assert_eq!(page.len(), LINES);
    let found = history.search("absent", history.end(), Dir::Back)?;
    assert_eq!(found, None);
    // 200 KB: four windows of 64 KiB for each of the two scans, and a few more.
    let reads = counting.reads.load(Ordering::SeqCst);
    assert!(reads <= 16, "{reads} reads");
    Ok(())
}

#[test]
fn search_from_the_end_excludes_a_line_that_arrives_there() -> TestResult {
    let (world, mut history) = fixture("", "needle one\n")?;
    let held = history.end();
    assert_eq!(history.search("needle", held, Dir::Forward)?, None);
    world
        .logs()
        .append_partial(&id(), "needle two\nneedle three\n");
    assert_eq!(history.refresh()?, Change::Grew);
    // The line at the old end is not after it: the next line is the first match.
    assert_eq!(
        history.search("needle", held, Dir::Forward)?,
        Some(LogPos(held.0 + 11))
    );
    assert_eq!(history.search("needle", held, Dir::Back)?, Some(LogPos(0)));
    Ok(())
}

fn raw_log() -> impl Strategy<Value = Vec<u8>> {
    let length = prop_oneof![9 => 0usize..40, 1 => MAX_LINE - 6..MAX_LINE * 2 + 40];
    let unit: Vec<&'static [u8]> = vec![
        b"a",
        b"\xc3\xa9",
        b"\xe4\xb8\x96",
        b"\xf0\x9f\x98\x80",
        b"\x80",
        b"\x9b",
        b"\xff",
        b"\xe4\xb8",
        b"\x1b[3",
    ];
    let end: Vec<&'static [u8]> = vec![b"\n", b"\r", b"\r\n"];
    let line = (
        length,
        prop::sample::select(unit),
        prop::sample::select(end),
    )
        .prop_map(|(n, unit, end)| [&unit.repeat(n)[..], end].concat());
    (
        prop::collection::vec(line, 0..8),
        prop::collection::vec(any::<u8>(), 0..30),
    )
        .prop_map(|(lines, tail)| [lines.concat(), tail].concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn paging_over_raw_bytes_gives_the_same_lines(data in raw_log(), step in 1usize..6) {
        let dir = tempfile::tempdir().map_err(fail)?;
        let (log, _) = real_files(dir.path()).map_err(fail)?;
        fs::write(&log, &data).map_err(fail)?;
        let history = real_history(dir.path()).map_err(fail)?;
        check_paging(&history, &data, step).map_err(fail)?;
    }
}

/// A real log (`numbered(0..40)`, with `older` as the rotated copy), opened, and the position
/// of its last "line 20".
struct Stuck {
    _dir: tempfile::TempDir,
    log: PathBuf,
    rotated: PathBuf,
    history: LogHistory,
    held: LogPos,
}

fn stuck(older: Option<&[u8]>) -> TestResult<Stuck> {
    let dir = tempfile::tempdir()?;
    let (log, rotated) = real_files(dir.path())?;
    fs::write(&log, numbered(0..40))?;
    if let Some(older) = older {
        fs::write(&rotated, older)?;
    }
    let history = real_history(dir.path())?;
    let held = all(&history)?
        .into_iter()
        .rfind(|l| l.bytes == b"line 20")
        .ok_or("the line is in the log")?
        .pos;
    Ok(Stuck {
        _dir: dir,
        log,
        rotated,
        history,
        held,
    })
}

fn append(path: &Path, bytes: &[u8]) -> TestResult {
    let mut file = fs::File::options().append(true).open(path)?;
    std::io::Write::write_all(&mut file, bytes)?;
    Ok(())
}

/// The numbers (from 0) of the refreshes that said `Rotated`, over `n` refreshes.
fn rotated_at(history: &mut LogHistory, n: u32) -> TestResult<Vec<u32>> {
    let mut at = Vec::new();
    for i in 0..n {
        if history.refresh()? == Change::Rotated {
            at.push(i);
        }
    }
    Ok(at)
}

/// What the history shows after a copy that never got its truncate.
fn assert_live_again(s: &Stuck, rest: &[&str]) -> TestResult {
    assert_eq!(
        texts(&s.history.lines_from(s.history.rebase(s.held), 1)?),
        ["line 20"]
    );
    let shown = texts(&all(&s.history)?);
    assert_eq!(shown[shown.len() - rest.len()..], *rest);
    Ok(())
}

fn new_lines() -> Vec<String> {
    (40..50).map(|n| format!("line {n:02}")).collect()
}

#[test]
fn a_copy_that_stops_part_way_is_not_a_rotation() -> TestResult {
    let mut s = stuck(None)?;
    fs::write(&s.rotated, &numbered(0..40)[..160])?;
    append(&s.log, &numbered(40..50))?;
    let at = rotated_at(&mut s.history, STALL_REFRESHES + 3)?;
    assert_eq!(at, [STALL_REFRESHES - 1]);
    let rest = new_lines();
    assert_live_again(&s, &rest.iter().map(String::as_str).collect::<Vec<_>>())?;
    assert_eq!(texts(&all(&s.history)?).len(), 20 + 50);
    Ok(())
}

#[test]
fn a_deleted_copy_is_not_a_rotation() -> TestResult {
    let mut s = stuck(Some(&numbered(0..3)))?;
    fs::remove_file(&s.rotated)?;
    append(&s.log, &numbered(40..50))?;
    let at = rotated_at(&mut s.history, STALL_REFRESHES + 3)?;
    assert_eq!(at, [STALL_REFRESHES - 1]);
    let rest = new_lines();
    assert_live_again(&s, &rest.iter().map(String::as_str).collect::<Vec<_>>())?;
    assert_eq!(texts(&all(&s.history)?).len(), 50);
    Ok(())
}

#[test]
fn a_copy_replaced_by_a_smaller_file_is_not_a_rotation() -> TestResult {
    let mut s = stuck(Some(&numbered(0..90)))?;
    fs::write(&s.rotated, numbered(0..3))?;
    append(&s.log, &numbered(40..50))?;
    let at = rotated_at(&mut s.history, STALL_REFRESHES + 3)?;
    assert_eq!(at, [STALL_REFRESHES - 1]);
    let rest = new_lines();
    assert_live_again(&s, &rest.iter().map(String::as_str).collect::<Vec<_>>())?;
    // A position in the old copy is gone with it.
    assert_eq!(s.history.rebase(LogPos(0)), s.history.start());
    Ok(())
}

#[test]
fn a_copy_that_changes_size_on_every_refresh_does_not_freeze_the_log() -> TestResult {
    let mut s = stuck(None)?;
    append(&s.log, &numbered(40..50))?;
    let text = numbered(0..40);
    let mut at = Vec::new();
    for i in 0..GIVE_UP_REFRESHES + 3 {
        // Never the same size twice in a row, and always smaller than the log.
        fs::write(&s.rotated, &text[..8 * (1 + i as usize % 30)])?;
        if s.history.refresh()? == Change::Rotated {
            at.push(i);
        }
    }
    assert_eq!(at, [GIVE_UP_REFRESHES - 1]);
    let rest = new_lines();
    assert_live_again(&s, &rest.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(())
}

#[test]
fn both_files_deleted_and_a_longer_new_run_is_not_a_rotation() -> TestResult {
    let mut s = stuck(Some(&numbered(0..3)))?;
    fs::remove_file(&s.rotated)?;
    fs::write(&s.log, numbered(100..160))?;
    let at = rotated_at(&mut s.history, STALL_REFRESHES + 3)?;
    assert_eq!(at, [STALL_REFRESHES - 1]);
    let shown = texts(&all(&s.history)?);
    let fresh: Vec<String> = (100..160).map(|n| format!("line {n}")).collect();
    assert_eq!(shown, fresh);
    Ok(())
}

#[test]
fn a_rotation_that_waits_below_the_limit_still_ends_in_one_rotation() -> TestResult {
    let mut s = stuck(None)?;
    let text = numbered(0..40);
    let mut at = Vec::new();
    for i in 0..STALL_REFRESHES - 2 {
        fs::write(&s.rotated, &text[..8 * (1 + i as usize)])?;
        if s.history.refresh()? == Change::Rotated {
            at.push(i);
        }
    }
    fs::write(&s.rotated, &text)?;
    fs::File::options().write(true).open(&s.log)?.set_len(0)?;
    at.extend(rotated_at(&mut s.history, 3)?.into_iter().map(|_| 99));
    assert_eq!(at, [99]);
    assert_eq!(
        texts(&s.history.lines_from(s.history.rebase(s.held), 1)?),
        ["line 20"]
    );
    Ok(())
}
