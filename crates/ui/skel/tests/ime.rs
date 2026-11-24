//! The text an input method is told about: offsets are 0-based characters of the text the caller gives, whatever
//! bytes a character takes; the protocol's byte offsets are derived from them and read back to the same characters.

use skel::ime::Surrounding;

fn s(text: &str, cursor: usize, anchor: usize) -> Surrounding {
    Surrounding {
        text: text.into(),
        cursor,
        anchor,
    }
}

#[test]
fn ime_surrounding_offsets_are_chars() {
    // ASCII: a character is a byte
    let a = s("hello world", 6, 11);
    assert_eq!(a.byte_offsets(), (6, 11));
    assert_eq!(a.selected(), (6, 5));
    assert_eq!(a.selected_text(), "world");
    // CJK: three bytes a character
    let c = s("日本語のテキスト", 3, 1);
    assert_eq!(c.byte_offsets(), (9, 3));
    assert_eq!(c.selected(), (1, 2));
    assert_eq!(c.selected_text(), "本語");
    // emoji: four bytes, and a joined sequence is several characters
    let e = s("a😀b👩‍💻c", 2, 3);
    assert_eq!(e.byte_offsets(), (5, 6));
    assert_eq!(e.selected_text(), "b");
    // a, 😀, b, 👩, the joiner, 💻, c: the sequence is characters 3 to 5
    assert_eq!(s("a😀b👩‍💻c", 6, 3).selected_text(), "👩‍💻");
    // offsets round-trip through the protocol's bytes
    for x in [&a, &c, &e] {
        let (cb, ab) = x.byte_offsets();
        assert_eq!(&Surrounding::from_bytes(&x.text, cb, ab), x);
    }
    // past the end: clamped to the text's end
    assert_eq!(s("日本", 9, 0).byte_offsets(), (6, 0));
}

#[test]
fn a_substring_is_clipped_to_the_text() {
    let x = s("héllo", 0, 0);
    assert_eq!(x.substring(1, 2), Some(("él".into(), (1, 2))));
    assert_eq!(x.substring(3, 10), Some(("lo".into(), (3, 2))));
    assert_eq!(x.substring(5, 1), None);
    assert_eq!(x.substring(2, 0), None);
    assert_eq!(s("héllo", 4, 4).selected(), (4, 0));
    assert_eq!(s("héllo", 4, 4).selected_text(), "");
}
