//! Stamps, emit and apply, and anchors that resolve across versions.
//!
//! test-pattern: pure (D). A buffer, edits and anchors in, positions and errors out; no clock, no files.

use vefr::{ANCHOR_WINDOW, Anchor, Bias, Buffer, Edit, Moved, Stamp, WriterKey};

fn stamp(w: u8, seq: u64) -> Stamp {
    Stamp {
        writer: WriterKey([w; 16]),
        seq,
    }
}

fn edit(at: usize, del: usize, ins: &str) -> Edit {
    Edit {
        at,
        del,
        ins: ins.to_string(),
    }
}

fn text(b: &Buffer) -> String {
    b.slice(0..b.len_chars())
}

#[test]
fn every_edit_carries_its_stamp() {
    let mut b = Buffer::from_bytes(b"hello world");
    let a1 = b.apply(edit(5, 0, ","), stamp(1, 10)).expect("inside");
    let a2 = b.apply(edit(0, 5, "HELLO"), stamp(2, 3)).expect("inside");
    assert_eq!(a1.stamp, stamp(1, 10));
    assert_eq!(a1.edit, edit(5, 0, ","));
    assert_eq!(a1.deleted, "");
    assert_eq!(a1.local_version, 1);
    assert_eq!(a2.stamp, stamp(2, 3));
    assert_eq!(a2.deleted, "hello");
    assert_eq!(a2.local_version, 2);
    assert_eq!(b.local_version(), 2);
    assert_eq!(text(&b), "HELLO, world");
    // past the end is `Invalid`, and nothing changes
    let err = b
        .apply(edit(10, 5, "x"), stamp(1, 11))
        .expect_err("past the end");
    assert_eq!(err.kind(), villa::Kind::Invalid);
    assert_eq!(b.local_version(), 2);
    assert_eq!(text(&b), "HELLO, world");
}

#[test]
fn applying_emitted_edits_reproduces_the_text() {
    let start = "fn main() {\n    println!(\"héllo 中文\");\n}\n";
    let mut a = Buffer::from_bytes(start.as_bytes());
    let mut emitted = Vec::new();
    let steps: [(usize, usize, &str); 6] = [
        (3, 4, "start"),
        (0, 0, "// 😀\n"),
        (20, 3, ""),
        (7, 0, "xyz"),
        (30, 10, "é中"),
        (0, 4, ""),
    ];
    for (i, (at, del, ins)) in steps.iter().enumerate() {
        emitted.push(
            a.apply(edit(*at, *del, ins), stamp(1, i as u64))
                .expect("inside"),
        );
    }
    let mut copy = Buffer::from_bytes(start.as_bytes());
    for e in &emitted {
        let r = copy.apply(e.edit.clone(), e.stamp).expect("replays");
        assert_eq!(r.deleted, e.deleted);
        assert_eq!(r.local_version, e.local_version);
    }
    assert_eq!(text(&copy), text(&a));
    assert_eq!(copy.local_version(), a.local_version());
}

#[test]
fn anchor_resolves_after_edits_before_it() {
    let mut b = Buffer::from_bytes(b"0123456789");
    let a = b.anchor(6, Bias::Left);
    assert_eq!(b.resolve(&a).expect("now"), 6);
    b.apply(edit(0, 0, "abc"), stamp(1, 0)).expect("inside"); // +3
    b.apply(edit(1, 2, ""), stamp(1, 1)).expect("inside"); // -2
    b.apply(edit(9, 0, "zz"), stamp(1, 2)).expect("inside"); // after the anchor: no move
    assert_eq!(b.resolve(&a).expect("later"), 7);
    // a second anchor, taken now, sees only the later edits
    let c = b.anchor(7, Bias::Right);
    b.apply(edit(2, 0, "-"), stamp(1, 3)).expect("inside");
    assert_eq!(b.resolve(&c).expect("later"), 8);
    // an anchor past the end is clamped to the end
    let e = b.anchor(10_000, Bias::Left);
    assert_eq!(b.resolve(&e).expect("now"), b.len_chars());
}

#[test]
fn anchor_in_a_deleted_range_goes_to_its_start() {
    for bias in [Bias::Left, Bias::Right] {
        let mut b = Buffer::from_bytes(b"0123456789");
        let inside = b.anchor(5, bias);
        let end = b.anchor(7, bias);
        b.apply(edit(3, 4, ""), stamp(1, 0)).expect("inside"); // chars 3..7 deleted
        assert_eq!(b.resolve(&inside).expect("later"), 3, "{bias:?} inside");
        assert_eq!(
            b.resolve(&end).expect("later"),
            3,
            "{bias:?} at the end of the range"
        );
    }
}

#[test]
fn bias_decides_an_insert_at_the_anchor() {
    let mut b = Buffer::from_bytes(b"0123456789");
    let left = b.anchor(4, Bias::Left);
    let right = b.anchor(4, Bias::Right);
    b.apply(edit(4, 0, "XYZ"), stamp(1, 0)).expect("inside");
    assert_eq!(
        b.resolve(&left).expect("later"),
        4,
        "Left stays before the insert"
    );
    assert_eq!(b.resolve(&right).expect("later"), 7, "Right moves after it");
    // the same through a replacement that starts at the anchor
    let l2 = b.anchor(0, Bias::Left);
    let r2 = b.anchor(0, Bias::Right);
    b.apply(edit(0, 0, "ab"), stamp(1, 1)).expect("inside");
    assert_eq!(
        (b.resolve(&l2).expect("l"), b.resolve(&r2).expect("r")),
        (0, 2)
    );
}

#[test]
fn the_edits_since_a_version_are_the_kept_edits_after_it() {
    let mut b = Buffer::from_bytes(b"0123456789");
    b.apply(edit(0, 0, "abc"), stamp(1, 0)).expect("inside");
    let at_one = b.local_version();
    b.apply(edit(4, 2, "é"), stamp(1, 1)).expect("inside");
    b.apply(edit(1, 0, "xy"), stamp(1, 2)).expect("inside");
    assert_eq!(
        b.edits_since(at_one).expect("kept"),
        [
            Moved {
                at: 4,
                del: 2,
                ins: 1
            },
            Moved {
                at: 1,
                del: 0,
                ins: 2
            }
        ]
    );
    assert!(b.edits_since(b.local_version()).expect("none").is_empty());
    assert_eq!(b.edits_since(0).expect("all").len(), 3);
    // a version the text has not reached is `Invalid`
    assert_eq!(
        b.edits_since(b.local_version() + 1)
            .expect_err("future")
            .kind(),
        villa::Kind::Invalid
    );
    // a version older than the window is `Conflict`
    for i in 0..ANCHOR_WINDOW {
        b.apply(edit(0, 0, "a"), stamp(1, 3 + i as u64))
            .expect("inside");
    }
    assert_eq!(
        b.edits_since(0).expect_err("older").kind(),
        villa::Kind::Conflict
    );
}

#[test]
fn anchor_older_than_the_window_is_conflict() {
    let mut b = Buffer::from_bytes(b"start");
    let old = b.anchor(2, Bias::Left);
    let edge = b.anchor(2, Bias::Left);
    // exactly the window: still resolves, and moves with every edit
    for i in 0..ANCHOR_WINDOW {
        b.apply(edit(0, 0, "a"), stamp(1, i as u64))
            .expect("inside");
    }
    assert_eq!(b.resolve(&edge).expect("in the window"), 2 + ANCHOR_WINDOW);
    // one more edit: the oldest edit leaves the window, so the anchor taken before it is lost
    b.apply(edit(0, 0, "a"), stamp(1, ANCHOR_WINDOW as u64))
        .expect("inside");
    let err = b.resolve(&old).expect_err("older than the window");
    assert_eq!(err.kind(), villa::Kind::Conflict);
    // an anchor from a version the buffer has not reached is `Invalid`
    let future = Anchor {
        version: b.local_version() + 1,
        at: 0,
        bias: Bias::Left,
    };
    assert_eq!(
        b.resolve(&future).expect_err("future").kind(),
        villa::Kind::Invalid
    );
    // a fresh anchor works at once
    let fresh = b.anchor(3, Bias::Right);
    assert_eq!(b.resolve(&fresh).expect("fresh"), 3);
}

/// A step of more edits than the window has, from the end of the text to its start: the anchors before it go through it,
/// and so do those before the step after it.
#[test]
fn an_anchor_goes_through_a_step_of_more_edits_than_the_window() {
    let places = 2 * ANCHOR_WINDOW;
    let mut b = Buffer::from_bytes("ab".repeat(places).as_bytes());
    let old = b.local_version();
    let anchors: Vec<Anchor> = (0..places).map(|i| b.anchor(2 * i, Bias::Right)).collect();
    for step in 0..2 {
        for i in (0..places).rev() {
            b.apply(edit((2 + step) * i, 0, "x"), stamp(1, 0))
                .expect("inside");
        }
    }
    for (i, a) in anchors.iter().enumerate() {
        // the first step puts its char before the place, and the second one after that at the start of the pair
        let at = b.resolve(a).expect("in the window");
        assert_eq!(at, 4 * i + 2, "anchor {i}");
    }
    assert_eq!(b.edits_since(old).expect("kept").len(), 2 * places);
}

proptest::proptest! {
    /// An anchor goes through any edits as it goes through them one after the other.
    #[test]
    fn an_anchor_goes_through_runs_of_edits_as_through_each_edit(
        edits in proptest::collection::vec((0usize..60, 0usize..4, 0usize..4), 1..40),
        at in 0usize..60,
        from in 0usize..40,
        right in proptest::bool::ANY,
    ) {
        let bias = if right { Bias::Right } else { Bias::Left };
        let mut b = Buffer::from_bytes("0123456789".repeat(6).as_bytes());
        let mut held: Option<(Anchor, usize)> = None;
        for (i, (p, del, ins)) in edits.iter().enumerate() {
            if i == from.min(edits.len() - 1) {
                let a = b.anchor(at, bias);
                held = Some((a, a.at));
            }
            let p = (*p).min(b.len_chars());
            let del = (*del).min(b.len_chars() - p);
            b.apply(edit(p, del, &"x".repeat(*ins)), stamp(1, i as u64)).expect("inside");
            if let Some((_, q)) = held.as_mut() {
                *q = match *q {
                    q if q < p => q,
                    q if q > p + del => q + ins - del,
                    _ if right => p + ins,
                    _ => p,
                };
            }
        }
        let (a, want) = held.expect("an anchor");
        proptest::prop_assert_eq!(b.resolve(&a).expect("kept"), want);
    }
}
