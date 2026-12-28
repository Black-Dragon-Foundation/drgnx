//! Our places and the protocol's, both ways. test-pattern: pure (D).
use super::place::{Encoding, Place, Position};
use serde_json::json;

#[test]
fn a_column_after_an_emoji_is_right_in_each_encoding() {
    // `x` is at byte 16 of the line: 9 bytes, the emoji (4 bytes, 2 units of UTF-16, 1 of UTF-32), 3 bytes
    let line = "let s = \"\u{1F600}\"; x";
    let ours = Place {
        line: 3,
        column: 17,
    };
    for (said, encoding, character) in [
        (json!({"positionEncoding": "utf-8"}), Encoding::Utf8, 16),
        (json!({}), Encoding::Utf16, 14),
        (json!({"positionEncoding": "utf-32"}), Encoding::Utf32, 13),
    ] {
        assert_eq!(Encoding::of(&said), encoding);
        let theirs = Position { line: 2, character };
        assert_eq!(encoding.position(line, ours), Some(theirs), "{encoding:?}");
        assert_eq!(encoding.place(line, theirs), Some(ours), "{encoding:?}");
    }
    // inside the emoji there is no place; past the end of the line is the end
    let at = |character| Position { line: 0, character };
    assert_eq!(Encoding::Utf16.place(line, at(10)), None);
    assert_eq!(
        Encoding::Utf16.place(line, at(99)),
        Some(Place {
            line: 1,
            column: 18
        })
    );
    let inside = Place {
        line: 1,
        column: 12,
    };
    assert_eq!(Encoding::Utf16.position(line, inside), None);
}

#[test]
fn a_place_is_found_in_a_whole_text_with_either_line_end() {
    let at = |line, character| Position { line, character };
    let ours = |line, column| Some(Place { line, column });
    for text in ["ab\ncd", "ab\r\ncd"] {
        let place = |position| Encoding::Utf16.place_in(text, position);
        assert_eq!(place(at(0, 99)), ours(1, 3), "{text:?}");
        assert_eq!(place(at(1, 1)), ours(2, 2), "{text:?}");
        // the line after the last one is the end of the text
        assert_eq!(place(at(2, 0)), ours(2, 3), "{text:?}");
        assert_eq!(place(at(3, 0)), None, "{text:?}");
    }
}
