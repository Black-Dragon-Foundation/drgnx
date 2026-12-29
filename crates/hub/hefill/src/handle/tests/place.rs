//! A handle names the place that was shown: repeated text never takes a change to another place.

const MAIN: crate::handle::Checkout = crate::handle::Checkout::main();

use std::collections::BTreeMap;

use proptest::prelude::*;

use crate::apply::{Change, Outcome, Target, apply};
use crate::handle::Handle;
use crate::read::handle_of;

/// The handle that a read of the lines START to END of FILE gives.
fn shown(file: &str, start: u32, end: u32) -> Handle {
    let target = crate::read::Target {
        path: "a.rs".to_owned(),
        symbol: None,
        start,
        end,
    };
    handle_of(&target, file)
}

/// The file NOW after the change of the whole of H to NEW, and what became of the change.
fn outcome(now: &str, h: &Handle, new: &str) -> (String, Outcome) {
    let mut texts = BTreeMap::from([("a.rs".to_owned(), now.to_owned())]);
    let change = Change {
        at: Target::Handle(h.clone()),
        new: new.to_owned(),
    };
    let mut out = apply(&mut texts, &[change], &|_| None);
    (texts.remove("a.rs").unwrap(), out.remove(0))
}

/// The file NOW after the change of the whole of H to NEW, and whether it went in.
fn changed(now: &str, h: &Handle, new: &str) -> (String, bool) {
    let (after, out) = outcome(now, h, new);
    (after, matches!(out, Outcome::In { .. }))
}

/// Two blocks end with the same line. Lines added above put the other block's `}` at the number of the shown one, and
/// the shown window stands lower: in doubt, and nothing is written.
#[test]
fn lines_added_above_a_repeated_line_are_in_doubt() {
    let was = "fn a() {\n    x();\n    }\nfn b() {\n    y();\n    }\n";
    let h = shown(was, 6, 6);
    let now = "fn z() {\n    w();\n    }\nfn a() {\n    x();\n    }\nfn b() {\n    y();\n    }\n";
    let (same, out) = outcome(now, &h, "    } // b\n");
    assert_eq!(same, now);
    assert!(matches!(out, Outcome::Refused { .. }), "{out:?}");
    // a read of the shown place as it is now takes the change there
    let (after, went) = changed(now, &shown(now, 9, 9), "    } // b\n");
    assert!(went && after.ends_with("    y();\n    } // b\n"), "{after}");
}

const BLOCK: &str = "a\nb\nc\nshown();\nd\ne\nf\n";

/// Text that stands once and moved is followed, and the answer says so with the new lines and their numbers.
#[test]
fn a_followed_move_says_both_places_and_shows_the_new_lines() {
    let h = shown(BLOCK, 4, 4);
    let now = format!("top\n{BLOCK}");
    let (after, out) = outcome(&format!("0\n1\n2\n{now}"), &h, "new();\n");
    let said = out.line(&MAIN);
    assert!(
        said.starts_with("in H:")
            && said
                .lines()
                .next()
                .unwrap()
                .contains("moved: lines 4-4 are now 8-8"),
        "{said}"
    );
    assert!(
        said.lines()
            .any(|l| l.ends_with("new();") && l.contains('8')),
        "{said}"
    );
    assert!(after.contains("new();"), "{after}");
}

/// A neighbour changed, and a copy of the old block stands lower: the text is where it was shown, so the copy is not
/// taken.
#[test]
fn a_copy_of_the_old_block_does_not_take_the_change_from_the_shown_line() {
    let h = shown(BLOCK, 4, 4);
    let edited = BLOCK.replace("b\n", "B\n");
    let now = format!("{edited}{BLOCK}");
    let (same, went) = changed(&now, &h, "new();\n");
    assert!(!went && same == now, "{same}");
}

/// The same with the shown line moved: neither the copy nor the line takes the change.
#[test]
fn a_copy_of_the_old_block_does_not_take_the_change_from_a_moved_line() {
    let h = shown(BLOCK, 4, 4);
    let edited = BLOCK.replace("b\n", "B\n");
    let now = format!("top\n{edited}{BLOCK}");
    let (same, went) = changed(&now, &h, "new();\n");
    assert!(!went && same == now, "{same}");
}

/// The line that was shown once is removed there and written in another function.
#[test]
fn text_that_left_its_place_for_another_one_is_not_followed() {
    let was = "fn a() {\n    foo();\n}\nfn b() {\n    bar();\n}\n";
    let h = shown(was, 2, 2);
    let now = "fn a() {\n}\nfn b() {\n    bar();\n    foo();\n}\n";
    let (after, went) = changed(now, &h, "    gone();\n");
    assert!(!went, "{after}");
    assert_eq!(after, now);
}

#[test]
fn the_first_and_the_last_line_of_a_file_are_places_of_their_own() {
    let was = "x\n1\n2\n3\n4\nmid\n5\n6\n7\n8\ny\n";
    for n in [1, 11] {
        let h = shown(was, n, n);
        let (same, went) = changed(was, &h, "new\n");
        assert!(went, "line {n}: {same}");
    }
    // the window of the last line does not reach the start of the file: a line added there moves it
    let (after, went) = changed(&format!("// top\n{was}"), &shown(was, 11, 11), "new\n");
    assert!(went && after.ends_with("8\nnew\n"), "{after}");
    // the first line has a line above it now: its window is at the start of the file no longer
    let (after, went) = changed(&format!("// top\n{was}"), &shown(was, 1, 1), "new\n");
    assert!(!went, "{after}");
}

/// A neighbour changed and the text stayed at its numbers, in one place: the handle holds. Twice in the file: it does not.
#[test]
fn a_changed_neighbour_keeps_a_handle_only_of_text_that_is_nowhere_else() {
    let h = shown("a\nfoo();\nb\n", 2, 2);
    let (after, went) = changed("A\nfoo();\nb\n", &h, "bar();\n");
    assert!(went, "{after}");
    assert_eq!(after, "A\nbar();\nb\n");
    let (after, went) = changed("A\nfoo();\nb\nfoo();\n", &h, "bar();\n");
    assert!(!went, "{after}");
}

/// Equal lines only: with a line that is not one of them added above, no line is known to be the shown one.
#[test]
fn a_file_of_equal_lines_refuses_what_is_not_certain() {
    let was = "x\n".repeat(10);
    let h = shown(&was, 5, 5);
    let (same, went) = changed(&was, &h, "new\n");
    assert!(went, "{same}");
    let now = format!("y\n{was}");
    let (after, went) = changed(&now, &h, "new\n");
    assert!(!went, "{after}");
}

/// A long run of equal lines, as a lock file or a log has: a line in it has no window, its handle says so and no change
/// takes it; a line by an end of the file has one.
#[test]
fn a_line_deep_in_a_run_of_equal_lines_names_no_place() {
    let was = "x\n".repeat(10_000);
    let h = shown(&was, 5_000, 5_000);
    assert!(h.hash.ends_with(".0"), "{}", h.hash);
    assert_eq!(Handle::parse(&h.text(&MAIN)).as_ref(), Some(&h));
    let (after, went) = changed(&was, &h, "new\n");
    assert!(!went && after == was);
    let first = shown(&was, 1, 1);
    assert!(!first.hash.ends_with(".0"), "{}", first.hash);
    assert!(changed(&was, &first, "new\n").1);
}

/// A line of the model: the line that it is, and its text.
type Line = (u32, u8);

#[derive(Clone, Debug)]
enum Edit {
    Insert(prop::sample::Index, u8),
    Remove(prop::sample::Index),
    /// The line at the place gets other text: it is another line.
    Change(prop::sample::Index, u8),
    /// A copy of some lines, put at another place.
    Copy(prop::sample::Index, usize, prop::sample::Index),
}

fn edit() -> impl Strategy<Value = Edit> {
    let i = any::<prop::sample::Index>;
    prop_oneof![
        (i(), 0u8..5).prop_map(|(a, t)| Edit::Insert(a, t)),
        i().prop_map(Edit::Remove),
        (i(), 0u8..5).prop_map(|(a, t)| Edit::Change(a, t)),
        (i(), 1..12usize, i()).prop_map(|(a, n, b)| Edit::Copy(a, n, b)),
    ]
}

/// The lines after the edits EDITS of the lines WAS.
fn after_edits(was: &[Line], edits: &[Edit]) -> Vec<Line> {
    let mut now = was.to_vec();
    let mut next = was.len() as u32;
    let mut new = |t: u8| {
        next += 1;
        (next, t)
    };
    for edit in edits {
        match edit {
            Edit::Insert(at, t) => now.insert(at.index(now.len() + 1), new(*t)),
            Edit::Remove(at) if now.len() > 1 => {
                now.remove(at.index(now.len()));
            }
            Edit::Change(at, t) if !now.is_empty() => {
                let at = at.index(now.len());
                if now[at].1 != *t {
                    now[at] = new(*t);
                }
            }
            Edit::Copy(from, n, to) if !now.is_empty() => {
                let from = from.index(now.len());
                let block: Vec<Line> = now[from..(from + n).min(now.len())]
                    .iter()
                    .map(|l| new(l.1))
                    .collect();
                let to = to.index(now.len() + 1);
                now.splice(to..to, block);
            }
            _ => {}
        }
    }
    now
}

fn text(lines: &[Line]) -> String {
    lines.iter().map(|l| format!("{}\n", l.1)).collect()
}

fn texts(lines: &[Line]) -> Vec<u8> {
    lines.iter().map(|l| l.1).collect()
}

/// The texts of the lines of the window of the range of LEN lines at AT: the lines before, and the range with those after.
fn window(lines: &[Line], at: usize, len: usize, k: usize) -> (Vec<u8>, Vec<u8>) {
    let lo = at.saturating_sub(k);
    let hi = (at + len + k).min(lines.len());
    (texts(&lines[lo..at]), texts(&lines[at..hi]))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// Whatever happened to the file, a change that goes in replaces the lines that were shown. Three cases besides:
    /// - the shown lines are no longer there (changed or removed), and their text is once in the file at the same number,
    ///   or a copy of the whole window stands elsewhere and the text is nowhere else;
    /// - the shown lines moved, and the shown numbers still read as they were shown, window and all (equal lines or a copy
    ///   of the block came or went before them): no text tells which of the lines was shown;
    /// - the shown lines are gone, and a copy of the whole window stands at their numbers, with the text elsewhere too:
    ///   the same, no text tells.
    #[test]
    fn a_change_goes_to_the_shown_lines_or_nowhere(
        was in prop::collection::vec(0u8..5, 1..20),
        at in any::<prop::sample::Index>(),
        len in 1..4usize,
        edits in prop::collection::vec(edit(), 0..5),
    ) {
        let was: Vec<Line> = was.into_iter().enumerate().map(|(i, t)| (i as u32, t)).collect();
        let len = len.min(was.len());
        let at = at.index(was.len() - len + 1);
        let h = shown(&text(&was), at as u32 + 1, (at + len) as u32);
        let now = after_edits(&was, &edits);
        let (after, went) = changed(&text(&now), &h, "new\n");
        if !went {
            prop_assert_eq!(after, text(&now));
            return Ok(());
        }
        let to = after.lines().position(|l| l == "new").unwrap();
        prop_assert_eq!(texts(&now[to..to + len]), texts(&was[at..at + len]));
        let ids = |l: &[Line]| l.iter().map(|l| l.0).collect::<Vec<_>>();
        let shown_ids = ids(&was[at..at + len]);
        let k: usize = h.hash.split('.').nth(1).unwrap().parse().unwrap();
        let copied = window(&now, to, len, k) == window(&was, at, len, k);
        let intact = now.windows(len).position(|w| ids(w) == shown_ids);
        if let Some(there) = intact {
            prop_assert!(
                to == there || (to == at && copied),
                "{:?} -> {:?}, {} lines at {} to {}", was, now, len, at, to
            );
            return Ok(());
        }
        let alone = now.windows(len).filter(|w| texts(w) == texts(&was[at..at + len])).count() == 1;
        prop_assert!(
            (to == at && (alone || copied)) || (to != at && alone && copied),
            "{:?} -> {:?}, {} lines at {} to {}", was, now, len, at, to
        );
    }

    /// A handle of a file that did not change goes in where it was shown.
    #[test]
    fn a_handle_of_an_unchanged_file_holds(was in prop::collection::vec(0u8..3, 1..14), at in any::<prop::sample::Index>()) {
        let was: Vec<Line> = was.into_iter().enumerate().map(|(i, t)| (i as u32, t)).collect();
        let at = at.index(was.len());
        let h = shown(&text(&was), at as u32 + 1, at as u32 + 1);
        let (after, went) = changed(&text(&was), &h, "new\n");
        prop_assert!(went);
        prop_assert_eq!(after.lines().position(|l| l == "new"), Some(at));
    }
}

// --- a handle in an answer stands beside the text that it names ---

/// Whether SAID shows the line with number N and the text TEXT.
fn shows(said: &str, n: u32, text: &str) -> bool {
    said.lines().any(|l| {
        l.ends_with(text)
            && l.split(|c: char| !c.is_ascii_digit())
                .any(|d| d == n.to_string())
    })
}

#[test]
fn a_refused_stale_handle_shows_the_lines_that_its_current_handle_names() {
    let h = shown(BLOCK, 4, 4);
    let now = BLOCK.replace("shown();", "other();");
    let (_, out) = outcome(&now, &h, "new();\n");
    let said = out.line(&MAIN);
    assert!(said.contains("current H:a.rs:4-4"), "{said}");
    assert!(shows(&said, 4, "other();"), "{said}");
}

#[test]
fn a_doubt_names_the_other_place_of_the_window_and_shows_it() {
    let h = shown(BLOCK, 4, 4);
    let edited = BLOCK.replace("b\n", "B\n");
    let now = format!("{edited}{BLOCK}");
    let (same, out) = outcome(&now, &h, "new();\n");
    assert_eq!(same, now);
    let said = out.line(&MAIN);
    assert!(said.contains("current H:a.rs:11-11"), "{said}");
    assert!(shows(&said, 11, "shown();"), "{said}");
}

#[test]
fn a_change_of_text_that_stands_elsewhere_shows_what_it_replaced() {
    let was = "x\none\nx\n";
    let (after, out) = outcome(was, &shown(was, 1, 1), "new\n");
    assert_eq!(after, "new\none\nx\n");
    let said = out.line(&MAIN);
    assert!(said.contains("replaced"), "{said}");
    assert!(shows(&said, 1, "x"), "{said}");
    // text that stands once needs no second look
    let (_, out) = outcome(was, &shown(was, 2, 2), "new\n");
    assert!(!out.line(&MAIN).contains("replaced"), "{}", out.line(&MAIN));
}

/// A refusal of a long range: each line that its handle names is in the answer, and the lines that changed are first
/// when the hub has the text that was sent.
#[test]
fn a_refusal_of_a_long_range_gives_a_handle_of_the_shown_lines_only() {
    let was: String = (1..=90).map(|i| format!("line {i}\n")).collect();
    let h = shown(&was, 1, 90);
    let now = was.replace("line 85\n", "user\n");
    let lines: Vec<&str> = now.lines().collect();
    for old in [None, Some(was.clone())] {
        let mut texts = BTreeMap::from([("a.rs".to_owned(), now.clone())]);
        let change = Change {
            at: Target::Handle(h.clone()),
            new: "new\n".to_owned(),
        };
        let out = apply(&mut texts, &[change], &|_| old.clone()).remove(0);
        let said = out.line(&MAIN);
        let Outcome::Refused {
            current: Some(current),
            ..
        } = out
        else {
            panic!("{said}");
        };
        for n in current.start..=current.end {
            assert!(shows(&said, n, lines[n as usize - 1]), "{n}: {said}");
        }
        if old.is_some() {
            assert!((current.start..=current.end).contains(&85), "{said}");
        }
    }
}

#[test]
fn a_followed_move_shows_what_it_replaced() {
    let h = shown(BLOCK, 4, 4);
    let (_, out) = outcome(&format!("top\n{BLOCK}"), &h, "new();\n");
    let said = out.line(&MAIN);
    assert!(said.contains("replaced"), "{said}");
    assert!(shows(&said, 5, "shown();"), "{said}");
}
