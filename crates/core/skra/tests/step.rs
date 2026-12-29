//! A step (one key press at every cursor) in the journal: one record, read as its events, dropped whole when it is torn;
//! and the text that the events stand on, which the journal keeps itself.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME.

use std::path::{Path, PathBuf};

use skra::{
    Caret, Disk, DocId, EventId, Head, Journal, JournalPos, Keep, Made, Op, Record, Segment,
    Settled, Step, StepEdit, StepKind, Unsaved, Version, WriterId, content_hash, decode, encode,
};

const ME: WriterId = WriterId([7; 16]);
const DOC: DocId = DocId(21);

/// A step of ME from the number `seq`: each change is (place, deleted, inserted), the last place first.
fn step(seq: u64, edits: &[(usize, &str, &str)]) -> Step {
    let carets: Vec<Caret> = edits
        .iter()
        .map(|(at, ..)| Caret {
            anchor: *at,
            head: *at,
        })
        .collect();
    Step {
        doc: DOC,
        first: EventId { writer: ME, seq },
        parents: Version::default(),
        time_ms: 5,
        kind: StepKind::Typed { continues: false },
        user: true,
        made: Made::Typed,
        group: None,
        line: 0,
        edits: edits
            .iter()
            .map(|(at, del, ins)| StepEdit {
                at: *at,
                del: (*del).into(),
                ins: (*ins).into(),
                ..StepEdit::default()
            })
            .collect(),
        before: carets.clone(),
        after: carets,
    }
}

/// The document's text `text` up to the event `upto`, which its file has: the journal keeps it.
fn keep_text(b: &saman::Blocking, j: &Journal, upto: Option<EventId>, text: &str) {
    let bytes = text.as_bytes().to_vec();
    let s = Settled {
        doc: DOC,
        path: None,
        upto,
        seqs: Vec::new(),
        saved: true,
        hash: content_hash(&bytes),
        len: bytes.len(),
        text: Box::new(move || Ok(bytes)),
    };
    let done = j.settle(b, s, Keep::Text, JournalPos::default());
    assert!(done.expect("the text is kept"));
}

fn root(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

fn segment(root: &Path, n: u32) -> PathBuf {
    root.join(format!("{:016x}/{n:04}.seg", DOC.0))
}

/// What a restart reads, with a file that has the hash `file`.
fn unsaved(b: &saman::Blocking, root: &Path, file: &[u8]) -> Unsaved {
    let now = content_hash(file);
    Journal::read_unsaved(b, root, DOC, &|h| Ok(*h == now)).expect("the journal reads")
}

/// The events of `ops` as the model applies them: the text of `text` after the ops.
fn apply(text: &str, ops: impl IntoIterator<Item = Op>) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    for op in ops {
        match op {
            Op::Insert { pos, text, .. } => {
                chars.splice(pos..pos, text.chars());
            }
            Op::Delete { pos, len, text, .. } => {
                let gone: String = chars.splice(pos..pos + len, []).collect();
                assert_eq!(gone, text, "a delete names what it takes");
            }
            other => panic!("a step makes only text events: {other:?}"),
        }
    }
    chars.into_iter().collect()
}

#[test]
fn a_step_is_a_delete_and_an_insert_for_each_change_and_each_stands_on_the_one_before() {
    let s = step(4, &[(6, "cc", "Z"), (3, "bé", ""), (0, "", "Y")]);
    let events = s.events();
    assert_eq!(
        events.iter().map(|e| e.id.seq).collect::<Vec<_>>(),
        [4, 5, 6, 7]
    );
    assert_eq!(s.count(), 4);
    assert_eq!(s.last(), EventId { writer: ME, seq: 7 });
    assert_eq!(events[0].parents, s.parents);
    for w in events.windows(2) {
        assert_eq!(w[1].parents, Version(vec![w[0].id]));
    }
    assert_eq!(
        apply("aa bé cc", events.into_iter().map(|e| e.op)),
        "Yaa  Z",
        "the places are those of the text before the step"
    );
}

#[test]
fn a_step_is_one_record_and_a_torn_one_is_dropped_whole() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = Journal::open(b, &root, DOC).expect("opens");
        j.append_step(b, &step(0, &[(2, "", "x"), (1, "", "x")]))
            .expect("the first");
        j.sync(b).expect("sync");
        let whole = eitri::fs::metadata(b, segment(&root, 0))
            .expect("the segment")
            .len();
        let after_first = j.pos();
        j.append_step(
            b,
            &step(2, &[(4, "b", "yy"), (2, "x", "yy"), (0, "", "yy")]),
        )
        .expect("the second");
        j.sync(b).expect("sync");
        let all = j.pos();
        assert_eq!(
            Segment::reader(
                b,
                segment(&root, 0).parent().expect("a folder"),
                "0000.seg",
                0
            )
            .count(),
            2,
            "one record for each step"
        );
        let (events, pos) =
            Journal::read_from(b, &root, DOC, JournalPos::default()).expect("the hub reads");
        assert_eq!((events.len(), pos), (7, all), "two events, then five");
        let got = unsaved(b, &root, b"");
        assert_eq!(got.events.len(), 7);
        assert_eq!(
            got.steps.keys().map(|id| id.seq).collect::<Vec<_>>(),
            [0, 2]
        );
        assert_eq!(got.seqs.get(&ME), Some(&7), "no number is used twice");
        assert_eq!(
            Journal::next_seqs(b, &root).expect("the numbers").get(&ME),
            Some(&7)
        );
        // the disk took only a part of the second step: each length gives the first one, whole
        drop(j);
        let bytes = eitri::fs::read(b, segment(&root, 0)).expect("the bytes");
        for cut in [whole + 1, whole + 9, bytes.len() as u64 - 1] {
            eitri::fs::write(b, segment(&root, 0), &bytes[..cut as usize]).expect("a torn file");
            let (events, pos) =
                Journal::read_from(b, &root, DOC, JournalPos::default()).expect("the hub reads");
            assert_eq!(
                (events.len(), pos),
                (2, after_first),
                "cut at {cut}: the step is not there in part"
            );
            assert_eq!(unsaved(b, &root, b"").steps.len(), 1);
        }
    })
    .unwrap();
}

#[test]
fn a_step_of_a_thousand_cursors_keeps_its_text_once() {
    let word = "a long word that many cursors type at the same time";
    let edits: Vec<(usize, &str, &str)> = (0..1000).rev().map(|i| (i * 40, "", word)).collect();
    let mut payload = Vec::new();
    encode(&Record::Step(step(0, &edits)), &mut payload);
    assert!(
        payload.len() > 1000 && payload.len() < 16 * 1000,
        "{} bytes for a thousand places and {} bytes of text",
        payload.len(),
        word.len()
    );
}

#[test]
fn the_journal_gives_the_text_of_the_base_after_saves_and_a_retire() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = Journal::open(b, &root, DOC).expect("opens");
        let hash = content_hash(b"one");
        j.base_text(b, DOC, hash, None, Box::new(|| Ok(b"one".to_vec())))
            .expect("the base");
        j.append_step(b, &step(0, &[(3, "", " two")]))
            .expect("typed");
        j.sync(b).expect("sync");
        let got = unsaved(b, &root, b"another text");
        assert_eq!((got.base, got.text), (Some(hash), Some(b"one".to_vec())));
        assert!(got.since.is_empty());

        // a save that writes no text of its own: the text before it and what it saved give the text of the base
        let seqs = vec![(ME, 1)];
        let upto = Some(EventId { writer: ME, seq: 0 });
        let saved = content_hash(b"one two");
        j.saving(DOC, upto, saved, seqs.clone()).expect("intent");
        j.mark_saved(b, DOC, upto, seqs).expect("saved");
        j.append_step(b, &step(1, &[(7, "", "!")])).expect("typed");
        j.sync(b).expect("sync");
        let got = unsaved(b, &root, b"another text");
        assert_eq!(got.base, Some(saved));
        assert_eq!(got.events.len(), 1, "only what is after the save");
        let base = String::from_utf8(got.text.expect("the text")).expect("utf-8");
        assert_eq!(
            apply(&base, got.since.into_iter().map(|e| e.op)),
            "one two",
            "the text with the hash of the base"
        );

        // the next save writes the text: the segments before it are not needed
        let upto = Some(EventId { writer: ME, seq: 1 });
        let saved = content_hash(b"one two!");
        j.saving(DOC, upto, saved, vec![(ME, 2)]).expect("intent");
        j.mark_saved(b, DOC, upto, vec![(ME, 2)]).expect("saved");
        keep_text(b, &j, upto, "one two!");
        j.append_step(b, &step(2, &[(0, "", ">")])).expect("typed");
        let end = JournalPos {
            segment: u32::MAX,
            offset: 0,
        };
        assert_eq!(j.retire(b, end).expect("retires"), 1, "the first segment");
        let got = unsaved(b, &root, b"another text");
        assert_eq!(got.base, Some(saved));
        assert_eq!(got.text, Some(b"one two!".to_vec()));
        assert_eq!((got.since.len(), got.events.len()), (0, 1));
    })
    .unwrap();
}

/// The text is written again at a save only when that costs less than what was typed since: a large file is not copied to
/// the journal at each save.
#[test]
fn a_save_of_a_large_text_writes_it_again_only_after_as_much_typing() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = Journal::open(b, &root, DOC).expect("opens");
        let big = "x".repeat(200_000);
        let bytes = big.clone().into_bytes();
        let hash = content_hash(&bytes);
        j.base_text(b, DOC, hash, None, Box::new(move || Ok(bytes)))
            .expect("the base");
        let texts = |n: u32| {
            let dir = segment(&root, 0);
            Segment::reader(
                b,
                dir.parent().expect("a folder"),
                &format!("{n:04}.seg"),
                0,
            )
            .filter(|r| matches!(r, Ok((_, Record::Text { .. }))))
            .count()
        };
        let save = |seq: u64, typed: &str| {
            j.append_step(b, &step(seq, &[(0, "", typed)]))
                .expect("typed");
            let upto = Some(EventId { writer: ME, seq });
            j.mark_saved(b, DOC, upto, vec![(ME, seq + 1)])
                .expect("saved");
            keep_text(b, &j, upto, &big);
            j.sync(b).expect("sync");
        };
        save(0, "a word");
        save(1, &"y".repeat(big.len()));
        assert_eq!(
            [texts(0), texts(1), texts(2)],
            [1, 0, 1],
            "the base, nothing after a word, the text after as much typing"
        );
    })
    .unwrap();
}

#[test]
fn a_text_that_is_the_files_again_has_a_save_point_and_nothing_unsaved() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = Journal::open(b, &root, DOC).expect("opens");
        let hash = content_hash(b"one");
        j.base_text(b, DOC, hash, None, Box::new(|| Ok(b"one".to_vec())))
            .expect("the base");
        j.append_step(b, &step(0, &[(3, "", "!")])).expect("typed");
        let mut undo = step(1, &[(3, "!", "")]);
        undo.kind = StepKind::Undo {
            of: EventId { writer: ME, seq: 0 },
        };
        j.append_step(b, &undo).expect("taken back");
        j.settled(b, DOC, Some(undo.last()), hash, vec![(ME, 2)])
            .expect("the save point");
        j.sync(b).expect("sync");
        let got = unsaved(b, &root, b"another text");
        assert!(got.events.is_empty(), "nothing is unsaved");
        assert_eq!(got.base, Some(hash));
        assert_eq!(got.seqs.get(&ME), Some(&2));
    })
    .unwrap();
}

/// A record of a later version of the editor says a kind of step that this one does not know: the step stays whole.
#[test]
fn an_unknown_how_is_read_as_other() {
    let mut s = step(3, &[(2, "a", "b")]);
    s.made = Made::Command("zq9".into());
    s.group = Some([4; 16]);
    s.line = 77;
    let mut payload = Vec::new();
    encode(&Record::Step(s.clone()), &mut payload);
    // the number of a command, then its name: three chars, three bytes
    let named = [6, 3, 3, b'z', b'q', b'9'];
    let at = payload
        .windows(named.len())
        .position(|w| w == named)
        .expect("the name is in the record");
    payload[at] = 200;
    s.made = Made::Other;
    assert_eq!(decode(&payload).expect("the step is read"), Record::Step(s));
}

fn records(b: &saman::Blocking, root: &Path) -> Vec<Record> {
    let mut out = Vec::new();
    for n in 0..9 {
        let seg = segment(root, n);
        if eitri::fs::is_file(b, &seg) {
            let dir = seg.parent().expect("a folder");
            let all = Segment::reader(b, dir, &format!("{n:04}.seg"), 0);
            out.extend(all.map(|r| r.expect("a whole record").1));
        }
    }
    out
}

#[test]
fn a_base_and_a_save_say_branch_and_time() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = Journal::open(b, &root, DOC).expect("opens");
        let head = |branch: &str| Head {
            branch: Some(format!("refs/heads/{branch}")),
            commit: Some("0123abcd".into()),
        };
        j.at_head(Some(head("main")));
        let hash = content_hash(b"one");
        j.base_text(b, DOC, hash, None, Box::new(|| Ok(b"one".to_vec())))
            .expect("the base");
        j.append_step(b, &step(0, &[(3, "", "!")])).expect("typed");
        j.at_head(Some(head("fix/replies")));
        let upto = Some(EventId { writer: ME, seq: 0 });
        j.saving(DOC, upto, content_hash(b"one!"), vec![(ME, 1)])
            .expect("intent");
        j.sync(b).expect("sync");
        let said: Vec<(Option<Head>, bool)> = records(b, &root)
            .into_iter()
            .filter_map(|r| match r {
                Record::Base { head, time_ms, .. } | Record::Saving { head, time_ms, .. } => {
                    Some((head, time_ms > 0))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            said,
            [
                (Some(head("main")), true),
                (Some(head("fix/replies")), true)
            ]
        );
        assert_eq!(
            unsaved(b, &root, b"one!").head,
            Some(head("fix/replies")),
            "a restart knows the branch of the text"
        );
    })
    .unwrap();
}

/// The file got another text, which the document took. With nothing typed there is nothing to bring back; with typed text
/// only that is not saved, and it stands on both.
#[test]
fn a_disk_step_is_not_unsaved_after_a_restart() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = root(&sb);
        let j = Journal::open(b, &root, DOC).expect("opens");
        let hash = content_hash(b"one");
        j.base_text(b, DOC, hash, None, Box::new(|| Ok(b"one".to_vec())))
            .expect("the base");
        let took = |seq: u64, text: &'static str, edit: (usize, &str, &str), clean: bool| {
            let mut s = step(seq, &[edit]);
            s.first.writer = WriterId([9; 16]);
            s.made = Made::Disk;
            s.user = false;
            let d = Disk {
                doc: DOC,
                path: None,
                edits: if clean { Vec::new() } else { s.edits.clone() },
                step: Some(s),
                file: content_hash(text.as_bytes()),
                clean,
                head: None,
                time_ms: 1,
            };
            j.append_disk(b, d, Box::new(move || Ok(text.into())))
                .expect("the text of the disk");
            j.sync(b).expect("sync");
        };
        took(0, "one two", (3, "", " two"), true);
        let got = unsaved(b, &root, b"one two");
        assert!(!got.is_some(), "nothing is unsaved: {got:?}");
        assert_eq!(got.base, Some(content_hash(b"one two")));

        j.append_step(b, &step(0, &[(0, "", "my ")]))
            .expect("typed");
        took(1, "one two three", (10, "", " three"), false);
        let got = unsaved(b, &root, b"one two three");
        assert_eq!(
            got.draft().expect("the text"),
            Some(skra::Draft {
                text: b"my one two three".to_vec(),
                file: Some(content_hash(b"one two three")),
            }),
            "what the document shows, and the file that it stands on"
        );
        let base = String::from_utf8(got.text.expect("the text")).expect("utf-8");
        let base = apply(&base, got.since.into_iter().map(|e| e.op));
        assert_eq!(base, "one two");
        assert_eq!(
            apply(&base, got.events.into_iter().map(|e| e.op)),
            "my one two three"
        );
        assert_eq!(
            got.disk.last().map(|t| t.file),
            Some(content_hash(b"one two three")),
            "the text that the file has is known"
        );
    })
    .unwrap();
}

/// The text of a document now is the one that its events stand on with them on it, or none: never another one.
#[test]
fn a_draft_is_the_whole_text_or_none() {
    let typed = || Unsaved {
        events: step(0, &[(3, "", "!"), (0, "o", "O")]).events(),
        base: Some(content_hash(b"one")),
        text: Some(b"one".to_vec()),
        ..Unsaved::default()
    };
    let draft = |u: Unsaved| u.draft().expect("the events apply");
    let of = |file| {
        Some(skra::Draft {
            text: b"One!".to_vec(),
            file,
        })
    };
    assert_eq!(draft(typed()), of(Some(content_hash(b"one"))));
    // the journal started again with the whole text: its file had another one, or was not there
    for file in [None, Some(content_hash(b"old"))] {
        let over = Some(skra::Over { file, upto: None });
        assert_eq!(draft(Unsaved { over, ..typed() }), of(file));
    }
    let base = Some(content_hash(b"another"));
    assert_eq!(draft(Unsaved { base, ..typed() }), None);
    assert_eq!(
        draft(Unsaved {
            text: None,
            ..typed()
        }),
        None
    );
    let aside = step(9, &[(0, "", "x")]).events();
    assert_eq!(draft(Unsaved { aside, ..typed() }), None);
}
