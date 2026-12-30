//! The buffer against a plain text: random edits checked char by char against a `Vec<char>` model, offsets over ASCII,
//! CJK and emoji, a mapped file edited without copying its base, and an edit while the rest of a file is not indexed.
//!
//! test-pattern: property (P) and pure (D). Files are written in the sandbox's temp HOME.

use std::io::Write;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use vefr::{Buffer, Edit, Stamp, WriterKey};

fn stamp(seq: u64) -> Stamp {
    Stamp {
        writer: WriterKey([7; 16]),
        seq,
    }
}

fn edit(b: &mut Buffer, at: usize, del: usize, ins: &str, seq: u64) {
    let r = b.apply(
        Edit {
            at,
            del,
            ins: ins.to_string(),
        },
        stamp(seq),
    );
    assert!(r.is_ok(), "the edit at {at} is inside the text: {r:?}");
}

fn text(b: &Buffer) -> String {
    b.slice(0..b.len_chars())
}

/// The model's byte offset of char `c`.
fn byte_of(model: &[char], c: usize) -> usize {
    model[..c.min(model.len())]
        .iter()
        .map(|ch| ch.len_utf8())
        .sum()
}

/// The model's line of char `c`: the newlines before it.
fn line_of(model: &[char], c: usize) -> usize {
    model[..c.min(model.len())]
        .iter()
        .filter(|ch| **ch == '\n')
        .count()
}

fn some_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            4 => proptest::char::range('a', 'z'),
            1 => Just('\n'),
            1 => Just('é'),
            1 => Just('中'),
            1 => Just('😀'),
        ],
        0..400,
    )
    .prop_map(|v| v.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn edits_match_the_reference_model(
        start in some_text(),
        ops in proptest::collection::vec((0.0f64..1.0, 0.0f64..0.5, some_text()), 1..60),
    ) {
        let mut model: Vec<char> = start.chars().collect();
        let mut b = Buffer::from_bytes(start.as_bytes());
        for (i, (pos, span, ins)) in ops.iter().enumerate() {
            let at = (pos * (model.len() as f64 + 1.0)) as usize;
            let at = at.min(model.len());
            let del = ((span * model.len() as f64) as usize).min(model.len() - at);
            let removed: String = model[at..at + del].iter().collect();
            let applied = b.apply(Edit { at, del, ins: ins.clone() }, stamp(i as u64)).expect("inside the text");
            prop_assert_eq!(applied.deleted, removed);
            model.splice(at..at + del, ins.chars());
            let want: String = model.iter().collect();
            prop_assert_eq!(b.len_chars(), model.len());
            prop_assert_eq!(b.len_bytes(), want.len());
            prop_assert_eq!(b.lines(), line_of(&model, model.len()) + 1);
            prop_assert_eq!(text(&b), want);
        }
        for c in (0..=model.len()).step_by(7) {
            prop_assert_eq!(b.char_to_byte(c), byte_of(&model, c));
            prop_assert_eq!(b.line_of_char(c), line_of(&model, c));
        }
    }
}

#[test]
fn char_offsets_round_trip_ascii_cjk_and_emoji() {
    let s = "ab\nécrit 中文字\n😀🎉 x\n\nend";
    let b = Buffer::from_bytes(s.as_bytes());
    let model: Vec<char> = s.chars().collect();
    assert_eq!(b.len_chars(), model.len());
    assert_eq!(b.len_bytes(), s.len());
    assert_eq!(b.lines(), 5);
    for c in 0..=model.len() {
        assert_eq!(b.char_to_byte(c), byte_of(&model, c), "char {c}");
        assert_eq!(b.line_of_char(c), line_of(&model, c), "line of char {c}");
    }
    // a slice in the middle of the emoji line
    let at = model.iter().position(|c| *c == '😀').expect("an emoji");
    assert_eq!(b.slice(at..at + 3), "😀🎉 ");
    // past the end is the end
    assert_eq!(b.char_to_byte(10_000), s.len());
    assert_eq!(b.slice(model.len() - 3..10_000), "end");
}

#[test]
fn bytes_map_back_to_chars_and_lines_to_char_ranges() {
    let s = "ab\nécrit 中文字\n😀🎉 x\n\nend";
    let b = Buffer::from_bytes(s.as_bytes());
    let model: Vec<char> = s.chars().collect();
    for c in 0..=model.len() {
        assert_eq!(b.byte_to_char(byte_of(&model, c)), c, "char {c}");
    }
    // inside a char: that char's start; past the end: the end
    let at = model.iter().position(|c| *c == '中').expect("a CJK char");
    assert_eq!(b.byte_to_char(byte_of(&model, at) + 1), at);
    assert_eq!(b.byte_to_char(10_000), model.len());
    // each line's chars, its newline left out
    let starts: Vec<usize> = std::iter::once(0)
        .chain(
            model
                .iter()
                .enumerate()
                .filter(|(_, c)| **c == '\n')
                .map(|(i, _)| i + 1),
        )
        .collect();
    for (row, start) in starts.iter().enumerate() {
        let end = model[*start..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(model.len(), |n| start + n);
        assert_eq!(b.line_chars(row), Some(*start..end), "line {row}");
    }
    assert_eq!(b.line_chars(starts.len()), None);
}

/// A file of `mib` MiB of numbered lines, in the sandbox.
fn big_file(b: &saman::Blocking, home: &Path, name: &str, mib: usize) -> PathBuf {
    let path = home.join(name);
    let mut f = eitri::create_exclusive(b, &path, 0o600).expect("the file is made");
    let mut out = Vec::with_capacity(1 << 20);
    let mut n = 0u64;
    let mut written = 0usize;
    while written < mib << 20 {
        out.clear();
        while out.len() < (1 << 20) - 64 {
            out.extend_from_slice(format!("line {n} of the big file, with some text\n").as_bytes());
            n += 1;
        }
        f.write_all(&out).expect("written");
        written += out.len();
    }
    path
}

/// The process's own memory, in RAM and in swap (Linux): a page that was swapped out still counts.
#[cfg(target_os = "linux")]
fn own_memory(b: &saman::Blocking) -> u64 {
    raun::memory::usage(b).expect("status").private
}

#[cfg(target_os = "linux")]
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

#[test]
fn a_file_cut_or_rewritten_under_the_map_is_a_conflict() {
    saman::entry(|b3| {
        use std::io::Seek;
        let sb = raun::Sandbox::new();
        let path = big_file(b3, sb.home(), "cut.txt", 2);
        let b = Buffer::open_mapped(b3, &path).expect("mapped");
        assert!(!b.base_changed());
        let mut f = eitri::open_existing(b3, &path).expect("open for writing");
        f.seek(std::io::SeekFrom::Start(10)).expect("seek");
        f.write_all(b"ZZ").expect("rewritten in place");
        eitri::sync::file(b3, &f).expect("sync");
        assert!(b.base_changed(), "an in-place write makes the base stale");
        let mut b2 = Buffer::open_mapped(b3, &path).expect("mapped again");
        f.set_len(1 << 10).expect("cut");
        let r = b2.apply(
            Edit {
                at: 5,
                del: 0,
                ins: "q".into(),
            },
            stamp(0),
        );
        assert_eq!(
            r.map(|_| ()).map_err(|e| e.kind()),
            Err(villa::Kind::Conflict)
        );
    })
    .unwrap();
}

#[test]
fn an_edit_near_the_screen_does_not_wait_for_the_index() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = big_file(b, sb.home(), "screen.txt", 4);
        let orig = std::sync::Arc::new(vefr::Original::open(b, &path).expect("mapped"));
        let mut rope = vefr::Rope::first_paint(orig, 200).expect("painted");
        assert!(rope.is_pending(), "the rest of the file is not indexed");
        let painted = rope.len();
        let r = rope.replace(5..5, b"typed\n");
        assert!(r.is_ok(), "an edit in the painted part: {r:?}");
        assert_eq!(rope.len(), painted + 6);
        // past the indexed part the edit waits
        let r = rope.replace(rope.len() + 1..rope.len() + 1, b"x");
        assert_eq!(r.map_err(|e| e.kind()), Err(villa::Kind::Unavailable));
        rope.index_rest().expect("indexed");
        assert!(!rope.is_pending());
        let mut want = eitri::read_under_string(sb.home(), &path, 8 << 20).expect("the file");
        want.insert_str(5, "typed\n");
        assert!(
            rope.to_vec().expect("bytes") == want.as_bytes(),
            "the whole text"
        );
        let lines = want.bytes().filter(|c| *c == b'\n').count();
        assert_eq!(rope.summary().lines.row as usize, lines);
    })
    .unwrap();
}

/// The start of a mapped file ends with a whole line; one very long line stays as it is.
#[test]
fn the_head_of_a_file_ends_with_a_whole_line() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("lines.txt");
        let text: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
        eitri::fs::write(b, &path, &text).expect("write");
        let mut head = vefr::Buffer::open_mapped_head(b, &path, 200).expect("head");
        let start = String::from_utf8(head.rope().to_vec().expect("bytes")).expect("text");
        assert!(head.rope().is_pending());
        assert!(!start.ends_with('\n'), "no empty row follows the last line");
        assert_eq!(
            text.get(start.len()..start.len() + 1),
            Some("\n"),
            "the last line is whole: {:?}",
            start.lines().next_back()
        );
        assert!(start.lines().count() >= 200);
        let mut rope = head.rope().clone();
        rope.index_rest().expect("indexed");
        assert!(
            rope.to_vec().expect("bytes") == text.as_bytes(),
            "the whole"
        );
        assert_eq!(rope.summary().lines.row, 5_000);

        let long = sb.home().join("long.txt");
        eitri::fs::write(b, &long, "x".repeat(100_000)).expect("write");
        head = vefr::Buffer::open_mapped_head(b, &long, 200).expect("head");
        assert!(!head.rope().to_vec().expect("bytes").is_empty());
    })
    .unwrap();
}

/// A part of a mapped file starts at the line whose byte is given, and at no other place.
#[test]
fn a_part_of_a_file_starts_at_the_byte_of_a_line() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("lines.txt");
        let text: String = (0..50_000).map(|i| format!("line {i}\n")).collect();
        eitri::fs::write(b, &path, &text).expect("write");
        let from = text.find("line 30000\n").expect("the line");
        let part = Buffer::open_mapped_part(b, &path, from, 200).expect("the part");
        let bytes = String::from_utf8(part.rope().to_vec().expect("bytes")).expect("text");
        assert!(bytes.starts_with("line 30000\nline 30001\n"));
        assert!(bytes.lines().count() >= 200 && !bytes.ends_with('\n'));
        assert!(part.rope().is_pending(), "the text before it is missing");
        // the last lines: all that is there, and still only a part
        let from = text.find("line 49998\n").expect("the line");
        let part = Buffer::open_mapped_part(b, &path, from, 200).expect("the end");
        assert_eq!(
            part.rope().to_vec().expect("bytes"),
            b"line 49998\nline 49999\n"
        );
        assert!(part.rope().is_pending());
        for not in [from + 1, text.len(), text.len() + 5] {
            assert!(
                Buffer::open_mapped_part(b, &path, not, 200).is_err(),
                "{not} is the start of no line"
            );
        }
    })
    .unwrap();
}

/// A view of a file that only reads accepts what is added to it; a shorter file is a changed one.
#[test]
fn a_view_of_a_file_that_grows_is_not_stale() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("log");
        eitri::fs::write(b, &path, "one\n").expect("write");
        let view = Buffer::open_mapped_view(b, &path, &saman::Cancel::new()).expect("view");
        let mut log = eitri::fs::append(b, &path, false).expect("open");
        log.write_all(b"two\n").expect("append");
        view.rope()
            .check()
            .expect("a longer file is not a changed one");
        assert_eq!(text(&view), "one\n");
        eitri::fs::write_in_place(b, &path, b"o").expect("cut");
        assert!(view.rope().check().is_err(), "a shorter file");
    })
    .expect("entry");
}

/// A log that is cut and written again to a larger size is not the old one with more added.
#[test]
fn a_file_written_again_to_a_larger_size_is_stale_for_a_growing_view() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("log");
        eitri::fs::write(b, &path, "one\n").expect("write");
        let view = Buffer::open_mapped_view(b, &path, &saman::Cancel::new()).expect("view");
        eitri::fs::write_in_place(b, &path, b"three\nfour\n").expect("written again");
        assert!(view.rope().check().is_err(), "other bytes at the old end");
    })
    .expect("entry");
}

/// A stopped indexing ends with an error.
#[test]
fn a_cancelled_indexing_ends() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("big");
        eitri::fs::write(b, &path, "line\n".repeat(100_000)).expect("write");
        let stop = saman::Cancel::new();
        stop.cancel();
        assert!(Buffer::open_mapped_view(b, &path, &stop).is_err());
    })
    .expect("entry");
}
