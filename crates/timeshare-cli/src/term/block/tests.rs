use super::*;
use crate::term::Tone;
use crate::view::ui::text::width;

fn look(width: usize) -> Look {
    Look {
        rich: true,
        color: false,
        width,
    }
}

fn row(text: &str) -> Line {
    Line::new().text(Tone::Plain, text)
}

#[test]
fn every_row_is_indented_by_two() {
    let mut block = Block::new();
    block.line(row("one")).line(row("two"));
    assert_eq!(block.render(&look(40)), "  one\n  two");
}

#[test]
fn blanks_at_the_start_and_the_end_are_dropped_and_doubles_collapse() {
    let mut block = Block::new();
    block.gap().line(row("a")).gap().gap().line(row("b")).gap();
    assert_eq!(block.render(&look(40)), "  a\n\n  b");
}

#[test]
fn a_blank_row_has_no_trailing_blanks() {
    let mut block = Block::new();
    block.line(row("a")).gap().line(row("b"));
    assert!(block.render(&look(40)).lines().all(|l| l == l.trim_end()));
}

#[test]
fn a_long_row_is_cut_and_a_wrapped_row_is_kept_whole() {
    let text = "alpha beta gamma delta epsilon zeta";
    let mut block = Block::new();
    block.line(row(text)).wrapped(row(text), 2);
    let out = block.render(&look(20));
    let rows: Vec<&str> = out.lines().collect();
    assert!(rows[0].ends_with('…'), "{out}");
    assert!(rows.iter().all(|r| width(r) <= 20), "{out}");
    let joined: String = rows[1..]
        .iter()
        .map(|r| r.trim())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(joined, text);
    assert!(rows[2].starts_with("    "), "{out}");
}

#[test]
fn an_empty_block_has_no_text() {
    let mut block = Block::new();
    assert!(block.is_empty());
    block.gap();
    assert!(block.is_empty());
    assert_eq!(block.render(&look(40)), "");
    block.line(row("x"));
    assert!(!block.is_empty());
}

#[test]
fn a_lead_stays_when_a_word_is_cut_at_the_start_of_a_row() {
    let mut block = Block::new();
    block.wrapped_in(4, row("abcdefghijklmnopqrstuvwxyz"), 2);
    let out = block.render(&look(16));
    let rows: Vec<&str> = out.lines().collect();
    assert!(rows.len() >= 3, "{out}");
    assert!(rows[0].starts_with("      a"), "{out}");
    assert!(rows[1].starts_with("        "), "{out}");
    assert!(rows.iter().all(|r| width(r) <= 16), "{out}");
    let letters: String = rows
        .iter()
        .flat_map(|r| r.chars().filter(|c| c.is_alphabetic()))
        .collect();
    assert_eq!(letters, "abcdefghijklmnopqrstuvwxyz");
}

fn dim_row(text: &str) -> Line {
    Line::new().text(Tone::Dim, text)
}

#[test]
fn facts_break_between_facts_and_never_start_or_end_a_row_with_the_separator() {
    let facts = vec![
        dim_row("held by you, alice"),
        dim_row("human hold, 11h 58m left"),
        dim_row("/tmp/tslook/world/repo"),
    ];
    for columns in [30usize, 40, 50, 60, 120] {
        let mut block = Block::new();
        block.facts(2, facts.clone());
        let out = block.render(&look(columns));
        for row in out.lines() {
            assert!(
                !row.trim().starts_with('·') && !row.trim().ends_with('·'),
                "{columns}: {out}"
            );
            assert!(width(row) <= columns, "{columns}: {out}");
        }
        let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
        for fact in [
            "held by you, alice",
            "human hold, 11h 58m left",
            "/tmp/tslook/world/repo",
        ] {
            assert!(flat.contains(fact), "{columns}: {fact}: {out}");
        }
    }
    let mut block = Block::new();
    block.facts(2, facts);
    assert_eq!(
        block.render(&look(120)),
        "    held by you, alice · human hold, 11h 58m left · /tmp/tslook/world/repo"
    );
}

#[test]
fn a_gutter_is_on_every_row_of_wrapped_text() {
    let mut block = Block::new();
    block.guttered(
        2,
        dim_row("│ "),
        row("one two three four five six seven eight"),
    );
    let out = block.render(&look(24));
    assert!(out.lines().count() > 1, "{out}");
    assert!(out.lines().all(|r| r.starts_with("    │ ")), "{out}");
    assert!(out.lines().all(|r| width(r) <= 24), "{out}");
}

#[test]
fn a_long_row_is_never_broken() {
    let command = "timeshare up frontend-service --shared-deps --here";
    let mut block = Block::new();
    block.long(2, row(command));
    assert_eq!(block.render(&look(20)), format!("    {command}"));
}
