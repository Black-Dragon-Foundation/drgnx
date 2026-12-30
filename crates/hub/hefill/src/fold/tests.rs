//! The shape of a large read: what is folded, what stays, what is cut, and what a folded read records as seen.
//!
//! test-pattern: pure (A) for the shape and the text; the ledger is a scratch `runtime.db`-shaped file.

use super::*;
use crate::handle::Checkout;
use crate::read::{Asked, FOLDED, Target, through};
use crate::seen::{CREATE, ResetWhy, SeenEvent, ledger_of, transition};

const MAIN: Checkout = Checkout::main();

/// Ten functions of 40 body lines, each with three doc lines: about 17 KB.
fn source() -> (String, Vec<Def>) {
    let mut text = String::from("use std::fmt;\n\n");
    let mut defs = Vec::new();
    let mut at = 3u32;
    for f in 0..10 {
        text.push_str(&format!(
            "/// The function {f}.\n/// Its second doc line {f}.\n/// Its third doc line {f}.\nfn f{f}(x: u32) -> u32 {{\n"
        ));
        for i in 0..40 {
            text.push_str(&format!("    let value_{i} = x + {i} * {f};\n"));
        }
        text.push_str("}\n");
        defs.push(Def {
            kind: "function".into(),
            start: at + 3,
            end: at + 44,
        });
        at += 45;
    }
    (text, defs)
}

fn db() -> (tempfile::TempDir, urdr::Connection) {
    let dir = tempfile::tempdir().expect("a folder");
    let c = urdr::open_fixture(&dir.path().join("read.db")).expect("a scratch store");
    urdr::run_script(&c, CREATE).expect("the tables");
    (dir, c)
}

fn target(start: u32, end: u32) -> Target {
    Target {
        path: "src/a.rs".into(),
        symbol: None,
        start,
        end,
    }
}

fn ask(c: &urdr::Connection, t: &Target, file: &str, defs: Option<&[Def]>) -> String {
    let asked = Asked {
        fresh: false,
        whole: true,
        at: Some(&MAIN),
        fold: defs,
        numbers: false,
    };
    through(c, "k", t, file, asked, None, 40).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn a_large_read_is_folded_to_signatures_and_one_line_for_each_body() {
    let (file, defs) = source();
    let (_d, c) = db();
    let all = ask(&c, &target(1, 453), &file, None);
    let text = ask(&c, &target(1, 453), &file, Some(&defs));
    assert!(
        text.len() * 10 < all.len() * 4,
        "{} of {}",
        text.len(),
        all.len()
    );
    // the signature and the first doc line of each function, not the others and not its body
    for f in 0..10 {
        assert!(
            text.contains(&format!("fn f{f}(x: u32) -> u32 {{")),
            "{text}"
        );
        assert!(text.contains(&format!("/// The function {f}.")), "{text}");
        // a run of doc lines shorter than a line that would name it is sent
        assert!(text.contains(&format!("second doc line {f}")), "{text}");
    }
    assert!(!text.contains("let value_7"), "{text}");
    // one line with the range and the size of each body
    assert!(text.contains("\u{2026} 7-47 folded: 41 lines, "), "{text}");
    assert_eq!(text.matches(" folded: ").count(), 10, "{text}");
    // each run of sent lines says where it starts, and a body of five lines or less is sent
    assert!(text.starts_with("@1-6\n"), "{text}");
    assert!(text.ends_with(FOLDED), "{text}");
}

#[test]
fn a_folded_read_gives_no_handle_and_records_only_the_lines_it_sent() {
    let (file, defs) = source();
    let (_d, c) = db();
    let text = ask(&c, &target(1, 453), &file, Some(&defs));
    // no proof line: the run marks `@A-B` carry no hash
    assert!(
        !text.lines().any(|l| l.starts_with('@') && l.contains(' ')),
        "{text}"
    );
    let held = ledger_of(&c, "k").unwrap();
    assert!(!held.is_empty());
    for s in &held {
        // no recorded range holds a line of a body
        assert!(
            !(s.handle.start..=s.handle.end).contains(&20),
            "{:?}",
            s.handle
        );
    }
}

/// A folded read that the default bound of lines cuts names the lines after the bound.
#[test]
fn a_folded_read_cut_by_the_line_bound_names_the_rest() {
    let (file, defs) = source();
    let (_d, c) = db();
    let asked = Asked {
        fresh: false,
        whole: true,
        at: Some(&MAIN),
        fold: Some(&defs),
        numbers: false,
    };
    let text = through(&c, "k", &target(1, 453), &file, asked, Some(440), 40)
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(text.contains(" folded: "), "{text}");
    assert!(text.ends_with("\nmore: lines 441-452"), "{text}");
}

#[test]
fn a_large_read_after_a_compaction_is_folded_again() {
    let (file, defs) = source();
    let (_d, c) = db();
    let first = ask(&c, &target(1, 453), &file, Some(&defs));
    assert_eq!(ask(&c, &target(1, 453), &file, Some(&defs)), first);
    transition(&c, "k", SeenEvent::Reset(ResetWhy::Compact)).unwrap();
    assert_eq!(ask(&c, &target(1, 453), &file, Some(&defs)), first);
}

#[test]
fn a_range_inside_one_definition_is_never_folded() {
    let mut file = String::from("fn long() {\n");
    for i in 0..600 {
        file.push_str(&format!("    let number_of_the_line = {i};\n"));
    }
    file.push_str("}\n");
    let defs = [Def {
        kind: "function".into(),
        start: 1,
        end: 602,
    }];
    let (_d, c) = db();
    // well over the size of a fold, and inside one definition
    let text = ask(&c, &target(10, 590), &file, Some(&defs));
    assert!(text.len() > FOLD_BYTES, "{}", text.len());
    assert!(!text.contains("folded"), "{text}");
    assert!(text.contains("let number_of_the_line = 300;"), "{text}");
}

#[test]
fn one_definition_longer_than_the_bound_is_cut_and_the_rest_named() {
    let mut file = String::from("fn long() {\n");
    for i in 0..1500 {
        file.push_str(&format!("    let number_of_the_line = {i};\n"));
    }
    file.push_str("}\n");
    let defs = [Def {
        kind: "function".into(),
        start: 1,
        end: 1502,
    }];
    let (_d, c) = db();
    let text = ask(&c, &target(1, 1502), &file, Some(&defs));
    assert!(!text.contains("folded"), "{text}");
    assert!(text.len() < CUT_BYTES + 6000, "{}", text.len());
    let more = text
        .lines()
        .find_map(|l| l.strip_prefix("more: lines "))
        .expect("the rest is named");
    assert!(more.ends_with("-1502"), "{more}");
    assert!(text.contains("\n@1-"), "{text}");
}

#[test]
fn a_large_range_of_a_file_with_no_definitions_is_cut() {
    let file: String = (0..3000).map(|i| format!("a line of text {i}\n")).collect();
    assert!(matches!(shape("a.txt", &file, 1, 3000, &[]), Shape::Cut(_)));
    assert_eq!(shape("a.txt", &file, 1, 100, &[]), Shape::Full);
}

#[test]
fn a_document_is_folded_to_its_headings_and_first_lines() {
    let mut file = String::new();
    for s in 0..20 {
        file.push_str(&format!("## Section {s}\n\nThe first line of {s}.\n"));
        for i in 0..30 {
            file.push_str(&format!("More words of the section, line {i}.\n"));
        }
    }
    let Shape::Folded { pieces, more } = shape("a.md", &file, 1, 660, &[]) else {
        panic!("not folded");
    };
    assert_eq!(more, None);
    let bodies = pieces
        .iter()
        .filter(|p| matches!(p, Piece::Body { .. }))
        .count();
    assert_eq!(bodies, 20, "{pieces:?}");
    assert_eq!(pieces.first(), Some(&Piece::Lines(1, 3)));
}

/// A range inside one section is the section that was asked for: it is sent.
#[test]
fn a_range_inside_one_section_of_a_document_is_never_folded() {
    let mut file = String::from("## One\n\n");
    for i in 0..900 {
        file.push_str(&format!("More words of the section, line {i}.\n"));
    }
    assert!(matches!(shape("a.md", &file, 1, 902, &[]), Shape::Cut(_)));
    assert!(matches!(shape("a.md", &file, 600, 902, &[]), Shape::Full));
}

/// A function is the one thing asked for also with its doc comment above it and a function inside it.
#[test]
fn a_range_of_one_function_with_what_stands_above_it_is_never_folded() {
    let mut file = String::from("/// Does it.\n#[inline]\nfn outer() {\n    fn inner() {}\n");
    for i in 0..500 {
        file.push_str(&format!("    let number_of_the_line = {i};\n"));
    }
    file.push_str("}\n");
    let defs = [
        Def {
            kind: "function".into(),
            start: 3,
            end: 505,
        },
        Def {
            kind: "function".into(),
            start: 4,
            end: 4,
        },
    ];
    assert_eq!(shape("a.rs", &file, 1, 505, &defs), Shape::Full);
}

/// A range that starts inside a function folds what is left of its body, and names it.
#[test]
fn a_range_that_starts_inside_a_function_folds_the_rest_of_its_body() {
    let (file, defs) = source();
    let Shape::Folded { pieces, .. } = shape("src/a.rs", &file, 20, 453, &defs) else {
        panic!("not folded");
    };
    assert!(
        matches!(
            pieces.first(),
            Some(Piece::Body {
                from: 20,
                to: 47,
                ..
            })
        ),
        "{pieces:?}"
    );
}

/// Past the bound of one answer the folded read names the rest.
#[test]
fn a_folded_read_past_the_bound_names_the_rest() {
    let mut file = String::from("fn long() {\n");
    for i in 0..400 {
        file.push_str(&format!("    let number_of_the_line = {i};\n"));
    }
    file.push_str("}\n");
    let mut defs = vec![Def {
        kind: "function".into(),
        start: 1,
        end: 402,
    }];
    for i in 0..1500u32 {
        file.push_str(&format!("fn small_function_{i}() {{}}\n"));
        defs.push(Def {
            kind: "function".into(),
            start: 403 + i,
            end: 403 + i,
        });
    }
    let Shape::Folded {
        more: Some(more), ..
    } = shape("a.rs", &file, 1, 1902, &defs)
    else {
        panic!("no rest");
    };
    assert!(more > 403 && more < 1902, "{more}");
}

/// A container with functions folds its functions, a long table of a TOML file folds, and a file whose grammar gave no
/// definition is cut.
#[test]
fn containers_tables_and_files_without_definitions() {
    let (file, mut defs) = source();
    defs.insert(
        0,
        Def {
            kind: "impl".into(),
            start: 1,
            end: 453,
        },
    );
    assert!(matches!(
        shape("src/a.rs", &file, 4, 453, &defs),
        Shape::Folded { .. }
    ));
    assert!(matches!(shape("src/a.rs", &file, 1, 453, &[]), Shape::Full));
    let mut toml = String::from("[one]\n");
    for i in 0..400 {
        toml.push_str(&format!("key_number_{i} = \"a value of the table\"\n"));
    }
    toml.push_str("[two]\nkey = 1\n");
    let tables = [
        Def {
            kind: "table".into(),
            start: 1,
            end: 401,
        },
        Def {
            kind: "table".into(),
            start: 402,
            end: 403,
        },
    ];
    assert!(matches!(
        shape("a.toml", &toml, 1, 403, &tables),
        Shape::Folded { .. }
    ));
    let long: String = (0..3000).map(|i| format!("let line_{i} = 0;\n")).collect();
    assert!(matches!(shape("a.rs", &long, 1, 3000, &[]), Shape::Cut(_)));
}
