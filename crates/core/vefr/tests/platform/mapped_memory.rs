//! What a mapped file costs in memory (Linux).

use vefr::Buffer;

use super::{big_file, edit};

/// The process's own memory, in RAM and in swap: a page that was swapped out still counts.
fn own_memory(b: &saman::Blocking) -> u64 {
    raun::memory::usage(b).expect("status").private
}

#[test]
fn a_mapped_file_edits_without_copying_the_base() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let path = big_file(b2, sb.home(), "big.txt", 64);
        let mut b = Buffer::open_mapped(b2, &path).expect("mapped");
        let len = b.len_chars();
        assert!(len > 60 << 20, "the whole file is indexed");
        let before = own_memory(b2);
        for i in 0..1_000usize {
            let at = (i * 65_537) % len;
            edit(&mut b, at, 0, "x", i as u64);
        }
        let grown = own_memory(b2).saturating_sub(before);
        assert!(
            grown < 1 << 20,
            "1,000 edits grew the anonymous memory by {grown} bytes: the base was copied"
        );
        assert_eq!(b.len_chars(), len + 1_000);
        assert!(!b.base_changed());
    })
    .unwrap();
}
