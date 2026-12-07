//! Arbitrary bytes through the bridge's line handling: `read_bounded` (a limit from the first byte), `classify` on every
//! line that is text, and `id_in_prefix` on every line and on the line cut at every position.
#![no_main]

use std::hint::black_box;

use libfuzzer_sys::fuzz_target;
use mimir::bridge::fuzzing::{classify_id, prefix_id, read_lines};

fuzz_target!(|data: &[u8]| {
    let Some((&cut, rest)) = data.split_first() else {
        return;
    };
    let max = usize::from(cut) % 96 + 1;
    for (line, _over) in read_lines(rest, max) {
        // a line is never kept past the limit, and a line has no newline
        assert!(
            line.len() <= max,
            "kept {} bytes over a limit of {max}",
            line.len()
        );
        assert!(!line.contains(&b'\n'));
        // the ids are not the point: no call may panic, whatever the line
        if let Ok(text) = std::str::from_utf8(&line) {
            black_box(classify_id(text));
        }
        for end in 0..=line.len().min(64) {
            black_box(prefix_id(&line[..end]));
        }
        black_box(prefix_id(&line));
    }
});
