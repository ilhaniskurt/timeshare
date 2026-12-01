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
