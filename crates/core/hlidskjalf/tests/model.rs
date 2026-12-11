//! The model against a plain text: every edit the host's change hook would send, checked line by line. Positions are
//! `vefr`'s: 0-based chars, an end exclusive.

use hlidskjalf::{BLANK, Fold, Mark, Model, Run, Span};
use vefr::{Buffer, Edit, Stamp, WriterKey};

/// A text and its model, edited together as the host does.
struct Pair {
    text: Vec<u8>,
    buf: Buffer,
    seq: u64,
    m: Model,
}

impl Pair {
    fn new(text: &str) -> Pair {
        let buf = Buffer::from_bytes(text.as_bytes());
        let m = Model::build(&buf, 8);
        Pair {
            text: text.as_bytes().to_vec(),
            buf,
            seq: 0,
            m,
        }
    }

    /// Replace the OLD chars at START (ASCII text: a char is a byte) with NEW, and tell the model.
    fn edit(&mut self, b: &saman::Blocking, start: usize, old: usize, new: &str) {
        self.text.splice(start..start + old, new.bytes());
        self.buf
            .apply(
                Edit {
                    at: start,
                    del: old,
                    ins: new.into(),
                },
                Stamp {
                    writer: WriterKey([1; 16]),
                    seq: self.seq,
                },
            )
            .expect("edit applies");
        self.seq += 1;
        self.m
            .edit(
                b,
                start as u64,
                (start + old) as u64,
                (start + new.len()) as u64,
                &self.buf,
            )
            .expect("edit applies to the model");
    }

    fn check(&mut self, b2: &saman::Blocking) {
        self.m.poll(b2, true);
        let lines: Vec<&[u8]> = self.text.split(|&b| b == b'\n').collect();
        let idx = self.m.index(b2).expect("built");
        assert_eq!(idx.lines(), lines.len() as u64, "line count");
        assert_eq!(idx.chars(), self.text.len() as u64);
        let mut off = 0u64;
        for (i, l) in lines.iter().enumerate() {
            assert_eq!(idx.start_of(i as u64), off, "start of line {i}");
            let nl = u64::from(i + 1 < lines.len());
            assert_eq!(
                u64::from(idx.line(i as u64).len),
                l.len() as u64 + nl,
                "length of line {i}"
            );
            let blank = l.iter().all(|&b| b == b' ' || b == b'\t');
            assert_eq!(idx.line(i as u64).indent == BLANK, blank, "blank line {i}");
            off += l.len() as u64 + nl;
        }
    }
}

/// A small deterministic generator (xorshift).
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn big_text(lines: usize) -> String {
    (0..lines)
        .map(|i| format!("{}line {i}\n", " ".repeat(i % 5)))
        .collect()
}

#[test]
fn random_edits_match_the_text() {
    saman::entry(|b| {
        let mut p = Pair::new(&big_text(9000));
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let pieces = [
            "",
            "x",
            "\n",
            "a\nb",
            "\n\n\n",
            "  indented\n",
            &"z\n".repeat(3000),
        ];
        for step in 0..400 {
            let len = p.text.len();
            let start = r.next(len + 1);
            let old = r.next((len + 1 - start).min(if step % 50 == 0 { 40_000 } else { 30 }) + 1);
            let old = old.min(len - start);
            let new = pieces[r.next(pieces.len())];
            p.edit(b, start, old, new);
            if step % 20 == 0 {
                p.check(b);
            }
        }
        p.check(b);
    })
    .unwrap();
}

#[test]
fn sum_tree_edit_is_local() {
    saman::entry(|b| {
        let mut p = Pair::new(&big_text(250_000));
        p.m.poll(b, true);
        let chunks = p.m.index(b).unwrap().chunks();
        assert!(chunks > 50, "{chunks} chunks");
        // a newline typed in the middle rewrites one chunk only
        let mid = p.text.len() / 2;
        p.edit(b, mid, 0, "\n");
        let after = p.m.index(b).unwrap();
        assert_eq!(after.chunks(), chunks);
        assert_eq!(after.touched(), 1, "one chunk rewritten");
        p.check(b);
    })
    .unwrap();
}

#[test]
fn marks_shift_on_edit() {
    saman::entry(|b| {
        let mut p = Pair::new("aaa\nbbb\nccc\nddd\n");
        let mk = |pos, end| Mark {
            pos,
            end,
            lane: 0,
            class: 0,
            prio: 0,
            kind: 0,
        };
        p.m.set_marks(1, &[mk(4, 7), mk(12, 0)]);
        p.m.set_marks(2, &[mk(8, 0)]);
        // insert two lines at the start: every mark moves by their length
        p.edit(b, 0, 0, "x\ny\n");
        let pos: Vec<(u64, u64, u8)> = p.m.marks().iter().map(|m| (m.pos, m.end, m.kind)).collect();
        assert_eq!(pos, vec![(8, 11, 1), (12, 0, 2), (16, 0, 1)]);
        // delete over a mark: it collapses to the deletion's start
        p.edit(b, 11, 4, "");
        let pos: Vec<u64> = p.m.marks().iter().map(|m| m.pos).collect();
        assert_eq!(pos, vec![8, 11, 12]);
        assert_eq!(p.m.next_mark(8, 1 << 1, 1), Some(12));
        assert_eq!(p.m.next_mark(12, 1 << 1, -1), Some(8));
        assert_eq!(p.m.next_mark(12, 1 << 2, 1), None);
        let c = p.m.counts(0, 12);
        assert_eq!((c[1], c[2]), (1, 1));
        p.check(b);
    })
    .unwrap();
}

#[test]
fn widest_follows_edits() {
    saman::entry(|b| {
        let mut p = Pair::new("ab\nabcdef\nx\n");
        assert_eq!(p.m.widest(b), Some(6));
        // line 3 grows past line 2, then line 2 goes
        p.edit(b, 10, 1, "0123456789");
        assert_eq!(p.m.widest(b), Some(10));
        p.edit(b, 3, 7, "");
        assert_eq!(p.m.widest(b), Some(10));
        p.edit(b, 3, 10, "y");
        assert_eq!(p.m.widest(b), Some(2));
        p.check(b);
    })
    .unwrap();
}

/// A line's own width, at any position on it: the strip's measured rows are only those whose line fits.
#[test]
fn cols_at_is_the_lines_width() {
    saman::entry(|b| {
        let mut p = Pair::new("ab\n\tabcdef\nx\n");
        assert_eq!(p.m.cols_at(b, 0), Some(2));
        assert_eq!(p.m.cols_at(b, 3), Some(14));
        assert_eq!(p.m.cols_at(b, 9), Some(14));
        assert_eq!(p.m.cols_at(b, 11), Some(1));
        p.edit(b, 11, 1, "0123");
        assert_eq!(p.m.cols_at(b, 12), Some(4));
        p.check(b);
    })
    .unwrap();
}

#[test]
fn widest_counts_tabs_and_wide() {
    use hlidskjalf::index::{LineIndex, Widths, parse_with};
    // CJK ideographs 2 wide, a combining accent 0
    let w = Widths::new(1, vec![(0x4e00, 0x9fff, 2), (0x300, 0x36f, 0)]);
    let text = "\tab\nx\ty\na\u{4e2d}\u{6587}b\ne\u{301}\n\x01\n";
    let l = parse_with(&[text.as_bytes()], 8, false, &w);
    let cols: Vec<u32> = l.iter().map(|l| l.cols).collect();
    assert_eq!(cols, [10, 9, 6, 1, 2]);
    assert_eq!(LineIndex::new(l).widest(0, 4, &[]), 10);
    // a tab width of 4
    assert_eq!(parse_with(&[b"x\ty\n"], 4, false, &w)[0].cols, 5);
}

/// The memory budget (`lines-memory`): a line with its width is at most 40 bytes.
#[test]
fn a_line_stays_within_40_bytes() {
    assert!(std::mem::size_of::<hlidskjalf::Line>() <= 40);
}

#[test]
fn a_1mb_ascii_line_looks_up_no_width() {
    saman::entry(|b| {
        use hlidskjalf::index::lookups;
        let line = "x".repeat(1 << 20) + "\n";
        let before = lookups();
        let mut p = Pair::new(&line);
        p.m.poll(b, true);
        for i in 0..20 {
            p.edit(b, 1000 + i, 0, "y");
        }
        assert_eq!(lookups(), before);
        assert_eq!(p.m.widest(b), Some((1 << 20) + 20));
    })
    .unwrap();
}

#[test]
fn widest_skips_hidden() {
    saman::entry(|b| {
        // line 1 is the widest; line 3 the next
        let mut p = Pair::new("a\nxxxxxxxxxx\nb\nyyyyy\nc\n");
        assert_eq!(p.m.widest(b), Some(10));
        // fold line 0 over line 1: hidden from the end of line 0 to the end of line 1
        p.m.set_hidden(&[(1, 12)]);
        assert_eq!(p.m.widest(b), Some(5));
        // another fold: line 3 hidden, line 1 back
        p.m.set_hidden(&[(14, 20)]);
        assert_eq!(p.m.widest(b), Some(10));
        p.m.set_hidden(&[]);
        assert_eq!(p.m.widest(b), Some(10));
    })
    .unwrap();
}

/// Twenty thousand lines over several chunks, line I `I % 50` characters wide, and ranges hiding the line after
/// every tenth.
fn many() -> (Pair, Vec<(u64, u64)>) {
    let text: String = (0..20_000).map(|i| "z".repeat(i % 50) + "\n").collect();
    let p = Pair::new(&text);
    let mut starts = vec![0u64];
    for l in text.lines() {
        starts.push(starts.last().unwrap() + l.len() as u64 + 1);
    }
    // from the end of each tenth line to the end of the next
    let hidden: Vec<(u64, u64)> = (0..2000)
        .map(|k| {
            let l = k * 10;
            (starts[l + 1] - 1, starts[l + 2] - 1)
        })
        .collect();
    (p, hidden)
}

#[test]
fn widest_edit_is_local() {
    saman::entry(|b| {
        let (mut p, hidden) = many();
        p.m.set_hidden(&hidden);
        assert_eq!(p.m.widest(b), Some(49));
        let scanned = p.m.widest_scanned(b);
        assert!(scanned >= 19_000, "{scanned}");
        // a keystroke on one line (the first, empty) walks only its chunk again
        p.edit(b, 0, 0, "w");
        assert_eq!(p.m.widest(b), Some(49));
        let after = p.m.widest_scanned(b) - scanned;
        assert!(after > 0 && after <= 4096, "{after}");
        // no hidden lines: the chunks' maxima, no walk
        p.m.set_hidden(&[]);
        let s0 = p.m.widest_scanned(b);
        p.edit(b, 0, 0, &"w".repeat(60));
        assert_eq!(p.m.widest(b), Some(61));
        assert_eq!(p.m.widest_scanned(b), s0);
    })
    .unwrap();
}

#[test]
fn a_folded_line_starts_a_fold_whose_lines_are_hidden() {
    saman::entry(|b| {
        let mut p = Pair::new("fn a() {\n  x\n  y\n}\nfn b() {\n  z\n}\n");
        let f = |beg, end| Fold {
            beg,
            end,
            kind: 1,
            depth: 0,
            source: 0,
        };
        p.m.set_folds(3, &[f(0, 18), f(19, 32)], 100);
        assert!(!p.m.folded_at(b, 0));
        // fn a's body hidden: from its first line's end to its last line's
        p.m.set_hidden(&[(8, 18)]);
        assert!(p.m.folded_at(b, 0));
        assert!(p.m.folded_at(b, 4));
        assert!(!p.m.folded_at(b, 19));
        assert!(!p.m.folded_at(b, 29));
        p.m.set_hidden(&[]);
        assert!(!p.m.folded_at(b, 0));
    })
    .unwrap();
}

#[test]
fn fold_table_shift() {
    saman::entry(|b| {
        let mut p = Pair::new("fn a() {\n  x\n  y\n}\nfn b() {\n  z\n}\n");
        let f = |beg, end| Fold {
            beg,
            end,
            kind: 1,
            depth: 0,
            source: 0,
        };
        p.m.set_folds(3, &[f(0, 18), f(19, 32), f(9, 14)], 100);
        let got: Vec<(u64, u64, u8)> =
            p.m.folds(b, 0, u64::MAX)
                .map(|f| (f.beg, f.end, f.depth))
                .collect();
        assert_eq!(got, vec![(0, 18, 0), (9, 14, 1), (19, 32, 0)]);
        // a line typed inside the first function moves the second, and widens the first
        p.edit(b, 12, 0, "  w\n");
        let got: Vec<(u64, u64)> = p.m.folds(b, 0, u64::MAX).map(|f| (f.beg, f.end)).collect();
        assert_eq!(got, vec![(0, 22), (9, 18), (23, 36)]);
        // the fold to toggle on "fn b" is the one starting on that line; inside "x" the innermost holding it
        assert_eq!(p.m.fold_at(b, 25).map(|f| f.beg), Some(23));
        assert_eq!(p.m.fold_at(b, 10).map(|f| f.beg), Some(9));
        // the cap keeps the largest
        p.m.set_folds(3, &[f(0, 22), f(9, 18), f(23, 36)], 2);
        assert_eq!(p.m.fold_count(), 2);
        assert!(p.m.folds(b, 0, u64::MAX).all(|f| f.end - f.beg > 9));
        // a deletion over a whole fold drops it
        p.edit(b, 23, 13, "");
        assert_eq!(p.m.fold_count(), 1);
        p.check(b);
    })
    .unwrap();
}

#[test]
fn hidden_lines_leave_the_fraction() {
    saman::entry(|b| {
        // ten lines of "nn\n": 30 characters
        let text: String = (0..10).map(|i| format!("{i:02}\n")).collect();
        let mut p = Pair::new(&text);
        assert_eq!(p.m.fraction(b, 0), Some(0.0));
        assert_eq!(p.m.fraction(b, 15), Some(0.5));
        // hide lines 1–5 (a fold from the end of line 0 to the end of line 5): 5 lines left
        p.m.set_hidden(&[(2, 17)]);
        let f7 = p.m.fraction(b, 18).unwrap();
        assert!(
            (f7 - 1.0 / 5.0).abs() < 1e-9,
            "line 6 after one visible line: {f7}"
        );
        // a hidden line takes its fold's place
        assert_eq!(p.m.fraction(b, 9), p.m.fraction(b, 3));
        assert_eq!(p.m.fraction(b, 30), Some(1.0));
    })
    .unwrap();
}

#[test]
fn a_background_build_replays_the_edits_made_meanwhile() {
    saman::entry(|b| {
        let mut p = Pair::new(&big_text(200_000));
        assert!(p.m.building(), "a text of over 1 MiB is built on a thread");
        p.edit(b, 4, 0, "new\nlines\n");
        p.edit(b, 0, 3, "");
        p.check(b);
        assert!(!p.m.building());
    })
    .unwrap();
}

#[test]
fn the_hubs_ranges_come_as_lines() {
    saman::entry(|b2| {
        // no newline at the end: a range past the text is cut to its last line, not to one past its end
        let mut p = Pair::new("a {\n  b\n}\nc {\n  d\n}");
        // lines from 0: 0–2 and 3–5 (a block, then a function), one past the text cut to it, one of a single line none,
        // and of two starting on line 3 the larger
        assert!(p.m.set_fold_lines(
            b2,
            1,
            &[(0, 2, 0), (3, 4, 0), (3, 98, 1), (1, 1, 0), (5, 3, 0)]
        ));
        let got: Vec<(u64, u64, u8, u8)> =
            p.m.folds(b2, 0, u64::MAX)
                .map(|f| (f.beg, f.end, f.kind, f.source))
                .collect();
        // the text ends at 19, after the last line's `}`
        assert_eq!(got, vec![(0, 9, 0, 1), (10, 19, 1, 1)]);
        assert!(p.m.has_folds_of(1));
        assert!(!p.m.has_folds_of(0));
        // while the lines are built: nothing changes, false
        let mut b = Pair::new(&big_text(200_000));
        assert!(b.m.building());
        assert!(!b.m.set_fold_lines(b2, 1, &[(0, 2, 0)]));
        p.check(b2);
    })
    .unwrap();
}

#[test]
fn a_parsers_ranges_sent_while_the_lines_are_built_are_kept() {
    saman::entry(|b| {
        let mut p = Pair::new(&big_text(200_000));
        assert!(p.m.building());
        // a node from line 0's third character to line 1's third, sent before the lines exist…
        p.m.replace_folds(
            b,
            0,
            0,
            u64::MAX,
            &[Fold {
                beg: 2,
                end: 9,
                kind: 1,
                depth: 0,
                source: 0,
            }],
        );
        // …moves with an edit made meanwhile, and is lines 0–1 once they are built
        p.edit(b, 0, 0, "xy");
        p.m.poll(b, true);
        let got: Vec<(u64, u64, u8)> =
            p.m.folds(b, 0, u64::MAX)
                .map(|f| (f.beg, f.end, f.kind))
                .collect();
        assert_eq!(got, vec![(0, 16, 1)]);
        p.check(b);
    })
    .unwrap();
}

#[test]
fn a_bad_edit_makes_the_model_stale() {
    saman::entry(|b| {
        let mut p = Pair::new("abc\ndef\n");
        // the buffer says the line is 4 chars after 1 char became 2, where the old line was 4 chars
        let other = Buffer::from_bytes(b"xyz\ndef\n");
        assert!(p.m.edit(b, 0, 1, 2, &other).is_err());
        assert!(p.m.stale());
        p.m.rebuild(&other);
        assert!(!p.m.stale());
    })
    .unwrap();
}

#[test]
fn the_rows_leave_out_the_hidden_lines_and_the_generation_counts_changes() {
    saman::entry(|b| {
        // line i: i spaces, a digit and a newline (indent i, i + 2 characters)
        let text: String = (0..10).map(|i| format!("{}{i}\n", " ".repeat(i))).collect();
        let mut p = Pair::new(&text);
        let total = p.m.index(b).unwrap().lines();
        assert_eq!(p.m.visible_lines(b), Some(total));
        let indents = |v: Vec<hlidskjalf::Line>| v.iter().map(|l| l.indent).collect::<Vec<_>>();
        assert_eq!(indents(p.m.visible_rows(b, 0, 3).unwrap()), [0, 1, 2]);
        let g = p.m.generation();
        // hide lines 2–6: (the end of line 1, the start of line 6]
        p.m.set_hidden(&[(4, 27)]);
        assert!(p.m.generation() > g);
        assert_eq!(p.m.visible_lines(b), Some(total - 5));
        assert_eq!(indents(p.m.visible_rows(b, 0, 4).unwrap()), [0, 1, 7, 8]);
        assert_eq!(indents(p.m.visible_rows(b, 2, 1).unwrap()), [7]);
        assert_eq!(p.m.visible_line(b, 1), Some(1));
        assert_eq!(p.m.visible_line(b, 2), Some(7));
        assert_eq!(p.m.visible_line(b, total - 5), None);
        // the rows end with the text
        assert_eq!(p.m.visible_rows(b, total - 6, 9).unwrap().len(), 1);
        let g = p.m.generation();
        p.edit(b, 0, 0, "x");
        assert!(p.m.generation() > g);
        let g = p.m.generation();
        p.m.rebuild(&p.buf);
        assert!(p.m.generation() > g);
    })
    .unwrap();
}

fn ranges(b: &saman::Blocking, m: &mut Model) -> Vec<(u64, u64, u8, u8)> {
    m.folds(b, 0, u64::MAX)
        .map(|f| (f.beg, f.end, f.depth, f.source))
        .collect()
}

#[test]
fn a_parsers_ranges_are_replaced_only_where_the_text_changed() {
    saman::entry(|b| {
        let mut p = Pair::new("fn a() {\n  x\n}\nfn b() {\n  y\n  z\n}\nfn c() {}\n");
        // the same lines as the indentation ranges: their positions are what a node's whole lines give
        p.m.set_derived_folds(true, None).unwrap();
        let ind = ranges(b, &mut p.m);
        let ((a0, a1), (b0, b1)) = ((ind[0].0, ind[0].1), (ind[1].0, ind[1].1));
        p.m.set_derived_folds(false, None).unwrap();
        let node = |beg: u64, end: u64, kind: u8| Fold {
            beg,
            end,
            kind,
            depth: 0,
            source: 9,
        };
        let c = p.m.pos_of(b, 7).unwrap();
        // a node from mid-line to just after its closing brace covers its whole lines; a node of one line is no range
        p.m.replace_folds(
            b,
            0,
            0,
            u64::MAX,
            &[
                node(a0 + 3, a1 + 1, 1),
                node(b0 + 3, b1 + 1, 1),
                node(c, c + 9, 1),
            ],
        );
        assert_eq!(ranges(b, &mut p.m), vec![(a0, a1, 0, 0), (b0, b1, 0, 0)]);
        // a change inside b: b's range replaced (found again, of another kind), a's left alone, nothing doubled
        p.m.replace_folds(
            b,
            0,
            b0 + 10,
            b0 + 11,
            &[node(b0, b1, 2), node(b0 + 2, b1 - 1, 2)],
        );
        let got: Vec<(u64, u64, u8)> =
            p.m.folds(b, 0, u64::MAX)
                .map(|f| (f.beg, f.end, f.kind))
                .collect();
        assert_eq!(got, vec![(a0, a1, 1), (b0, b1, 2)]);
        // the node went: so does its range, and only its
        p.m.replace_folds(b, 0, b0 + 10, b0 + 11, &[]);
        assert_eq!(ranges(b, &mut p.m), vec![(a0, a1, 0, 0)]);
        // two nodes of one range: the more specific kind stays, whichever came first
        p.m.replace_folds(b, 0, b0, b1, &[node(b0, b1, 5), node(b0, b1, 0)]);
        p.m.replace_folds(b, 0, a0, a1, &[node(a0, a1, 0), node(a0, a1, 5)]);
        let kinds: Vec<u8> = p.m.folds(b, 0, u64::MAX).map(|f| f.kind).collect();
        assert_eq!(kinds, vec![5, 5]);
        p.m.replace_folds(b, 0, b0, b1, &[]);
        // another source's ranges are never touched
        p.m.set_folds(5, &[node(b0, b1, 0)], 100);
        p.m.replace_folds(b, 0, 0, u64::MAX, &[]);
        assert_eq!(ranges(b, &mut p.m), vec![(b0, b1, 0, 5)]);
        p.check(b);
    })
    .unwrap();
}

#[test]
fn indentation_ranges_follow_the_lines() {
    saman::entry(|b| {
        let mut p = Pair::new("fn a() {\n  x\n\n  y\n}\nfn b() {\n  z\n}\n");
        assert!(ranges(b, &mut p.m).is_empty(), "none until asked for");
        p.m.set_derived_folds(true, None).unwrap();
        // each from its first line's start to the last deeper line's end (the blank line inside attached), its newline out
        assert_eq!(ranges(b, &mut p.m), vec![(0, 17, 0, 4), (20, 32, 0, 4)]);
        assert_eq!(p.m.fold_at(b, 24).map(|f| f.beg), Some(20));
        // a deeper line typed into fn b widens its range; fn a's stays
        p.edit(b, 32, 0, "\n    w");
        assert_eq!(
            ranges(b, &mut p.m),
            vec![(0, 17, 0, 4), (20, 38, 0, 4), (29, 38, 1, 4)]
        );
        // the owner's ranges stay beside them
        p.m.set_folds(
            5,
            &[Fold {
                beg: 0,
                end: 9,
                kind: 0,
                depth: 0,
                source: 0,
            }],
            100,
        );
        assert_eq!(ranges(b, &mut p.m).len(), 4);
        p.m.set_derived_folds(false, None).unwrap();
        assert_eq!(ranges(b, &mut p.m), vec![(0, 9, 0, 5)]);
        p.check(b);
    })
    .unwrap();
}

#[test]
fn heading_ranges_end_before_the_next_heading_of_their_level() {
    saman::entry(|b| {
        let text = "# A\ntext\n## B\nmore\n# C\nlast\n";
        let mut p = Pair::new(text);
        p.m.set_derived_folds(false, Some(r"^(#+)\s")).unwrap();
        // the headings are found when the lines are built again, as the host does after setting the expression
        p.m.rebuild(&p.buf);
        p.m.poll(b, true);
        assert_eq!(
            ranges(b, &mut p.m),
            vec![(0, 18, 0, 2), (9, 18, 1, 2), (19, 27, 0, 2)]
        );
        assert!(p.m.folds(b, 0, u64::MAX).all(|f| f.kind == 8));
        // a line typed under A moves every range after it
        p.edit(b, 4, 0, "x\n");
        assert_eq!(
            ranges(b, &mut p.m),
            vec![(0, 20, 0, 2), (11, 20, 1, 2), (21, 29, 0, 2)]
        );
        // B becomes a top heading: A ends before it
        p.edit(b, 11, 1, "");
        assert_eq!(
            ranges(b, &mut p.m),
            vec![(0, 10, 0, 2), (11, 19, 0, 2), (20, 28, 0, 2)]
        );
        assert!(p.m.set_derived_folds(false, Some("(")).is_err());
        p.check(b);
    })
    .unwrap();
}

/// Line L's runs in use, as (col, len, class).
fn runs(b: &saman::Blocking, p: &mut Pair, l: u64) -> Vec<(u16, u8, u8)> {
    p.m.index(b)
        .expect("built")
        .line(l)
        .runs
        .iter()
        .filter(|r| r.len > 0)
        .map(|&Run { col, len, class }| (col, len, class))
        .collect()
}

#[test]
fn class_spans_become_runs_on_their_lines() {
    saman::entry(|b2| {
        // "fn a() {" / "    s = \"x" / "y\";" / "}": positions from 0
        let mut p = Pair::new("fn a() {\n    s = \"x\ny\";\n}\n");
        let span = |beg, end, class| Span { beg, end, class };
        assert!(p.m.replace_classes(
            b2,
            0,
            25,
            &[
                // a block over everything (class 9) under the rest: shorter spans paint over it
                span(0, 25, 9),
                span(0, 2, 1),   // fn
                span(3, 4, 2),   // a
                span(13, 14, 7), // s, then text (0) over it
                span(13, 14, 0),
                span(17, 22, 4), // the string, over two lines
            ]
        ));
        // line 0: fn, then the block, a, the block (its newline left out)
        assert_eq!(
            runs(b2, &mut p, 0),
            vec![(0, 2, 1), (2, 1, 9), (3, 1, 2), (4, 4, 9)]
        );
        // line 1: the block, `s` (the text span over it paints nothing), the block, the string from column 8
        assert_eq!(
            runs(b2, &mut p, 1),
            vec![(0, 4, 9), (4, 1, 7), (5, 3, 9), (8, 2, 4)]
        );
        assert_eq!(runs(b2, &mut p, 2), vec![(0, 2, 4), (2, 1, 9)]);
        assert_eq!(runs(b2, &mut p, 3), vec![(0, 1, 9)]);
        // a range replaces the runs of the lines it touches only
        assert!(p.m.replace_classes(b2, 13, 14, &[span(13, 14, 3)]));
        assert_eq!(runs(b2, &mut p, 1), vec![(4, 1, 3)]);
        assert_eq!(runs(b2, &mut p, 0).len(), 4);
        // an edit that rewrites a line clears its runs; the others keep theirs
        p.edit(b2, 0, 2, "pub fn");
        assert!(runs(b2, &mut p, 0).is_empty());
        assert_eq!(runs(b2, &mut p, 1), vec![(4, 1, 3)]);
        // at most six runs a line, the leftmost
        let mut q = Pair::new(&"a ".repeat(20));
        let many: Vec<Span> = (0..10)
            .map(|i| span(2 * i, 1 + 2 * i, 1 + i as u8))
            .collect();
        assert!(q.m.replace_classes(b2, 0, 39, &many));
        assert_eq!(
            runs(b2, &mut q, 0),
            (0..6u8)
                .map(|i| (u16::from(2 * i), 1, 1 + i))
                .collect::<Vec<_>>()
        );
        // while the lines are built: nothing changes, false
        let mut b = Pair::new(&big_text(200_000));
        assert!(b.m.building());
        assert!(!b.m.replace_classes(b2, 0, 2, &many));
        b.m.poll(b2, true);
        assert!(
            b.m.take_classes_missed(b2),
            "the producer runs again once they are built"
        );
        assert!(!b.m.take_classes_missed(b2));
        assert!(!p.m.take_classes_missed(b2));
        p.check(b2);
    })
    .unwrap();
}

/// Named hidden ranges (F4, M5): each range's first line, the lines it hides and its name, kept through edits before
/// them; a range an edit empties goes with its name.
#[test]
fn hidden_ranges_keep_their_names_through_edits() {
    saman::entry(|b| {
        // ten lines of "nn\n": line i starts at 3i
        let text: String = (0..10).map(|i| format!("{i:02}\n")).collect();
        let mut p = Pair::new(&text);
        // lines 1–2 hidden after line 0 (unnamed), lines 5–7 after line 4 as "body"
        p.m.set_hidden_named(&[(14, 23, Some("body")), (2, 8, None)]);
        let got = p.m.hidden_in(b, 0, 30);
        assert_eq!(
            got,
            [(0, 2, None), (4, 3, Some("body".into()))],
            "sorted by start"
        );
        assert_eq!(p.m.hidden_in(b, 6, 30).len(), 1, "from a position on");
        // a line inserted at the top: both move down a line, names kept
        p.edit(b, 0, 0, "xx\n");
        assert_eq!(
            p.m.hidden_in(b, 0, 33),
            [(1, 2, None), (5, 3, Some("body".into()))]
        );
        // the unnamed range's text deleted: it goes, the name stays with its range
        p.edit(b, 5, 6, "");
        assert_eq!(p.m.hidden_in(b, 0, 39), [(3, 3, Some("body".into()))]);
        p.check(b);
    })
    .unwrap();
}

/// Positions are `vefr` chars, not bytes: a CJK ideograph and an emoji are one position each, and the lines hold the
/// same count.
#[test]
fn positions_are_vefr_chars() {
    saman::entry(|b| {
        // "日本語\n" is 4 chars (10 bytes), "😀x\n" is 3 chars (6 bytes), "end\n" 4
        let text = "日本語\n😀x\nend\n";
        let mut buf = Buffer::from_bytes(text.as_bytes());
        let mut m = Model::build(&buf, 8);
        assert_eq!(buf.len_chars(), 11);
        assert_eq!(m.index(b).unwrap().chars(), 11);
        assert_eq!(m.line_of(b, 3), Some(0), "the newline of line 0");
        assert_eq!(m.line_of(b, 4), Some(1), "the emoji");
        assert_eq!(m.pos_of(b, 1), Some(4));
        assert_eq!(m.pos_of(b, 2), Some(7));
        assert_eq!(m.index(b).unwrap().line(1).len, 3, "chars, not bytes");
        // an edit after the emoji: the model reads the buffer's chars
        buf.apply(
            Edit {
                at: 5,
                del: 0,
                ins: "é".into(),
            },
            Stamp {
                writer: WriterKey([1; 16]),
                seq: 0,
            },
        )
        .unwrap();
        m.edit(b, 5, 5, 6, &buf).unwrap();
        assert_eq!(m.index(b).unwrap().chars(), 12);
        assert_eq!(m.pos_of(b, 2), Some(8));
    })
    .unwrap();
}
