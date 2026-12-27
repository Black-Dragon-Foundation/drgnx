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
fn a_tag_goes_after_the_whole_proof_of_each_handle_and_place() {
    const TAG: &str = "4cae7738a7c2";
    let heads = [
        ("H:docs/guide/projects.md:1-4@", "3189a804665c"),
        (
            "H:src/a.rs#impl Tool<Ctx> for Change:10-20@",
            "3189a804665c",
        ),
        ("H:my docs/a.md:1-1@", "3189a804665c"),
        ("crates/hub/vor/src/frame.rs:170@", "f7d8db"),
        ("src/a.rs:3-9@", "f7d8db"),
    ];
    // what stands directly after a handle in an answer: nothing, a sentence end, a quote, a colon before the line
    let tails = [
        "",
        ".",
        ". Read it again",
        "\"",
        "'",
        "`",
        ": fn x()",
        ", and",
        ")",
        "\\n",
    ];
    for (head, hex) in heads {
        for proof in proofs(hex) {
            let plain = format!("{head}{proof}");
            let tagged_form = format!("{plain}~{TAG}");
            assert!(is_proven(&plain), "{plain}");
            assert_eq!(
                untagged(&tagged_form),
                (plain.as_str(), Some(TAG)),
                "{plain}"
            );
            assert_eq!(untagged(&plain), (plain.as_str(), None));
            for tail in tails {
                let text = format!("in {plain}{tail}");
                let want = format!("in {tagged_form}{tail}");
                assert_eq!(tagged(&text, TAG), want, "{text:?}");
                // a second pass adds nothing
                assert_eq!(tagged(&want, TAG), want);
            }
        }
    }
}

#[test]
fn a_text_that_is_no_handle_or_place_takes_no_tag() {
    for text in [
        "a@b.example",
        "src/a.rs:3@f7d8dbf7",
        "src/a.rs@f7d8db",
        "src/a.rs:x@f7d8db",
        "src/a.rs:1-4@3189a804665c",
        "git@github.com:org/repo",
        "@3189a804665c",
    ] {
        assert_eq!(tagged(text, "4cae7738a7c2"), text);
        assert!(!is_proven(text), "{text}");
    }
    assert_eq!(untagged("a~4cae7738a7c2"), ("a~4cae7738a7c2", None));
}

#[test]
fn a_checkouts_tag_has_the_length_that_untagged_takes() {
    let tag = checkout_tag("/work/p/.claude/worktrees/w");
    let tagged_form = format!("src/a.rs:1@f7d8db~{tag}");
    assert_eq!(untagged(&tagged_form).1, Some(tag.as_str()));
}
