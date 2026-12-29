//! test-pattern: pure (A). A handle in, its text form out, and the other way.

const MAIN: crate::handle::Checkout = crate::handle::Checkout::main();

use super::*;

fn sample() -> Handle {
    Handle::of("src/a.rs", Some("alpha"), "fn alpha() {}\n", 3, 42)
}

#[test]
fn a_handle_round_trips_through_its_text() {
    let h = sample();
    assert_eq!(Handle::parse(&h.text(&MAIN)), Some(h.clone()));
    let plain = Handle::of("docs/a b/c.md", None, "text\n", 1, 1);
    assert_eq!(Handle::parse(&plain.text(&MAIN)), Some(plain.clone()));
    // the text form is as the plan names it
    assert_eq!(
        h.text(&MAIN),
        format!("H:src/a.rs#alpha:3-42@{}", h.hash),
        "a symbol handle"
    );
    assert_eq!(
        plain.text(&MAIN),
        format!("H:docs/a b/c.md:1-1@{}", plain.hash),
        "a range handle"
    );
}

#[test]
fn a_path_with_a_colon_or_a_hash_round_trips() {
    let h = Handle::of("odd:dir/f#1.rs", Some("f"), "x\n", 5, 9);
    assert_eq!(Handle::parse(&h.text(&MAIN)), Some(h));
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
    assert!(Handle::parse(&sample().text(&MAIN)).is_some());
}

/// A window of three lines on each side has two equal halves: it is written once, and the form with both halves is
/// still read.
#[test]
fn a_window_of_three_lines_is_written_once_and_the_long_form_is_still_read() {
    let file = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    let proof = proof_of(file, 5, 5, "0123456789ab".to_owned());
    let (_, tail) = proof.split_once('.').expect("a place");
    let (k, window) = tail.split_once('.').expect("a window");
    assert_eq!((k, window.len()), ("3", 8), "{proof}");
    assert!(is_proof(&proof, 12), "{proof}");
    assert!(is_proof(&format!("{proof}{window}"), 12), "{proof}");
    assert_eq!(halves(window), halves(&format!("{window}{window}")));
}

mod cost;
mod place;

/// The proofs that a handle (12 hex) or a place (6 hex) can end in: the text's hash alone, with the window of its place,
/// and with no window that tells its place.
fn proofs(hex: &str) -> [String; 3] {
    [
        hex.to_owned(),
        format!("{hex}.3.c0553094c0553094"),
        format!("{hex}.0"),
    ]
}

#[test]
fn an_answer_of_a_linked_checkout_ends_a_handle_and_a_place_with_the_tag_after_the_whole_proof() {
    let tag = checkout_tag("/work/p/.claude/worktrees/w");
    let linked = Checkout::linked(tag.clone());
    for proof in proofs("3189a804665c") {
        let handle = Handle {
            path: "my docs/a.md".to_owned(),
            symbol: Some("impl Tool<Ctx> for Change".to_owned()),
            start: 1,
            end: 4,
            hash: proof,
        };
        let plain = handle.text(&MAIN);
        let said = handle.text(&linked);
        assert_eq!(said, format!("{plain}~{tag}"));
        assert_eq!(untagged(&said), (plain.as_str(), Some(tag.as_str())));
        assert_eq!(untagged(&plain), (plain.as_str(), None));
    }
    for proof in proofs("f7d8db") {
        let plain = MAIN.place("src/a.rs", 170, &proof);
        assert_eq!(plain, format!("src/a.rs:170@{proof}"));
        let said = linked.place("src/a.rs", 170, &proof);
        assert_eq!(said, format!("{plain}~{tag}"));
        assert_eq!(untagged(&said), (plain.as_str(), Some(tag.as_str())));
    }
}

#[test]
fn a_text_that_is_no_handle_or_place_has_no_tag_to_take() {
    for text in [
        "a@b.example",
        "src/a.rs:3@f7d8dbf7",
        "src/a.rs@f7d8db",
        "src/a.rs:x@f7d8db",
        "src/a.rs:1-4@3189a804665c",
        "a",
    ] {
        assert!(!is_proven(text), "{text}");
        let with = format!("{text}~4cae7738a7c2");
        assert_eq!(untagged(&with), (with.as_str(), None));
    }
}
