//! The exact engine over the texts of a session's overlay (`hrafn::exact::scan_texts`): the hits are in the overlay's text,
//! a deleted file has none, and the caller's admission and the limit hold as for a scan of a snapshot.
//!
//! test-pattern: pure (D): texts in, hits out; nothing waits.

use hrafn::aside::{Asides, Body};
use hrafn::exact::{ExactQuery, LINE_WINDOW, scan_texts};
use hrafn::files::Caller;
use std::sync::Arc;

/// PAIRS (path and text; none: deleted) as a session's overlay, over a folder that has none of them.
pub(crate) fn texts(files: &[(&str, Option<&str>)]) -> Asides {
    let root = tempfile::tempdir().unwrap();
    let overlay: Vec<(String, Body)> = files
        .iter()
        .map(|(p, t)| {
            let body = t.map_or(Body::Gone, |t| Body::Text(Arc::from(t.as_bytes())));
            ((*p).to_owned(), body)
        })
        .collect();
    saman::entry(|b| {
        // a deleted file must be on the disk, or it is no aside
        for (p, t) in files {
            if t.is_none() {
                let at = root.path().join(p);
                eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
                eitri::replace_file(b, &at, b"on disk").unwrap();
            }
        }
        Asides::of(
            b,
            root.path(),
            Caller::Agent,
            overlay,
            Vec::new(),
            &|_, _| true,
        )
    })
    .unwrap()
}

fn query(pattern: &str) -> ExactQuery {
    ExactQuery {
        pattern: pattern.to_owned(),
        ..ExactQuery::default()
    }
}

/// A word that only the overlay's text holds is found there, with its line and the blob of the overlay's text; a deleted
/// file and a binary one have no hit; the hits are in path order.
#[test]
fn a_word_of_the_overlay_text_is_found_in_the_overlay_text() {
    let held = texts(&[
        ("src/b.rs", Some("fn b() {}\nfn only_here() {}\n")),
        ("src/a.rs", Some("fn only_here() {}\n")),
        ("src/gone.rs", None),
        ("src/bin.rs", Some("only_here\0")),
    ]);
    let hits = scan_texts(&query("only_here"), &held).unwrap();
    let got: Vec<(&str, u32)> = hits.iter().map(|h| (h.path.as_str(), h.line)).collect();
    assert_eq!(got, [("src/a.rs", 1), ("src/b.rs", 2)]);
    assert!(hits[1].text.contains("only_here"), "{:?}", hits[1].text);
    assert!(!hits[0].blob.is_empty());
    assert_ne!(hits[0].blob, hits[1].blob);
}

/// A structural pattern is searched in the overlay's text, parsed at read time: a call that only the overlay holds is found,
/// a file of another language and a deleted file have no hit.
#[test]
fn a_structural_pattern_is_found_in_the_overlay_text() {
    let held = texts(&[
        ("src/a.rs", Some("fn f() {\n    only_here(1);\n}\n")),
        ("notes.txt", Some("only_here(2)\n")),
        ("src/gone.rs", None),
    ]);
    saman::entry(|b| {
        let p = hrafn::structural::Pattern::new(
            crate::set(b),
            hrafn::Lang::RUST,
            "only_here($A)",
            None,
        )
        .unwrap();
        let hits = hrafn::exact::scan_pattern_texts(b, &p, &query(""), &held);
        let got: Vec<(&str, u32)> = hits.iter().map(|h| (h.path.as_str(), h.line)).collect();
        assert_eq!(got, [("src/a.rs", 2)]);
        assert_eq!(hits[0].captures, [Some("only_here(1)".to_owned())]);
    })
    .unwrap();
}

/// A hit of a long line keeps a window of it around the match, cut between characters; a short line is whole.
#[test]
fn a_long_line_gives_a_window_around_each_match() {
    let long = format!(
        "needle {} needle {}needle",
        "é".repeat(16_000),
        "€".repeat(11_000)
    );
    let text = format!("{long}\nshort needle\n");
    let held = texts(&[("a.txt", Some(text.as_str()))]);
    let hits = scan_texts(&query("needle"), &held).unwrap();
    assert_eq!(hits.len(), 4);
    for h in &hits {
        assert!(h.text.len() <= LINE_WINDOW, "{}", h.text.len());
        assert!(
            h.text[h.col as usize..].starts_with("needle"),
            "{:?}",
            h.text
        );
        assert!(
            !h.text.contains('\u{fffd}'),
            "cut inside a character: {:?}",
            h.text
        );
        assert_eq!(&text[h.range.clone()], "needle");
    }
    let cut: Vec<bool> = hits.iter().map(|h| h.cut).collect();
    assert_eq!(cut, [true, true, true, false]);
    assert_eq!(hits[3].text, "short needle");
}

/// The limit of the query cuts the hits of the overlay as it cuts a scan's.
#[test]
fn the_limit_cuts_the_hits_of_the_overlay() {
    let held = texts(&[("a.txt", Some("x\nx\nx\nx\n")), ("b.txt", Some("x\n"))]);
    let q = ExactQuery {
        limit: 2,
        ..query("x")
    };
    assert_eq!(scan_texts(&q, &held).unwrap().len(), 2);
}
