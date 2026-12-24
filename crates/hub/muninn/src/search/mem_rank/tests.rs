//! What a ranked query takes from overlay and unsaved texts.
//!
//! test-pattern: pure (P).

use super::*;

fn chunk(k: u8, line: u32) -> Unstored {
    Unstored {
        line_start: line,
        line_end: line + 1,
        symbol: None,
        class: "code",
        embed_text: format!("text {k}"),
        key: [k; 32],
    }
}

/// Vectors for the keys 1 and 2 only.
fn some(key: &Key) -> Option<QuantRow> {
    (key[0] < 3).then(|| QuantRow {
        key: *key,
        bits: 8,
        vec: vec![0; 8],
        scale: 1.0,
    })
}

#[test]
fn every_such_path_is_hidden_and_only_overlay_chunks_with_a_vector_rank() {
    let p = plan(
        vec![
            ("a.rs".into(), Text::Overlay(vec![chunk(1, 1), chunk(2, 9)])),
            (
                "b.rs".into(),
                Text::Overlay(vec![chunk(2, 1), chunk(5, 9), chunk(5, 20)]),
            ),
            ("c.rs".into(), Text::Unsaved),
            ("d.rs".into(), Text::Gone),
        ],
        some,
    );
    let mut hidden: Vec<&str> = p.extra.hidden.iter().map(String::as_str).collect();
    hidden.sort_unstable();
    assert_eq!(hidden, ["a.rs", "b.rs", "c.rs", "d.rs"]);
    let ranked: Vec<(&str, u32)> = p
        .extra
        .chunks
        .iter()
        .map(|c| (c.path.as_str(), c.line_start))
        .collect();
    assert_eq!(ranked, [("a.rs", 1), ("a.rs", 9), ("b.rs", 1)]);
    assert_eq!(p.unranked, ["b.rs", "c.rs"]);
    assert_eq!(p.missing, [([5; 32], "text 5".to_owned())]);
}
