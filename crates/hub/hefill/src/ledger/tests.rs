//! test-pattern: pure (A). Ledger entries and file text in, the parts of a read out.

const MAIN: crate::handle::Checkout = crate::handle::Checkout::main();

use super::*;

/// A file of N lines, `line 1` to `line N`.
fn file(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

/// The entry for lines START to END of FILE, sent at CALL.
fn sent(file: &str, start: u32, end: u32, call: u64) -> Sent {
    let text = lines(file, start, end);
    Sent {
        handle: Handle::of("a.rs", None, &text, start, end),
        call,
        text: Some(text),
    }
}

#[test]
fn lines_are_cut_by_line_numbers() {
    let f = file(5);
    assert_eq!(lines(&f, 2, 3), "line 2\nline 3\n");
    assert_eq!(lines(&f, 5, 9), "line 5\n");
    assert_eq!(lines(&f, 6, 9), "");
    // a last line with no line end stays as it is
    assert_eq!(lines("a\nb", 2, 2), "b");
}

#[test]
fn an_unchanged_range_is_judged_unchanged_with_its_call() {
    let f = file(50);
    let l = [sent(&f, 1, 50, 3)];
    let parts = judge(&l, "a.rs", 1, 50, &f, 5, 40);
    assert_eq!(
        parts,
        vec![Part {
            start: 1,
            end: 50,
            kind: Kind::Unchanged {
                call: 3,
                handle: l[0].handle.clone()
            }
        }]
    );
}

#[test]
fn a_range_of_another_file_or_none_is_new() {
    let f = file(10);
    let l = [sent(&f, 1, 10, 1)];
    for (ledger, path) in [(&l[..], "b.rs"), (&[][..], "a.rs")] {
        let parts = judge(ledger, path, 1, 10, &f, 2, 40);
        assert_eq!(
            parts,
            vec![Part {
                start: 1,
                end: 10,
                kind: Kind::New
            }]
        );
    }
    // the same file, with the ledger, is not new
    let same = judge(&l, "a.rs", 1, 10, &f, 2, 40);
    assert_eq!(same.len(), 1);
    assert!(
        matches!(same[0].kind, Kind::Unchanged { call: 1, .. }),
        "{same:?}"
    );
}

#[test]
fn a_changed_line_is_judged_changed_with_the_old_text() {
    let f = file(10);
    let l = [sent(&f, 1, 10, 1)];
    let now = f.replace("line 4\n", "line four\n");
    let parts = judge(&l, "a.rs", 1, 10, &now, 2, 40);
    assert_eq!(
        parts,
        vec![
            Part {
                start: 1,
                end: 3,
                kind: Kind::Unchanged {
                    call: 1,
                    handle: l[0].handle.clone()
                }
            },
            Part {
                start: 4,
                end: 4,
                kind: Kind::Changed {
                    call: 1,
                    old: l[0].handle.clone(),
                    old_text: "line 4\n".to_owned()
                }
            },
            Part {
                start: 5,
                end: 10,
                kind: Kind::Unchanged {
                    call: 1,
                    handle: l[0].handle.clone()
                }
            },
        ]
    );
}

#[test]
fn a_changed_range_whose_old_text_is_gone_answers_the_full_text() {
    let f = file(10);
    let mut entry = sent(&f, 1, 10, 1);
    entry.text = None;
    let now = f.replace("line 4\n", "line four\n");
    let parts = judge(&[entry.clone()], "a.rs", 1, 10, &now, 2, 40);
    assert_eq!(
        parts,
        vec![Part {
            start: 1,
            end: 10,
            kind: Kind::New
        }]
    );
    // the hash still proves a range that did not change, with no old text
    let parts = judge(&[entry], "a.rs", 1, 10, &f, 2, 40);
    assert!(matches!(
        parts[..],
        [Part {
            kind: Kind::Unchanged { .. },
            ..
        }]
    ));
}

#[test]
fn an_entry_past_seen_max_calls_is_new() {
    let f = file(10);
    let l = [sent(&f, 1, 10, 1)];
    // 2 calls since: inside the bound of 3; 3 calls since: expired
    assert!(matches!(
        judge(&l, "a.rs", 1, 10, &f, 3, 3)[..],
        [Part {
            kind: Kind::Unchanged { .. },
            ..
        }]
    ));
    assert!(matches!(
        judge(&l, "a.rs", 1, 10, &f, 4, 3)[..],
        [Part {
            kind: Kind::New,
            ..
        }]
    ));
}

#[test]
fn a_range_that_overlaps_in_part_answers_the_seen_part_unchanged_and_the_rest_in_full() {
    let f = file(100);
    let l = [sent(&f, 1, 50, 1)];
    let parts = judge(&l, "a.rs", 30, 80, &f, 2, 40);
    assert_eq!(
        parts,
        vec![
            Part {
                start: 30,
                end: 50,
                kind: Kind::Unchanged {
                    call: 1,
                    handle: l[0].handle.clone()
                }
            },
            Part {
                start: 51,
                end: 80,
                kind: Kind::New
            },
        ]
    );
}

#[test]
fn the_newest_entry_that_holds_a_line_answers_for_it() {
    let f = file(20);
    let old = sent(&f, 1, 20, 1);
    let now = f.replace("line 2\n", "line two\n");
    // the second read sent the changed file's lines 1 to 5
    let newer = sent(&now, 1, 5, 2);
    let parts = judge(&[old.clone(), newer.clone()], "a.rs", 1, 20, &now, 3, 40);
    assert_eq!(
        parts,
        vec![
            Part {
                start: 1,
                end: 5,
                kind: Kind::Unchanged {
                    call: 2,
                    handle: newer.handle
                }
            },
            Part {
                start: 6,
                end: 20,
                kind: Kind::Unchanged {
                    call: 1,
                    handle: old.handle
                }
            },
        ]
    );
}

#[test]
fn a_range_past_the_end_of_the_file_is_cut_to_it() {
    let f = file(10);
    let parts = judge(&[], "a.rs", 8, 40, &f, 1, 40);
    assert_eq!(
        parts,
        vec![Part {
            start: 8,
            end: 10,
            kind: Kind::New
        }]
    );
    assert!(judge(&[], "a.rs", 11, 40, &f, 1, 40).is_empty());
}

#[test]
fn every_unchanged_answer_names_the_fresh_read() {
    let h = Handle::of("a.rs", Some("alpha"), "x\n", 3, 42);
    let text = unchanged_text(3, 42, 7, &h, Some(&MAIN));
    assert!(text.starts_with("3-42 unchanged since call 7"), "{text}");
    assert!(text.contains(&h.text(&MAIN)), "{text}");
    assert!(text.ends_with("read fresh=true for the text"), "{text}");
    assert!(!text.contains('\n'));
}

#[test]
fn a_diff_has_one_minus_and_one_plus_for_one_changed_line() {
    let old = "a\nb\nc\n";
    let new = "a\nB\nc\n";
    let d = diff(old, new, 10);
    // line 11 of the file is the second line of the range
    assert_eq!(d, "@@ -11,1 +11,1 @@\n-b\n+B\n");
    assert_eq!(diff(old, old, 10), "");
}

#[test]
fn a_diff_of_an_added_and_a_removed_line_has_a_hunk_each() {
    let old = "a\nb\nc\nd\n";
    let new = "a\nb\nb2\nc\n";
    let d = diff(old, new, 1);
    assert_eq!(d, "@@ -3,0 +3,1 @@\n+b2\n@@ -4,1 +5,0 @@\n-d\n");
}

/// The library puts an insertion that it moved over a deletion one line too early: the numbers are counted here.
#[test]
fn a_diff_says_the_line_of_an_insertion_after_a_removed_line() {
    let d = diff("a\nb\n", "b\nb\na\n", 10);
    assert_eq!(d, "@@ -10,1 +10,0 @@\n-a\n@@ -12,0 +11,2 @@\n+b\n+a\n");
}
