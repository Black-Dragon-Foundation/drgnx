//! test-pattern: pure (A). A handle in, its text form out, and the other way.

use super::*;

fn sample() -> Handle {
    Handle::of("src/a.rs", Some("alpha"), "fn alpha() {}\n", 3, 42)
}

#[test]
fn a_handle_round_trips_through_its_text() {
    let h = sample();
    assert_eq!(Handle::parse(&h.fmt()), Some(h.clone()));
    let plain = Handle::of("docs/a b/c.md", None, "text\n", 1, 1);
    assert_eq!(Handle::parse(&plain.fmt()), Some(plain.clone()));
    // the text form is as the plan names it
    assert_eq!(
        h.fmt(),
        format!("H:src/a.rs#alpha:3-42@{}", h.hash),
        "a symbol handle"
    );
    assert_eq!(
        plain.fmt(),
        format!("H:docs/a b/c.md:1-1@{}", plain.hash),
        "a range handle"
    );
}

#[test]
fn a_path_with_a_colon_or_a_hash_round_trips() {
    let h = Handle::of("odd:dir/f#1.rs", Some("f"), "x\n", 5, 9);
    assert_eq!(Handle::parse(&h.fmt()), Some(h));
}

#[test]
fn a_handle_hash_changes_with_one_byte() {
    let a = Handle::of("f", None, "let x = 1;\n", 1, 1);
    let b = Handle::of("f", None, "let x = 2;\n", 1, 1);
    assert_ne!(a.hash, b.hash);
    assert_eq!(a.hash.len(), 12);
    assert!(a.hash.bytes().all(|c| c.is_ascii_hexdigit()));
    // the hash is of the text alone: the same text in another range or file has the same hash
    assert_eq!(a.hash, Handle::of("g", None, "let x = 1;\n", 7, 7).hash);
}

#[test]
fn a_text_that_is_no_handle_is_none() {
    for text in [
        "",
        "H:",
        "src/a.rs:3-4@0123456789ab",
        "H:src/a.rs:3-4",
        "H:src/a.rs:4-3@0123456789ab",
        "H:src/a.rs:0-3@0123456789ab",
        "H:src/a.rs:3-4@xyz",
        "H::3-4@0123456789ab",
    ] {
        assert_eq!(Handle::parse(text), None, "{text}");
    }
    // a well-formed text is a handle
    assert!(Handle::parse(&sample().fmt()).is_some());
}

mod cost;
mod place;

/// A window of fewer than three lines on a side, as an older hub made it, follows no move: it names where it stands now.
#[test]
fn a_short_window_names_a_moved_place_and_does_not_follow_it() {
    let was = "a\nb\nshown\nc\nd\n";
    let proof = format!(
        "{}.1.{}",
        line_hash("shown"),
        Index::new(was).rolling().window(2, 1, 1)
    );
    assert_eq!(Index::new(was).find(3, 3, &proof), Found::At(3));
    let moved = format!("top\n{was}");
    assert_eq!(Index::new(&moved).find(3, 3, &proof), Found::Near(4));
}
