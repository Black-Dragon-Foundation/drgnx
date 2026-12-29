//! The stamp: what is written, what is refused, and what a binary nobody stamped says.

use super::*;

/// An image like a binary: bytes, the block, bytes.
fn image() -> Vec<u8> {
    let mut v = b"\x7fELF-some-code-".to_vec();
    // the binary's own block, never a second constant: the test of "once" counts the binary
    v.extend_from_slice(&STAMP);
    v.extend_from_slice(b"-more-data");
    v
}

/// [D] pure: a stamped image reads back the three values, and the bytes around the block are as they were.
#[test]
fn a_stamped_image_reads_back_its_three_values_and_nothing_else_changed() {
    let mut v = image();
    let before = v.clone();
    patch(&mut v, "0123abcd", "1797634495", "/work/tree").unwrap();
    let f = read(&v).unwrap();
    assert_eq!(f.commit.as_deref(), Some("0123abcd"));
    assert_eq!(f.build_id.as_deref(), Some("1797634495"));
    assert_eq!(f.checkout, "/work/tree");
    assert_eq!(v.len(), before.len());
    let at = places(&v)[0];
    assert_eq!(v[..at], before[..at]);
    assert_eq!(v[at + TOTAL..], before[at + TOTAL..]);
    // a second stamp replaces the first: a shorter value leaves nothing of the longer one
    patch(&mut v, "ff", "9", "").unwrap();
    let f = read(&v).unwrap();
    assert_eq!(f.commit.as_deref(), Some("ff"));
    assert_eq!(f.build_id.as_deref(), Some("9"));
    assert_eq!(f.checkout, "");
}

/// [D] pure: an image that was never stamped has no commit and no build id (the binary then says `unknown` and keeps the
/// compile-time id), never bytes of something else.
#[test]
fn an_image_nobody_stamped_has_no_values() {
    let f = read(&image()).unwrap();
    assert_eq!(f, Fields::default());
}

/// [D] pure: no marker, or the marker twice, is refused and the image is as it was.
#[test]
fn the_patch_refuses_unless_the_marker_occurs_exactly_once() {
    let mut none = b"no block in this file at all".to_vec();
    let before = none.clone();
    assert_eq!(patch(&mut none, "a", "1", ""), Err(StampError::NoMarker));
    assert_eq!(none, before);
    let mut twice = image();
    twice.extend_from_slice(&STAMP);
    let before = twice.clone();
    assert_eq!(
        patch(&mut twice, "a", "1", ""),
        Err(StampError::ManyMarkers(2))
    );
    assert_eq!(
        twice, before,
        "nothing is written when the place is not known"
    );
}

/// [D] pure: a value longer than its field, or an image that ends inside the block, is refused and nothing is written, not
/// a part of the stamp either.
#[test]
fn the_patch_refuses_a_value_that_does_not_fit_and_a_block_that_is_cut() {
    let mut v = image();
    let before = v.clone();
    let long = "x".repeat(COMMIT_LEN + 1);
    assert_eq!(
        patch(&mut v, &long, "1", "/ok"),
        Err(StampError::TooLong {
            field: "commit",
            len: COMMIT_LEN + 1,
            max: COMMIT_LEN
        })
    );
    assert_eq!(v, before);
    let too_long_id = "9".repeat(BUILD_ID_LEN + 1);
    assert!(matches!(
        patch(&mut v, "a", &too_long_id, ""),
        Err(StampError::TooLong {
            field: "build id",
            ..
        })
    ));
    assert_eq!(v, before);
    let mut cut = image();
    let at = places(&cut)[0];
    cut.truncate(at + TOTAL - 1);
    let before = cut.clone();
    assert_eq!(patch(&mut cut, "a", "1", ""), Err(StampError::Truncated));
    assert_eq!(cut, before);
    // a value of exactly the field's length fits
    let mut v = image();
    patch(
        &mut v,
        &"c".repeat(COMMIT_LEN),
        "1",
        &"p".repeat(CHECKOUT_LEN),
    )
    .unwrap();
    assert_eq!(read(&v).unwrap().commit.map(|c| c.len()), Some(COMMIT_LEN));
}

/// [D] pure: this test binary was never stamped: it says commit `unknown`, no stamped build id and no checkout, and the
/// block that holds that is in the binary exactly once.
#[test]
fn a_binary_that_was_never_stamped_says_unknown() {
    assert_eq!(commit(), "unknown");
    assert_eq!(build_id(), None);
    assert_eq!(checkout(), "");
    saman::entry(|b| {
        let me = eitri::fs::read(b, std::env::current_exe().unwrap()).unwrap();
        assert_eq!(places(&me).len(), 1, "the marker is in a binary once");
    })
    .unwrap();
}

/// [D] the command writes DST, keeps SRC, and refuses (exit 1, no DST) an image with no marker.
#[test]
fn the_command_writes_a_copy_and_refuses_a_file_without_the_block() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("drgnx");
        let dst = d.path().join("stamped");
        eitri::fs::write(b, &src, image()).unwrap();
        assert_eq!(run(b, &src, &dst, "abc", "42", "/w"), 0);
        let f = read(&eitri::fs::read(b, &dst).unwrap()).unwrap();
        assert_eq!(f.commit.as_deref(), Some("abc"));
        assert_eq!(
            read(&eitri::fs::read(b, &src).unwrap()).unwrap(),
            Fields::default()
        );
        let bad = d.path().join("plain");
        let out = d.path().join("never");
        eitri::fs::write(b, &bad, b"no block").unwrap();
        assert_eq!(run(b, &bad, &out, "abc", "42", ""), 1);
        assert!(!eitri::fs::present(b, &out));
    })
    .unwrap();
}

/// [D] pure: a program may be larger than the limit of a text file. The hub's program was 267 MB on 2026-12-29, 1 MB under
/// that limit; the test holds the room to twice the size it had then.
#[test]
fn a_program_may_be_larger_than_a_text_file() {
    const {
        assert!(PROGRAM_MAX > eitri::fs::MAX_TEXT);
        assert!(PROGRAM_MAX >= 2 * 267_405_584);
    }
}
