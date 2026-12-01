//! The log sink on a real temp directory.

mod common;

use common::MIB;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;
use timeshare_app::ports::logs::LogSink;
use timeshare_app::ports::store::StoreError;
use timeshare_app::testing::{self, TestResult};
use timeshare_domain::ids::InstanceId;
use timeshare_domain::time::Timestamp;
use timeshare_infra::FileLogSink;

fn id(name: &str) -> InstanceId {
    InstanceId(name.into())
}

#[track_caller]
fn sink() -> TestResult<(TempDir, FileLogSink)> {
    let dir = tempfile::tempdir()?;
    let sink = FileLogSink::new(dir.path().to_path_buf());
    Ok((dir, sink))
}

#[track_caller]
fn set_mtime(path: &Path, ms: u64) -> TestResult {
    let file = fs::File::options().write(true).open(path)?;
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(ms))?;
    Ok(())
}

#[test]
fn log_tail_and_read_from_offset() -> TestResult {
    let (dir, sink) = sink()?;
    let a = id("app.web.00000000.0");
    assert_eq!(
        sink.path(&a),
        dir.path().join("logs/app.web.00000000.0.log")
    );
    assert_eq!(sink.tail(&a, 3)?, Vec::<String>::new());
    assert_eq!(sink.read_from(&a, 0)?, (vec![], 0));
    assert_eq!(sink.end_offset(&a)?, 0);

    sink.mark(&a, "one")?;
    sink.mark(&a, "two")?;
    sink.mark(&a, "three")?;

    assert_eq!(sink.tail(&a, 2)?, vec!["two", "three"]);
    assert_eq!(sink.tail(&a, 10)?, vec!["one", "two", "three"]);
    assert_eq!(sink.tail(&a, 0)?, Vec::<String>::new());
    assert_eq!(sink.end_offset(&a)?, 14);
    assert_eq!(sink.read_from(&a, 0)?, (b"one\ntwo\nthree\n".to_vec(), 14));
    assert_eq!(sink.read_from(&a, 4)?, (b"two\nthree\n".to_vec(), 14));
    assert_eq!(sink.read_from(&a, 14)?, (vec![], 14));
    // An offset past the end: the log was rotated, so it is read from the top.
    assert_eq!(sink.read_from(&a, 99)?, (b"one\ntwo\nthree\n".to_vec(), 14));

    // Child output has no final newline: the partial line still counts.
    let mut raw = fs::read(sink.path(&a))?;
    raw.extend_from_slice(b"par");
    fs::write(sink.path(&a), raw)?;
    assert_eq!(sink.tail(&a, 2)?, vec!["three", "par"]);
    Ok(())
}

#[test]
fn log_tail_reads_from_the_end_across_blocks() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    let lines: Vec<String> = (0..5000)
        .map(|i| format!("line {i:05} {}", "y".repeat(40)))
        .collect();
    fs::create_dir_all(sink.path(&a).parent().ok_or("the log path has no parent")?)?;
    fs::write(sink.path(&a), lines.join("\n") + "\n")?;

    assert_eq!(sink.tail(&a, 300)?, lines[4700..].to_vec());
    assert_eq!(sink.tail(&a, 5000)?, lines);
    Ok(())
}

#[test]
fn read_from_returns_at_most_one_mebibyte() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    fs::create_dir_all(sink.path(&a).parent().ok_or("the log path has no parent")?)?;
    fs::write(sink.path(&a), vec![b'z'; MIB + 10])?;

    let (first, next) = sink.read_from(&a, 0)?;
    assert_eq!((first.len(), next), (MIB, MIB as u64));
    let (rest, end) = sink.read_from(&a, next)?;
    assert_eq!((rest.len(), end), (10, MIB as u64 + 10));
    assert_eq!(sink.end_offset(&a)?, MIB as u64 + 10);
    Ok(())
}

#[test]
fn log_rotation_keeps_one() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    sink.mark(&a, "small")?;
    sink.rotate_if_large(&a)?;
    assert!(!sink.path(&a).with_extension("log.1").exists());

    let rotated = sink.path(&a).with_extension("log.1");
    fs::write(sink.path(&a), vec![b'1'; 20 * MIB])?;
    sink.rotate_if_large(&a)?;
    assert!(!rotated.exists(), "exactly 20 MiB is not over the limit");

    fs::write(sink.path(&a), vec![b'1'; 20 * MIB + 1])?;
    sink.rotate_if_large(&a)?;
    assert_eq!(fs::metadata(sink.path(&a))?.len(), 0);
    assert_eq!(fs::metadata(&rotated)?.len(), 20 * MIB as u64 + 1);

    fs::write(sink.path(&a), vec![b'2'; 21 * MIB])?;
    sink.rotate_if_large(&a)?;
    assert_eq!(fs::metadata(&rotated)?.len(), 21 * MIB as u64);
    assert_eq!(fs::read(&rotated)?[0], b'2');
    assert_eq!(sink.end_offset(&a)?, 0);
    sink.rotate_if_large(&id("missing"))?;
    Ok(())
}

#[test]
fn end_offset_is_the_file_length() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    fs::create_dir_all(sink.path(&a).parent().ok_or("the log path has no parent")?)?;
    // Not valid UTF-8: only the metadata may be used.
    fs::write(sink.path(&a), [0xff, 0xfe, 0x00, b'\n'])?;
    assert_eq!(sink.end_offset(&a)?, 4);
    Ok(())
}

#[test]
fn list_reports_the_newest_mtime_per_instance() -> TestResult {
    let (_dir, sink) = sink()?;
    sink.mark(&id("a"), "x")?;
    sink.mark(&id("b"), "x")?;
    sink.mark(&id("rotated-only"), "x")?;
    let rotated_only = sink.path(&id("rotated-only"));
    fs::rename(&rotated_only, rotated_only.with_extension("log.1"))?;
    set_mtime(&sink.path(&id("a")), 1_000)?;
    set_mtime(&sink.path(&id("b")), 2_000)?;
    set_mtime(&rotated_only.with_extension("log.1"), 3_000)?;
    fs::write(sink.path(&id("b")).with_extension("log.1"), "old")?;
    set_mtime(&sink.path(&id("b")).with_extension("log.1"), 500)?;
    fs::write(sink.path(&id("a")).with_file_name("stray.txt"), "no")?;

    let mut listed = sink.list()?;
    listed.sort();
    assert_eq!(
        listed,
        vec![
            (id("a"), Timestamp(1_000)),
            (id("b"), Timestamp(2_000)),
            (id("rotated-only"), Timestamp(3_000)),
        ]
    );
    let (_empty_dir, empty) = self::sink()?;
    assert_eq!(empty.list()?, vec![]);
    Ok(())
}

#[test]
fn delete_removes_the_log_and_its_rotated_copy() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    sink.mark(&a, "x")?;
    fs::write(sink.path(&a).with_extension("log.1"), "old")?;
    sink.mark(&id("keep"), "x")?;
    set_mtime(&sink.path(&a), 7_000)?;
    set_mtime(&sink.path(&a).with_extension("log.1"), 6_000)?;

    sink.delete(&a, Timestamp(7_000))?;

    assert!(!sink.path(&a).exists());
    assert!(!sink.path(&a).with_extension("log.1").exists());
    assert!(sink.path(&id("keep")).exists());
    sink.delete(&a, Timestamp(7_000))?;
    Ok(())
}

#[test]
fn delete_skips_a_log_rewritten_after_listing() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    sink.mark(&a, "old output")?;
    set_mtime(&sink.path(&a), 1_000)?;
    let (listed_id, listed_mtime) = sink.list()?.remove(0);
    assert_eq!(
        (listed_id.0.as_str(), listed_mtime),
        ("a", Timestamp(1_000))
    );

    // A new instance with this id starts and writes before the sweep deletes.
    set_mtime(&sink.path(&a), 9_000)?;
    sink.delete(&a, listed_mtime)?;

    assert!(sink.path(&a).exists());
    assert_eq!(sink.tail(&a, 1)?, vec!["old output"]);
    Ok(())
}

#[test]
fn ids_that_escape_the_directory_are_rejected() -> TestResult {
    let (dir, sink) = sink()?;
    let bad = id("../evil");
    assert!(matches!(sink.mark(&bad, "x"), Err(StoreError::Io(_))));
    assert!(matches!(sink.tail(&bad, 1), Err(StoreError::Io(_))));
    assert!(matches!(sink.end_offset(&bad), Err(StoreError::Io(_))));
    assert!(!dir.path().join("evil.log").exists());
    Ok(())
}

#[test]
fn rotation_keeps_the_inode_so_a_children_append_handle_still_writes_to_the_log() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    sink.mark(&a, "before")?;
    // The child's descriptor, opened before the rotation.
    let mut child = fs::File::options().append(true).open(sink.path(&a))?;
    child.write_all(&vec![b'1'; 20 * MIB])?;

    sink.rotate_if_large(&a)?;
    child.write_all(b"after rotation\n")?;

    assert_eq!(fs::read(sink.path(&a))?, b"after rotation\n");
    assert_eq!(sink.tail(&a, 1)?, vec!["after rotation"]);
    let rotated = fs::read(sink.path(&a).with_extension("log.1"))?;
    assert!(rotated.starts_with(b"before\n1111"));
    assert_eq!(rotated.len(), 7 + 20 * MIB);
    // The supervisor's offset from before the rotation is past the new end.
    assert_eq!(
        sink.read_from(&a, 7 + 20 * MIB as u64)?.0,
        b"after rotation\n"
    );
    Ok(())
}

#[test]
fn tail_of_log_without_newlines_is_bounded() -> TestResult {
    let (_dir, sink) = sink()?;
    let a = id("a");
    fs::create_dir_all(sink.path(&a).parent().ok_or("the log path has no parent")?)?;
    fs::write(sink.path(&a), vec![b'a'; 10 * MIB])?;

    let lines = sink.tail(&a, 5)?;

    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].len(), 4 * MIB);
    Ok(())
}

#[test]
fn list_skips_names_that_are_not_safe_ids() -> TestResult {
    let (_dir, sink) = sink()?;
    sink.mark(&id("ok"), "x")?;
    fs::write(sink.path(&id("ok")).with_file_name("a..b.log"), "x")?;
    assert_eq!(
        sink.list()?
            .into_iter()
            .map(|(i, _)| i.0)
            .collect::<Vec<_>>(),
        vec!["ok"]
    );
    Ok(())
}

#[test]
fn parts_of_a_missing_log_are_empty() -> TestResult {
    let (_dir, sink) = sink()?;
    testing::log_parts_of_a_missing_log_are_empty(&sink)
}

#[test]
fn rotated_part_is_readable_after_rotation() -> TestResult {
    let (_dir, sink) = sink()?;
    testing::log_rotated_part_is_readable_after_rotation(&sink, &|id| {
        // Grows the log past the limit: the filler has no newline, so it ends the rotated part.
        let mut file = fs::File::options().append(true).open(sink.path(id))?;
        file.write_all(&vec![b'x'; 20 * MIB + 1])?;
        sink.rotate_if_large(id)?;
        Ok(())
    })
}

#[test]
fn read_part_caps_at_one_mib() -> TestResult {
    let (_dir, sink) = sink()?;
    testing::log_read_part_caps_at_one_mib(&sink)
}
