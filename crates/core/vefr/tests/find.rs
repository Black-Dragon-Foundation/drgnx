//! The places of a text in a buffer.
//!
//! test-pattern: pure (D). A buffer and a text in, places out.

use vefr::Buffer;

#[test]
fn the_places_of_a_text_are_chars_in_the_order_of_the_text() {
    let b = Buffer::from_bytes("é ab 中ab\nabab aab".as_bytes());
    let of = |text: &str, chars: std::ops::Range<usize>| -> Vec<usize> {
        b.find(text, chars).map(|r| r.start).collect()
    };
    assert_eq!(of("ab", 0..b.len_chars()), [2, 6, 9, 11, 15]);
    assert_eq!(
        of("ab", 3..12),
        [6, 9],
        "only the ones that are whole there"
    );
    assert_eq!(of("中a", 0..b.len_chars()), [5]);
    assert_eq!(of("abab", 0..b.len_chars()), [9]);
    assert_eq!(of("", 0..b.len_chars()), Vec::<usize>::new());
    assert_eq!(of("AB", 0..b.len_chars()), Vec::<usize>::new());
}

#[test]
fn a_place_over_the_end_of_a_part_is_found_once() {
    // the parts that are read are 256 KiB
    let part = 256 * 1024;
    let mut text = "x".repeat(3 * part);
    let places = [part - 2, part + 5, 2 * part - 4];
    for p in places {
        text.replace_range(p..p + 5, "error");
    }
    let b = Buffer::from_bytes(text.as_bytes());
    let found: Vec<usize> = b.find("error", 0..b.len_chars()).map(|r| r.start).collect();
    assert_eq!(found, places);
}
