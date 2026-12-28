//! The line diff and the three-way merge models: hunks, clean and conflicting regions, the diff3 markers, and the edits
//! that settle a conflict.
//!
//! test-pattern: pure (D) over strings; an edit is applied to a string and the text compared.

use hlidskjalf::compare::{Hunk, compare, compare_within};
use hlidskjalf::merge3::{Region, Side, conflicts, merge3, merge3_within, take};
use vefr::Edit;

/// An ASCII text with the edit applied (a char is a byte).
fn apply(text: &str, e: &Edit) -> String {
    let mut s = text.to_string();
    s.replace_range(e.at..e.at + e.del, &e.ins);
    s
}

const BASE: &str = "a\nb\nc\n";
const CONFLICT: &str = "a\n<<<<<<< ours\nO\n||||||| base\nb\n=======\nT\n>>>>>>> theirs\nc\n";

#[test]
fn compare_of_equal_texts_has_no_hunk() {
    assert_eq!(compare(BASE, BASE), Vec::<Hunk>::new());
    assert_eq!(compare("", ""), Vec::<Hunk>::new());
}

#[test]
fn compare_finds_an_inserted_and_a_deleted_line() {
    let got = compare("a\nb\nc\nd\n", "a\nb\nX\nc\n");
    assert_eq!(
        got,
        vec![Hunk { a: 2..2, b: 2..3 }, Hunk { a: 3..4, b: 4..4 }]
    );
}

/// The text that HUNKS make of A, with the lines of B.
fn after(a: &str, b: &str, hunks: &[Hunk]) -> String {
    let (al, bl): (Vec<&str>, Vec<&str>) = (
        a.split_inclusive('\n').collect(),
        b.split_inclusive('\n').collect(),
    );
    let mut out = String::new();
    let mut at = 0;
    for h in hunks {
        assert!(h.a.start > at || at == 0, "two hunks touch: {hunks:?}");
        out.push_str(&al[at..h.a.start].concat());
        out.push_str(&bl[h.b.clone()].concat());
        at = h.a.end;
    }
    out.push_str(&al[at..].concat());
    out
}

#[test]
fn a_large_text_that_is_all_new_is_one_hunk_and_costs_one_pass() {
    // a search for the shortest script looks at 10^10 places here
    let many = 200_000;
    let same = "the same line\n".repeat(many);
    let got = compare(&same, "short\n");
    assert_eq!(
        got,
        [Hunk {
            a: 0..many,
            b: 0..1
        }]
    );
    let new: String = (0..many).map(|n| format!("line {n}\n")).collect();
    let got = compare(&same, &new);
    assert_eq!(
        got,
        [Hunk {
            a: 0..many,
            b: 0..many
        }]
    );
    // the base of a merge too
    let m = merge3(&same, &same, &new);
    assert!(m.result == new, "the file's text comes in");
}

#[test]
fn lines_in_another_order_still_give_hunks_that_make_the_text() {
    let lines: Vec<String> = (0..60_000).map(|n| format!("line {n}\n")).collect();
    let a = lines.concat();
    let b: String = lines.iter().rev().map(String::as_str).collect();
    let got = compare(&a, &b);
    assert!(after(&a, &b, &got) == b);
    // a carriage return ends no line
    let (a, b) = ("one\rtwo\nthree\n", "one\rTWO\nthree\n");
    assert_eq!(compare(a, b), [Hunk { a: 0..1, b: 0..1 }]);
}

/// Every text of at most LINES lines of the words `a`, `b` and `c`.
fn texts(lines: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut from = 0;
    for _ in 0..lines {
        let end = out.len();
        for i in from..end {
            for word in ["a\n", "b\n", "c\n"] {
                let longer = format!("{}{word}", out[i]);
                out.push(longer);
            }
        }
        from = end;
    }
    out
}

#[test]
fn the_hunks_have_no_more_lines_than_the_shortest_script() {
    let changed = |hunks: &[Hunk]| -> usize { hunks.iter().map(|h| h.a.len() + h.b.len()).sum() };
    let all = texts(5);
    for a in &all {
        for b in &all {
            let got = compare(a, b);
            assert_eq!(after(a, b, &got), *b, "{a:?} to {b:?}: {got:?}");
            let diff = similar::TextDiff::from_lines(a.as_str(), b.as_str());
            let least = diff.iter_all_changes();
            let least = least.filter(|c| c.tag() != similar::ChangeTag::Equal);
            assert_eq!(changed(&got), least.count(), "{a:?} to {b:?}: {got:?}");
        }
    }
}

#[test]
fn a_search_that_comes_to_its_bound_gives_one_coarse_hunk_and_a_merge_asks() {
    let base = "top\n1\n2\n3\n4\n5\nend\n";
    // the lines go the other way round: one of them stays
    let turned = "top\n5\n4\n3\n2\n1\nend\n";
    let whole = compare_within(base, turned, 1_000);
    assert!(!whole.coarse);
    assert_eq!(whole.hunks.len(), 2);
    let short = compare_within(base, turned, 10);
    assert!(short.coarse);
    assert_eq!(
        short.hunks,
        [Hunk { a: 1..6, b: 1..6 }],
        "what is the same at the ends stays"
    );
    assert_eq!(short, compare_within(base, turned, 10), "no clock");
    assert_eq!(after(base, turned, &short.hunks), turned);
    // the user changed a line that is in the coarse hunk: a question, not a merge
    let mine = base.replace('3', "mine");
    let asks = merge3_within(base, &mine, turned, 10);
    assert!(asks.coarse);
    assert!(
        asks.regions
            .iter()
            .any(|r| matches!(r, Region::Conflict { .. }))
    );
    // and a change that is outside of it still comes together
    let apart = merge3_within(
        &format!("first\nsecond\n{base}"),
        &format!("FIRST\nsecond\n{base}"),
        &format!("first\nsecond\n{turned}"),
        10,
    );
    assert!(apart.coarse);
    assert_eq!(apart.result, format!("FIRST\nsecond\n{turned}"));
}

#[test]
fn merge3_takes_a_change_on_one_side_cleanly() {
    let changed = "a\nB\nc\n";
    let m = merge3(BASE, changed, BASE);
    assert_eq!(m.result, changed);
    assert_eq!(
        m.regions,
        vec![
            Region::Same { base: 0..1 },
            Region::Clean {
                from: Side::Ours,
                base: 1..2,
                ours: 1..2,
                theirs: 1..2
            },
            Region::Same { base: 2..3 },
        ]
    );
    let t = merge3(BASE, BASE, changed);
    assert_eq!(t.result, changed);
    assert!(matches!(
        t.regions[1],
        Region::Clean {
            from: Side::Theirs,
            ..
        }
    ));
}

#[test]
fn merge3_of_the_same_change_on_both_sides_is_clean() {
    let changed = "a\nB\nc\n";
    let m = merge3(BASE, changed, changed);
    assert_eq!(m.result, changed);
    assert!(matches!(
        m.regions[1],
        Region::Clean {
            from: Side::Both,
            ..
        }
    ));
}

#[test]
fn merge3_of_different_changes_to_one_line_is_one_conflict_with_markers() {
    let m = merge3(BASE, "a\nO\nc\n", "a\nT\nc\n");
    assert_eq!(m.result, CONFLICT);
    let conflicting: Vec<_> = m
        .regions
        .iter()
        .filter(|r| matches!(r, Region::Conflict { .. }))
        .collect();
    assert_eq!(
        conflicting,
        vec![&Region::Conflict {
            base: 1..2,
            ours: 1..2,
            theirs: 1..2
        }]
    );
}

#[test]
fn conflicts_finds_each_marker_region_after_an_edit_above_it() {
    let two = merge3("a\nb\nc\nd\ne\n", "a\nO\nc\nO2\ne\n", "a\nT\nc\nT2\ne\n").result;
    let before = conflicts(&two);
    assert_eq!(before.len(), 2);
    let edited = format!("new\n{two}");
    let after = conflicts(&edited);
    assert_eq!(
        after,
        before
            .iter()
            .map(|r| r.start + 4..r.end + 4)
            .collect::<Vec<_>>()
    );
    for r in after {
        let s = &edited[r];
        assert!(s.starts_with("<<<<<<<"), "{s:?}");
        assert!(s.ends_with(">>>>>>> theirs\n"), "{s:?}");
    }
}

#[test]
fn take_ours_gives_one_edit_that_leaves_only_ours() {
    let e = take(CONFLICT, 0, Side::Ours).expect("a conflict");
    let text = apply(CONFLICT, &e);
    assert_eq!(text, "a\nO\nc\n");
    assert!(conflicts(&text).is_empty());
}

#[test]
fn take_both_keeps_ours_then_theirs() {
    let e = take(CONFLICT, 0, Side::Both).expect("a conflict");
    assert_eq!(apply(CONFLICT, &e), "a\nO\nT\nc\n");
}

#[test]
fn take_of_a_conflict_whose_markers_are_gone_is_refused() {
    let err = take("a\nO\nc\n", 0, Side::Ours).expect_err("no markers");
    assert_eq!(err.kind(), villa::Kind::Refused);
    let err = take(CONFLICT, 1, Side::Ours).expect_err("no second conflict");
    assert_eq!(err.kind(), villa::Kind::Refused);
}
