use super::*;
use crate::view::log_pane::{wrap, wrap_rows};
use proptest::prelude::*;

fn piece(text: &str, style: Style) -> Piece {
    Piece {
        text: text.to_owned(),
        style,
    }
}

fn texts(rows: &[Vec<Piece>]) -> Vec<String> {
    rows.iter()
        .map(|r| r.iter().map(|p| p.text.as_str()).collect())
        .collect()
}

/// The rows must be those of the plain pieces, cut at the same places, whatever is marked.
fn agrees(pieces: &[Piece], limit: u16, needle: &str, selected: bool) -> Result<(), String> {
    let plain = wrap(pieces, limit);
    for current in [false, true] {
        let drawn = styled_rows(pieces, limit, Some((needle, current)), selected);
        if texts(&drawn) != texts(&plain) {
            return Err(format!(
                "needle {needle:?} at {limit}: {:?} against {:?}",
                texts(&drawn),
                texts(&plain)
            ));
        }
        if drawn.len() != wrap_rows(pieces, limit) {
            return Err(format!(
                "{} rows against {}",
                drawn.len(),
                wrap_rows(pieces, limit)
            ));
        }
    }
    Ok(())
}

#[test]
fn a_needle_inside_a_cluster_does_not_change_the_rows() -> Result<(), String> {
    let cases: [(String, &str); 5] = [
        ("⚠\u{fe0f}".repeat(20), "⚠"),
        ("1\u{fe0f}\u{20e3}".repeat(20), "1"),
        ("👩\u{200d}💻".repeat(20), "👩"),
        (
            format!("{}x{}", "👩\u{200d}💻".repeat(29), "👩\u{200d}💻"),
            "👩",
        ),
        (format!("{}x{}", "⚠\u{fe0f}".repeat(30), "⚠\u{fe0f}"), "⚠"),
    ];
    for (text, needle) in &cases {
        let pieces = [piece(text, Style::default())];
        for selected in [false, true] {
            agrees(&pieces, 31, needle, selected)?;
        }
    }
    Ok(())
}

#[test]
fn the_whole_cluster_of_a_match_is_marked() {
    let pieces = [piece("a⚠\u{fe0f}b", Style::default())];
    let rows = styled_rows(&pieces, 20, Some(("⚠", true)), false);
    let marked: Vec<&str> = rows[0]
        .iter()
        .filter(|p| p.style.bg == Some(Color::Yellow))
        .map(|p| p.text.as_str())
        .collect();
    assert_eq!(marked, ["⚠\u{fe0f}"]);
}

#[test]
fn every_cluster_of_a_match_is_marked() {
    let pieces = [piece("xAbY", Style::default())];
    let rows = styled_rows(&pieces, 20, Some(("ab", true)), false);
    let marked: String = rows[0]
        .iter()
        .filter(|p| p.style.bg == Some(Color::Yellow))
        .map(|p| p.text.as_str())
        .collect();
    assert_eq!(marked, "Ab");
}

#[test]
fn a_selected_line_keeps_the_pieces_where_they_are() {
    let pieces = [
        piece("ab", Style::new().fg(Color::Red)),
        piece("cd", Style::new().fg(Color::Green)),
    ];
    let rows = styled_rows(&pieces, 20, None, true);
    assert_eq!(texts(&rows), ["abcd"]);
    assert!(rows[0].iter().all(|p| p.style.bg == Some(Color::Blue)));
}

fn token() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "a",
        "b",
        "A",
        " ",
        "x",
        "漢",
        "e\u{301}",
        "⚠\u{fe0f}",
        "1\u{fe0f}\u{20e3}",
        "👩\u{200d}💻",
        "❤\u{fe0f}",
        "\u{200d}",
    ])
}

fn style() -> impl Strategy<Value = Style> {
    prop::sample::select(vec![
        Style::default(),
        Style::new().fg(Color::Red),
        Style::new().add_modifier(Modifier::BOLD),
    ])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn marks_and_selection_never_change_the_rows(
        parts in prop::collection::vec((prop::collection::vec(token(), 0..30), style()), 0..4),
        needle in prop::collection::vec(token(), 1..3),
        limit in 1u16..40,
        selected in any::<bool>(),
    ) {
        let pieces: Vec<Piece> = parts
            .iter()
            .filter(|(tokens, _)| !tokens.is_empty())
            .map(|(tokens, st)| piece(&tokens.concat(), *st))
            .collect();
        let needle: String = needle.concat();
        prop_assert_eq!(agrees(&pieces, limit, &needle, selected), Ok(()));
    }
}
