//! What a list of deleted texts gets from a document: what the person at this editor deleted, joined as they did it, and
//! nothing that a command, an undo or another writer took away.
//!
//! test-pattern: pure (D) and property (P) over real files in the sandbox's temp HOME; no hub, no port.

use std::path::PathBuf;

use proptest::prelude::*;
use skjal::{Document, Found, Grow, How, NewStep, OnDisk, Undone};
use skra::{Caret, EventId, Made, Op, Version, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const YOU: WriterId = WriterId([2; 16]);

fn at(p: usize) -> Caret {
    Caret { anchor: p, head: p }
}

fn root(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

fn open(b: &saman::Blocking, sb: &raun::Sandbox, text: &str) -> (Document, PathBuf) {
    let path = sb.home().join("a.txt");
    eitri::replace_file(b, &path, text.as_bytes()).expect("write the file");
    let d = Document::open_bytes(&path, text.as_bytes(), None).with_journal_root(root(sb));
    (d, path)
}

/// The user does `edits` with the cursors `before`, as one act.
fn act(
    d: &mut Document,
    b: &saman::Blocking,
    before: Vec<Caret>,
    edits: Vec<Edit>,
    how: How,
    made: Made,
) {
    let mut moved = 0;
    let after = edits
        .iter()
        .map(|e| {
            let place = e.at + e.ins.chars().count() - moved;
            moved += e.del;
            at(place)
        })
        .collect();
    let step = NewStep {
        user: true,
        before,
        after,
        how,
        made,
        ..NewStep::by(ME, edits)
    };
    d.step(b, step).expect("the user's step");
}

fn gone(at: usize, del: usize) -> Edit {
    Edit {
        at,
        del,
        ins: String::new(),
    }
}

/// The user selects `del` chars from `p` and deletes them.
fn delete_selected(d: &mut Document, b: &saman::Blocking, p: usize, del: usize) {
    let sel = Caret {
        anchor: p,
        head: p + del,
    };
    act(
        d,
        b,
        vec![sel],
        vec![gone(p, del)],
        How::Make,
        Made::Deleted,
    );
}

/// The user deletes `del` chars at `p` with a key and no selection.
fn delete_key(d: &mut Document, b: &saman::Blocking, p: usize, del: usize) {
    act(
        d,
        b,
        vec![at(p)],
        vec![gone(p, del)],
        How::Make,
        Made::Deleted,
    );
}

/// The user holds Backspace from `from` down to `to`.
fn hold_backspace(d: &mut Document, b: &saman::Blocking, from: usize, to: usize) {
    for p in (to..from).rev() {
        let how = How::Grow(Grow::DeleteBack);
        act(d, b, vec![at(p + 1)], vec![gone(p, 1)], how, Made::Deleted);
    }
}

/// The deleted texts, the newest first, with a `|` between the cursors.
fn texts(d: &Document) -> Vec<String> {
    d.deletions().map(|x| x.parts.join("|")).collect()
}

/// The deletions as a list shows them: the id, the time, the line and the text.
fn rows(d: &Document) -> Vec<(EventId, u64, u64, String)> {
    d.deletions()
        .map(|x| (x.id, x.time_ms, x.line, x.parts.concat()))
        .collect()
}

fn undo(d: &mut Document, b: &saman::Blocking, redo: bool) {
    let done = d.undo(b, ME, true, redo, Vec::new()).expect("an undo");
    assert!(matches!(done, Undone::Done(_)), "{done:?}");
}

#[test]
fn forty_characters_taken_with_backspace_are_one_deletion() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let line = "let retry = headers.get(name).cloned(); ";
        assert_eq!(line.len(), 40);
        let (mut d, _) = open(b, &sb, &format!("one\n{line}\n"));
        hold_backspace(&mut d, b, 44, 25);
        assert_eq!(texts(&d), [""; 0], "19 characters are too few");
        hold_backspace(&mut d, b, 25, 24);
        let id = d.deletions().next().map(|x| x.id);
        assert!(id.is_some(), "20 characters are enough");
        hold_backspace(&mut d, b, 24, 4);
        let all: Vec<_> = d.deletions().collect();
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].parts, [line]);
        assert_eq!((all[0].line, all[0].replaced), (1, false));
        assert_eq!(Some(all[0].id), id, "the run is the same one");
    })
    .unwrap();
}

#[test]
fn a_selection_and_a_whole_line_count_however_short_they_are() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "one\ntwo\nthree four\n\nend");
        delete_key(&mut d, b, 8, 5);
        assert_eq!(texts(&d), [""; 0], "a word with a key is too short");
        delete_selected(&mut d, b, 0, 1);
        // the line, and then its line ending
        delete_key(&mut d, b, 3, 3);
        delete_key(&mut d, b, 3, 1);
        assert_eq!(texts(&d), ["two\n", "o"]);
        assert_eq!(d.buffer().slice(0..13), "ne\n four\n\nend");
        delete_key(&mut d, b, 9, 1);
        assert_eq!(texts(&d).len(), 2, "an empty line is no text");
        // the last line goes with the line ending before it, and the empty line was there too
        delete_key(&mut d, b, 8, 4);
        assert_eq!(texts(&d), ["\n\nend", "two\n", "o"]);
    })
    .unwrap();
}

#[test]
fn an_undone_deletion_is_no_row() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "one two three");
        delete_selected(&mut d, b, 0, 4);
        assert_eq!(texts(&d), ["one "]);
        let was = rows(&d);
        undo(&mut d, b, false);
        assert_eq!(texts(&d), [""; 0]);
        undo(&mut d, b, true);
        assert_eq!(rows(&d), was, "it is deleted again");
    })
    .unwrap();
}

#[test]
fn a_formatter_a_replace_all_and_a_moved_line_put_nothing_into_deleted() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let long = "a line that is long enough to count\n";
        let (mut d, _) = open(b, &sb, &long.repeat(9));
        let n = long.len();
        let made = [
            Made::Command("file.format".into()),
            Made::Command("search.replace-all".into()),
            Made::Command("edit.move-line-down".into()),
            Made::Typed,
            Made::Cut,
            Made::Killed,
            Made::Other,
        ];
        for made in made {
            let all = Caret { anchor: 0, head: n };
            act(&mut d, b, vec![all], vec![gone(0, n)], How::Make, made);
        }
        // another writer, and a program with the user's id
        for by in [YOU, ME] {
            let step = NewStep {
                made: Made::Deleted,
                ..NewStep::by(by, vec![gone(0, 30)])
            };
            d.step(b, step).expect("a program's step");
        }
        assert_eq!(texts(&d), [""; 0]);
        delete_selected(&mut d, b, 0, 4);
        assert_eq!(texts(&d).len(), 1, "the user's own");
    })
    .unwrap();
}

#[test]
fn the_text_that_a_paste_replaced_is_a_deletion() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "one\ntwo\n");
        let over = |at: usize, del: usize| Edit {
            at,
            del,
            ins: "new".into(),
        };
        act(
            &mut d,
            b,
            vec![at(0)],
            vec![over(0, 0)],
            How::Make,
            Made::Pasted,
        );
        assert_eq!(texts(&d), [""; 0], "nothing went");
        let sel = Caret { anchor: 9, head: 7 };
        act(
            &mut d,
            b,
            vec![sel],
            vec![over(7, 2)],
            How::Make,
            Made::Pasted,
        );
        let all: Vec<_> = d.deletions().collect();
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].parts, ["tw"]);
        assert_eq!((all[0].line, all[0].replaced), (1, true));
    })
    .unwrap();
}

#[test]
fn a_deletion_of_a_secret_text_is_no_row() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "hunter2 and more");
        delete_selected(&mut d, b, 8, 3);
        let step = NewStep {
            user: true,
            before: vec![Caret { anchor: 0, head: 7 }],
            after: vec![at(0)],
            made: Made::Deleted,
            secret: (true, false),
            ..NewStep::by(ME, vec![gone(0, 7)])
        };
        d.step(b, step).expect("the delete");
        assert_eq!(texts(&d), ["and"]);
    })
    .unwrap();
}

#[test]
fn each_cursor_gives_a_part_and_a_run_of_all_of_them_is_one() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "alpha beta gamma\ndelta beta gamma\n");
        let cursors = |a: usize, z: usize| vec![at(a), at(z)];
        // the word before each cursor, two times
        let words = vec![gone(6, 5), gone(23, 5)];
        act(&mut d, b, cursors(11, 28), words, How::Make, Made::Deleted);
        let words = vec![gone(0, 6), gone(12, 6)];
        act(&mut d, b, cursors(6, 18), words, How::Make, Made::Deleted);
        assert_eq!(texts(&d), ["alpha beta |delta beta "]);
    })
    .unwrap();
}

#[test]
fn what_another_writer_did_between_two_deletes_ends_the_run() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, &"x".repeat(100));
        let doc = d.id;
        delete_key(&mut d, b, 30, 30);
        let ev = skra::Event {
            id: EventId {
                writer: YOU,
                seq: 0,
            },
            parents: Version::default(),
            task: None,
            time_ms: 0,
            op: Op::Insert {
                doc,
                pos: 0,
                text: "theirs".into(),
            },
        };
        d.apply_remote(b, &[ev]).expect("another writer's event");
        delete_key(&mut d, b, 36, 25);
        assert_eq!(texts(&d), ["x".repeat(25), "x".repeat(30)]);
    })
    .unwrap();
}

#[test]
fn a_restart_has_the_same_deletions() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let text = "first line\nsecond line\nthird\n";
        let (mut d, path) = open(b, &sb, text);
        delete_key(&mut d, b, 11, 11);
        delete_key(&mut d, b, 11, 1);
        delete_selected(&mut d, b, 0, 5);
        assert_eq!(texts(&d), ["first", "second line\n"]);
        d.sync_journal(b).expect("sync");
        let was = rows(&d);
        drop(d);
        let now = OnDisk::of(Found::of(text.as_bytes()));
        let back = Document::restore_text(b, &root(&sb), &path, &now, None).expect("the restart");
        assert_eq!(rows(&back), was);
    })
    .unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Deletes that each touch the place of the one before take one piece out of the text: the row has exactly this piece.
    #[test]
    fn deletes_that_touch_give_the_text_that_went(
        start in 150usize..200,
        steps in proptest::collection::vec((0usize..12, 0usize..12), 1..12),
    ) {
        let (rows, went) = saman::entry(|b| {
            let sb = raun::Sandbox::new();
            // each char is another one
            let text: String = (0..400u32)
                .filter_map(|i| char::from_u32(0x4e00 + i))
                .collect();
            let (mut d, _) = open(b, &sb, &text);
            let (mut from, mut to) = (start, start);
            for (left, right) in steps {
                if left + right > 0 {
                    delete_key(&mut d, b, from - left, left + right);
                    (from, to) = (from - left, to + right);
                }
            }
            let went: String = text.chars().skip(from).take(to - from).collect();
            (texts(&d), went)
        })
        .unwrap();
        if went.chars().count() >= 20 {
            prop_assert_eq!(rows, [went]);
        } else {
            prop_assert!(rows.is_empty(), "{:?}", rows);
        }
    }
}
