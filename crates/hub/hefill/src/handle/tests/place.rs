//! A handle names the place that was shown: repeated text never takes a change to another place.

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

/// The file NOW after the change of the whole of H to NEW, and whether it went in.
fn changed(now: &str, h: &Handle, new: &str) -> (String, bool) {
    let mut texts = BTreeMap::from([("a.rs".to_owned(), now.to_owned())]);
    let change = Change {
        at: Target::Handle(h.clone()),
        new: new.to_owned(),
    };
    let out = apply(&mut texts, &[change], &|_| None);
    let went = matches!(out[0], Outcome::In { .. });
    (texts.remove("a.rs").unwrap(), went)
}

/// Two blocks end with the same line. Lines added above put the other block's `}` at the number of the shown one.
#[test]
fn lines_added_above_a_repeated_line_take_the_change_with_the_shown_place() {
    let was = "fn a() {\n    x();\n    }\nfn b() {\n    y();\n    }\n";
    let h = shown(was, 6, 6);
    let now = "fn z() {\n    w();\n    }\nfn a() {\n    x();\n    }\nfn b() {\n    y();\n    }\n";
    let (after, _) = changed(now, &h, "    } // b\n");
    assert_eq!(
        after,
        "fn z() {\n    w();\n    }\nfn a() {\n    x();\n    }\nfn b() {\n    y();\n    } // b\n"
    );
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
    let was = "x\nmid\nx\n";
    for (n, want) in [
        (1, "new\n// top\nx\nmid\nx\n"),
        (3, "// top\nx\nmid\nnew\n"),
    ] {
        let h = shown(was, n, n);
        let now = format!("// top\n{was}");
        // the first line has a line above it now: its window is at the start of the file no longer
        let (after, went) = changed(&now, &h, "new\n");
        if n == 1 {
            assert!(!went, "{after}");
        } else {
            assert_eq!(after, want);
        }
        let (same, went) = changed(was, &h, "new\n");
        assert!(went, "line {n}: {same}");
    }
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
    let was = "x\n".repeat(100_000);
    let h = shown(&was, 50_000, 50_000);
    assert!(h.hash.ends_with(".0"), "{}", h.hash);
    assert_eq!(Handle::parse(&h.fmt()).as_ref(), Some(&h));
    let (after, went) = changed(&was, &h, "new\n");
    assert!(!went && after == was);
    let first = shown(&was, 1, 1);
    assert!(!first.hash.ends_with(".0"), "{}", first.hash);
    assert!(changed(&was, &first, "new\n").1);
}

/// A file of lines from a small alphabet, so that many are equal.
fn file() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(0u8..3, 1..14)
}

fn text(lines: &[u8]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

proptest! {
    /// Whatever happened to the file, a change that goes in replaces the text that was shown, with the lines around it
    /// that were shown, or text that stands at the shown numbers and nowhere else.
    #[test]
    fn a_change_goes_to_the_shown_text_or_nowhere(
        was in file(),
        at in any::<prop::sample::Index>(),
        edits in prop::collection::vec((any::<prop::sample::Index>(), prop::option::of(0u8..3)), 0..4),
    ) {
        let at = at.index(was.len());
        let h = shown(&text(&was), at as u32 + 1, at as u32 + 1);
        let mut now = was.clone();
        for (place, line) in edits {
            match line {
                Some(l) => now.insert(place.index(now.len() + 1), l),
                None if now.len() > 1 => {
                    now.remove(place.index(now.len()));
                }
                None => {}
            }
        }
        let (after, went) = changed(&text(&now), &h, "new\n");
        if went {
            let to = after.lines().position(|l| l == "new").unwrap();
            prop_assert_eq!(now[to], was[at]);
            let around = |f: &[u8], i: usize| (i.checked_sub(1).map(|p| f[p]), f.get(i + 1).copied());
            let surroundings = around(&now, to) == around(&was, at);
            let only = now.iter().filter(|&&l| l == was[at]).count() == 1;
            prop_assert!(surroundings || (only && to == at), "{:?} -> {:?} at {}", was, now, to);
        } else {
            prop_assert_eq!(after, text(&now));
        }
    }

    /// A handle of a file that did not change goes in where it was shown.
    #[test]
    fn a_handle_of_an_unchanged_file_holds(was in file(), at in any::<prop::sample::Index>()) {
        let at = at.index(was.len());
        let h = shown(&text(&was), at as u32 + 1, at as u32 + 1);
        let (after, went) = changed(&text(&was), &h, "new\n");
        prop_assert!(went);
        prop_assert_eq!(after.lines().position(|l| l == "new"), Some(at));
    }
}
