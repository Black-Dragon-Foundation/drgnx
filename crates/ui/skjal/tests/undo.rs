//! Steps and undo: one key press at many cursors is one step and one undo, a run of typing is one undo, an undo asks no
//! hub, survives a restart, goes through what others wrote and leaves it, and no order of typing, saves and crashes loses
//! a text.
//!
//! test-pattern: pure (D) and property (P) over real files in the sandbox's temp HOME; no hub, no port.

use std::path::{Path, PathBuf};

use proptest::prelude::*;
use skjal::{Conflict, DocState, Document, Found, Grow, How, NewStep, OnDisk, Undone};
use skra::{
    Caret, Event, EventId, Journal, JournalPos, Made, Op, Record, Segment, Version, WriterId,
};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const YOU: WriterId = WriterId([2; 16]);

fn at(p: usize) -> Caret {
    Caret { anchor: p, head: p }
}

fn text(d: &Document) -> String {
    d.buffer().slice(0..d.buffer().len_chars())
}

/// A document over the file `name` of `text`, with its journal under `<home>/journals`.
fn open(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> (Document, PathBuf) {
    let path = sb.home().join(name);
    eitri::replace_file(b, &path, text.as_bytes()).expect("write the file");
    let d = Document::open_bytes(&path, text.as_bytes(), None).with_journal_root(root(sb));
    (d, path)
}

fn root(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

/// The document after a crash: what is on the disk now.
fn restart(b: &saman::Blocking, sb: &raun::Sandbox, path: &Path) -> Document {
    let now = eitri::fs::read(b, path).expect("the file");
    let now = OnDisk::of(Found::of(&now));
    Document::restore_text(b, &root(sb), path, &now, None).expect("the restart")
}

/// The user types `s` at each of `places` (of the text before), as one key press.
fn type_at(d: &mut Document, b: &saman::Blocking, places: &[usize], s: &str) {
    let n = s.chars().count();
    let edits = places.iter().map(|p| Edit {
        at: *p,
        del: 0,
        ins: s.into(),
    });
    let step = NewStep {
        user: true,
        before: places.iter().map(|p| at(*p)).collect(),
        after: places
            .iter()
            .enumerate()
            .map(|(i, p)| at(p + (i + 1) * n))
            .collect(),
        how: How::Grow(Grow::Type),
        ..NewStep::by(ME, edits.collect())
    };
    d.step(b, step).expect("typing");
}

/// The user deletes the char before `p`.
fn back_at(d: &mut Document, b: &saman::Blocking, p: usize) {
    let gone = Edit {
        at: p - 1,
        del: 1,
        ins: String::new(),
    };
    let step = NewStep {
        user: true,
        before: vec![at(p)],
        after: vec![at(p - 1)],
        how: How::Grow(Grow::DeleteBack),
        ..NewStep::by(ME, vec![gone])
    };
    d.step(b, step).expect("a delete");
}

fn undo(d: &mut Document, b: &saman::Blocking) -> Undone {
    d.undo(b, ME, true, false, Vec::new()).expect("an undo")
}

fn redo(d: &mut Document, b: &saman::Blocking) -> Undone {
    d.undo(b, ME, true, true, Vec::new()).expect("a redo")
}

/// Another writer's change, with a number of its own.
fn theirs(d: &mut Document, b: &saman::Blocking, seq: u64, op: Op) {
    let ev = Event {
        id: EventId { writer: YOU, seq },
        parents: Version::default(),
        task: None,
        time_ms: 0,
        op,
    };
    d.apply_remote(b, &[ev]).expect("another writer's event");
}

/// The records of the journal's first segment.
fn records(b: &saman::Blocking, sb: &raun::Sandbox, d: &Document) -> Vec<Record> {
    d.sync_journal(b).expect("sync");
    let dir = root(sb).join(format!("{:016x}", d.id.0));
    Segment::reader(b, &dir, "0000.seg", 0)
        .map(|r| r.expect("a whole record").1)
        .collect()
}

#[test]
fn a_multi_cursor_insert_is_one_transaction() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "one\ntwo\nthree\n");
        type_at(&mut d, b, &[0, 4, 8], "- ");
        assert_eq!(text(&d), "- one\n- two\n- three\n");
        let steps = records(b, &sb, &d)
            .into_iter()
            .filter(|r| matches!(r, Record::Step(_)))
            .count();
        assert_eq!(steps, 1, "one record for the key press at three cursors");
        let events = Journal::read_from(b, &root(&sb), d.id, JournalPos::default())
            .expect("the hub reads")
            .0;
        assert_eq!(events.len(), 3);
    })
    .unwrap();
}

/// What a password manager gives goes over a selected text: that text is no secret, and an undo has the two the other way.
#[test]
fn a_secret_paste_over_a_text_marks_only_the_new_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "one\nkey = none\n");
        let paste = Edit {
            at: 10,
            del: 4,
            ins: "hunter2".into(),
        };
        let step = NewStep {
            user: true,
            before: vec![Caret {
                anchor: 10,
                head: 14,
            }],
            after: vec![at(17)],
            made: Made::Pasted,
            secret: (false, true),
            ..NewStep::by(ME, vec![paste])
        };
        d.step(b, step).expect("the paste");
        undo(&mut d, b);
        redo(&mut d, b);
        let said: Vec<_> = records(b, &sb, &d)
            .into_iter()
            .filter_map(|r| match r {
                Record::Step(s) => {
                    let e = s.edits[0].clone();
                    Some((s.made, s.line, e.del, e.ins, e.secret))
                }
                _ => None,
            })
            .collect();
        let (old, new) = ("none".to_owned(), "hunter2".to_owned());
        assert_eq!(
            said,
            [
                (Made::Pasted, 1, old.clone(), new.clone(), (false, true)),
                (Made::Other, 1, new.clone(), old.clone(), (true, false)),
                (Made::Other, 1, old, new, (false, true)),
            ]
        );
    })
    .unwrap();
}

#[test]
fn undo_of_a_multi_cursor_insert_is_one_step() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "one\ntwo\nthree\n");
        type_at(&mut d, b, &[0, 4, 8], "- ");
        assert_eq!(undo(&mut d, b), Undone::Done(vec![at(0), at(4), at(8)]));
        assert_eq!(text(&d), "one\ntwo\nthree\n");
        assert_eq!(undo(&mut d, b), Undone::Nothing);
        assert_eq!(redo(&mut d, b), Undone::Done(vec![at(2), at(8), at(14)]));
        assert_eq!(text(&d), "- one\n- two\n- three\n");
    })
    .unwrap();
}

#[test]
fn a_run_of_typing_is_one_undo_step_until_the_cursor_moves() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "");
        for (i, c) in ["a", "é", "c"].into_iter().enumerate() {
            type_at(&mut d, b, &[i], c);
        }
        back_at(&mut d, b, 3);
        back_at(&mut d, b, 2);
        type_at(&mut d, b, &[1], "x");
        // the same place, but the cursor went away and came back
        d.seal(ME, true);
        type_at(&mut d, b, &[2], "y");
        // another place with no seal: the cursors are not where the last step left them
        type_at(&mut d, b, &[0], "z");
        let mut texts = vec![text(&d)];
        while undo(&mut d, b) != Undone::Nothing {
            texts.push(text(&d));
        }
        assert_eq!(texts, ["zaxy", "axy", "ax", "a", "aéc", ""]);
        assert_eq!(
            d.state(),
            &DocState::Clean {
                v: d.version().0.last().copied()
            }
        );
    })
    .unwrap();
}

/// Every text that the undos give, from the one now to the first.
fn undone(d: &mut Document, b: &saman::Blocking) -> Vec<String> {
    let mut texts = vec![text(d)];
    while undo(d, b) != Undone::Nothing {
        texts.push(text(d));
    }
    texts
}

#[test]
fn each_word_of_a_run_is_an_undo_step_also_after_a_restart() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = open(b, &sb, "a.txt", "");
        for (i, c) in "let  a = b".chars().enumerate() {
            type_at(&mut d, b, &[i], &c.to_string());
        }
        d.sync_journal(b).expect("sync");
        drop(d);
        let mut back = restart(b, &sb, &path);
        assert_eq!(
            undone(&mut back, b),
            ["let  a = b", "let  a = ", "let  a ", "let  ", ""]
        );
    })
    .unwrap();
}

#[test]
fn deletes_to_one_side_are_undone_word_by_word() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "one two");
        for p in (1..=7).rev() {
            back_at(&mut d, b, p);
        }
        // the blank goes with the word that was deleted before it
        assert_eq!(undone(&mut d, b), ["", "one", "one two"]);
    })
    .unwrap();
}

#[test]
fn undo_takes_back_the_last_own_transaction_with_no_hub() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "hello");
        type_at(&mut d, b, &[5], " world");
        assert_eq!(d.stream, None, "the document has joined no stream");
        assert_eq!(undo(&mut d, b), Undone::Done(vec![at(5)]));
        assert_eq!(text(&d), "hello");
        assert!(
            matches!(d.state(), DocState::Clean { .. }),
            "the text of the file is not unsaved: {:?}",
            d.state()
        );
        redo(&mut d, b);
        assert!(matches!(d.state(), DocState::Dirty { .. }));
    })
    .unwrap();
}

#[test]
fn undo_writes_new_journal_events_so_a_restart_keeps_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = open(b, &sb, "a.txt", "hello");
        type_at(&mut d, b, &[5], " world");
        d.seal(ME, true);
        type_at(&mut d, b, &[11], "!");
        undo(&mut d, b);
        assert_eq!(text(&d), "hello world");
        d.sync_journal(b).expect("sync");
        drop(d);
        let mut back = restart(b, &sb, &path);
        assert_eq!(text(&back), "hello world", "the undo is in the journal");
        assert_eq!(back.restored_carets(), [at(11)], "with its cursors");
        assert_eq!(redo(&mut back, b), Undone::Done(vec![at(12)]));
        assert_eq!(text(&back), "hello world!");
        undo(&mut back, b);
        undo(&mut back, b);
        assert_eq!(text(&back), "hello", "the steps of the last run too");
        back.sync_journal(b).expect("sync");
        drop(back);
        let last = restart(b, &sb, &path);
        assert_eq!(text(&last), "hello");
        assert!(
            matches!(last.state(), DocState::Clean { .. }),
            "all is taken back: {:?}",
            last.state()
        );
    })
    .unwrap();
}

#[test]
fn undo_moves_through_remote_edits_and_keeps_them() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = open(b, &sb, "a.txt", "one\ntwo\n");
        let doc = d.id;
        type_at(&mut d, b, &[3], "!");
        theirs(
            &mut d,
            b,
            0,
            Op::Insert {
                doc,
                pos: 0,
                text: "zero\n".into(),
            },
        );
        theirs(
            &mut d,
            b,
            1,
            Op::Insert {
                doc,
                pos: 13,
                text: ".".into(),
            },
        );
        assert_eq!(text(&d), "zero\none!\ntwo.\n");
        assert_eq!(
            undo(&mut d, b),
            Undone::Done(vec![at(8)]),
            "moved with its text"
        );
        assert_eq!(text(&d), "zero\none\ntwo.\n", "the others' text stays");
        assert!(
            matches!(d.state(), DocState::Dirty { .. }),
            "what the others wrote is not in the file"
        );
        d.sync_journal(b).expect("sync");
        let mut back = restart(b, &sb, &path);
        assert_eq!(redo(&mut back, b), Undone::Done(vec![at(9)]));
        assert_eq!(text(&back), "zero\none!\ntwo.\n");
    })
    .unwrap();
}

/// Changes on other lines that a program makes through the store are not the user's to undo.
#[test]
fn a_change_on_other_lines_comes_in_and_my_undo_leaves_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "one\ntwo\n");
        type_at(&mut d, b, &[0], "1 ");
        d.edit(
            b,
            YOU,
            Edit {
                at: 6,
                del: 3,
                ins: "TWO".into(),
            },
        )
        .expect("a program's edit");
        undo(&mut d, b);
        assert_eq!(text(&d), "one\nTWO\n");
        assert_eq!(undo(&mut d, b), Undone::Nothing, "their step is not mine");
        assert_eq!(
            d.undo(b, YOU, false, false, Vec::new())
                .expect("their undo"),
            Undone::Done(Vec::new())
        );
        assert_eq!(text(&d), "one\ntwo\n");
    })
    .unwrap();
}

#[test]
fn an_undo_of_a_text_that_others_removed_changes_nothing() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "ab");
        let doc = d.id;
        type_at(&mut d, b, &[0], "first ");
        d.seal(ME, true);
        type_at(&mut d, b, &[8], "xyz");
        theirs(
            &mut d,
            b,
            0,
            Op::Delete {
                doc,
                pos: 7,
                len: 4,
                text: "bxyz".into(),
            },
        );
        assert_eq!(text(&d), "first a");
        let version = d.version().clone();
        assert_eq!(undo(&mut d, b), Undone::Gone);
        assert_eq!(d.version(), &version, "nothing is written");
        assert_eq!(
            undo(&mut d, b),
            Undone::Done(vec![at(0)]),
            "the step before it"
        );
        assert_eq!(text(&d), "a");
    })
    .unwrap();
}

#[test]
fn redo_restores_the_text_and_a_new_edit_clears_redo() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, _) = open(b, &sb, "a.txt", "hello");
        type_at(&mut d, b, &[5], "!");
        undo(&mut d, b);
        assert_eq!(redo(&mut d, b), Undone::Done(vec![at(6)]));
        assert_eq!(text(&d), "hello!");
        assert_eq!(redo(&mut d, b), Undone::Nothing);
        undo(&mut d, b);
        type_at(&mut d, b, &[0], ">");
        assert_eq!(redo(&mut d, b), Undone::Nothing, "a new edit ends the redo");
        assert_eq!(text(&d), ">hello");
    })
    .unwrap();
}

#[test]
fn an_undo_after_a_save_changes_the_draft_and_not_the_file() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = open(b, &sb, "a.txt", "hello");
        type_at(&mut d, b, &[5], "!");
        d.save(b).expect("saves");
        assert!(matches!(d.state(), DocState::Clean { .. }));
        type_at(&mut d, b, &[6], "?");
        undo(&mut d, b);
        assert_eq!(text(&d), "hello!", "the save ended the run of typing");
        assert!(matches!(d.state(), DocState::Clean { .. }));
        undo(&mut d, b);
        assert_eq!(text(&d), "hello");
        assert!(matches!(d.state(), DocState::Dirty { .. }));
        assert_eq!(eitri::fs::read(b, &path).expect("the file"), b"hello!");
        d.sync_journal(b).expect("sync");
        let mut back = restart(b, &sb, &path);
        assert_eq!(text(&back), "hello");
        redo(&mut back, b);
        assert_eq!(
            text(&back),
            "hello!",
            "the undo after the save is a step too"
        );
    })
    .unwrap();
}

/// The file got another text while every change was taken back: the next text stands on it, and a restart shows no
/// conflict with steps that changed nothing.
#[test]
fn a_file_read_again_after_an_undo_has_no_old_steps() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (mut d, path) = open(b, &sb, "a.txt", "one");
        let id = d.id;
        type_at(&mut d, b, &[3], "!");
        undo(&mut d, b);
        let mut docs = skjal::Docs::new();
        docs.insert(d);
        eitri::replace_file(b, &path, b"two").expect("another program writes");
        docs.insert(Document::open_bytes(&path, b"two", None).with_journal_root(root(&sb)));
        let d = docs.get_mut(id).expect("open");
        assert_eq!(undo(d, b), Undone::Nothing);
        type_at(d, b, &[3], "?");
        d.sync_journal(b).expect("sync");
        drop(docs);
        let back = restart(b, &sb, &path);
        assert_eq!(text(&back), "two?");
        assert!(
            matches!(back.state(), DocState::Dirty { .. }),
            "{:?}",
            back.state()
        );
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Do {
    Type(Vec<usize>, String),
    Back(usize),
    Theirs(usize, String),
    Undo,
    Redo,
    Save,
    /// A save that is cut off: before the file is written, or after it with no end.
    SaveAndCrash(bool),
    /// Another program writes the file. True: the editor hears of it, false: it starts again after it.
    Outside(bool),
    /// git goes to the other branch.
    Switch(bool),
    /// The editor starts again, or only looks at the file.
    Crash(bool),
    /// The user keeps their text while the document asks. True: and takes the choice back.
    Mine(bool),
}

fn any_do() -> impl Strategy<Value = Do> {
    prop_oneof![
        6 => (prop::collection::btree_set(0usize..40, 1..4), "[a-zé]{1,2}")
            .prop_map(|(p, s)| Do::Type(p.into_iter().collect(), s)),
        2 => (0usize..40).prop_map(Do::Back),
        2 => (0usize..40, "[A-Z]{1,3}").prop_map(|(p, s)| Do::Theirs(p, s)),
        4 => Just(Do::Undo),
        2 => Just(Do::Redo),
        2 => Just(Do::Save),
        1 => any::<bool>().prop_map(Do::SaveAndCrash),
        2 => any::<bool>().prop_map(Do::Outside),
        2 => any::<bool>().prop_map(Do::Switch),
        2 => any::<bool>().prop_map(Do::Crash),
        2 => any::<bool>().prop_map(Do::Mine),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// After each crash the text is the one of the last step, and each undo gives the text that the steps before it had.
    #[test]
    fn any_order_of_typing_saves_switches_and_crashes_loses_no_text(
        steps in prop::collection::vec(any_do(), 1..40)
    ) {
        saman::entry(|b| -> Result<(), TestCaseError> {
            let sb = raun::Sandbox::new();
            crate::disk::head(b, &sb, "main");
            let (_, path) = open(b, &sb, "a.txt", "start\n");
            let mut d = restart(b, &sb, &path);
            // what the file has on the branch that git is not on
            let (mut branch, mut other) = ("main", b"start of fix\n".to_vec());
            let mut seq = 0;
            // the text that the steps since the last save stand on
            let mut base = text(&d);
            for (n, s) in steps.into_iter().enumerate() {
                let len = d.buffer().len_chars();
                let before = text(&d);
                match s {
                    Do::Type(places, s) => {
                        let mut places: Vec<usize> = places.into_iter().map(|p| p.min(len)).collect();
                        places.dedup();
                        type_at(&mut d, b, &places, &s);
                        // one undo of a step of its own gives the text before it, and a redo gives it back
                        if n % 3 == 0 {
                            d.seal(ME, true);
                        }
                    }
                    Do::Back(p) if len > 0 => {
                        d.seal(ME, true);
                        back_at(&mut d, b, p.clamp(1, len));
                        let after = text(&d);
                        undo(&mut d, b);
                        prop_assert_eq!(text(&d), before);
                        redo(&mut d, b);
                        prop_assert_eq!(text(&d), after);
                    }
                    Do::Theirs(p, s) => {
                        let e = Edit { at: p.min(len), del: usize::from(p < len), ins: s };
                        d.edit(b, YOU, e).expect("a program's edit");
                        seq += 1;
                    }
                    Do::Undo => {
                        if matches!(undo(&mut d, b), Undone::Nothing | Undone::Gone) {
                            prop_assert_eq!(text(&d), before);
                        }
                    }
                    Do::Redo => {
                        redo(&mut d, b);
                    }
                    Do::Save => match d.save(b) {
                        Ok(()) => {
                            base.clone_from(&before);
                            prop_assert_eq!(
                                eitri::fs::read(b, &path).expect("the file"),
                                before.into_bytes()
                            );
                        }
                        Err(e) => {
                            prop_assert_eq!(e.kind(), villa::Kind::Refused);
                            prop_assert_eq!(text(&d), before);
                        }
                    },
                    Do::SaveAndCrash(written) => {
                        d.sync_journal(b).expect("sync");
                        if let Ok(job) = d.save_job() {
                            if written {
                                job.run(b).expect("the file is written");
                                base.clone_from(&before);
                            }
                            d = restart(b, &sb, &path);
                            prop_assert_eq!(text(&d), before);
                        }
                    }
                    Do::Outside(live) | Do::Switch(live) | Do::Crash(live) => {
                        // a clean document takes the file's text, one with unsaved text keeps its own
                        let clean = matches!(d.state(), DocState::Clean { .. });
                        if matches!(s, Do::Outside(_)) {
                            let now = format!("outside {n}\n");
                            eitri::replace_file(b, &path, now.as_bytes()).expect("another program");
                        }
                        if matches!(s, Do::Switch(_)) {
                            let here = eitri::fs::read(b, &path).expect("the file");
                            let there = std::mem::replace(&mut other, here);
                            eitri::replace_file(b, &path, &there).expect("git writes");
                            branch = if branch == "main" { "fix" } else { "main" };
                            crate::disk::head(b, &sb, branch);
                        }
                        let file = eitri::fs::read_to_string(b, &path).expect("the file");
                        if live {
                            d = crate::disk::look(b, d, &path);
                        } else {
                            d.sync_journal(b).expect("sync");
                            d = restart(b, &sb, &path);
                        }
                        // in a conflict, and every step taken back: nothing is the user's, and the file's text shows
                        let nothing = !clean && text(&d) == file;
                        if !nothing {
                            let want = if clean { &file } else { &before };
                            prop_assert_eq!(&text(&d), want);
                            prop_assert_eq!(matches!(d.state(), DocState::Clean { .. }), clean);
                        } else {
                            prop_assert!(before == base || before == file, "a text is lost");
                        }
                        if clean || nothing {
                            base = file;
                        }
                    }
                    Do::Mine(back) if matches!(d.state(), DocState::Conflicted { .. }) => {
                        let asked = d.state().clone();
                        let same_lines = matches!(
                            asked,
                            DocState::Conflicted { why: Conflict::DiskChanged { .. }, .. }
                        );
                        d = crate::disk::keep_mine(b, d);
                        // with every step taken back there is no line of the user's to keep
                        if matches!(d.state(), DocState::Clean { .. }) {
                            prop_assert!(same_lines && before == base, "a text is lost");
                            let file = eitri::fs::read_to_string(b, &path).expect("the file");
                            prop_assert_eq!(&text(&d), &file);
                            base = file;
                            continue;
                        }
                        let dirty = matches!(d.state(), DocState::Dirty { .. });
                        prop_assert!(dirty);
                        if back && same_lines {
                            undo(&mut d, b);
                            prop_assert_eq!(text(&d), before);
                            prop_assert_eq!(d.state(), &asked);
                        }
                    }
                    Do::Back(_) | Do::Mine(_) => {}
                }
            }
            // no number is drawn twice, over all restarts
            d.sync_journal(b).expect("sync");
            let events = Journal::read_from(b, &root(&sb), d.id, JournalPos::default())
                .expect("the journal reads")
                .0;
            let mut ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
            ids.sort();
            let all = ids.len();
            ids.dedup();
            prop_assert_eq!(ids.len(), all, "a number is used twice ({} program edits)", seq);
            Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}
