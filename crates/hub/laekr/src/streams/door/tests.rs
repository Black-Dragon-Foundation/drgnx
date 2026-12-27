//! Which documents a stream's events and names say something of.

use super::*;
use skra::WriterId;

const W: WriterId = WriterId([7; 16]);
const A: DocId = DocId(1);
const B: DocId = DocId(2);

fn id(seq: u64) -> EventId {
    EventId { writer: W, seq }
}

/// One event for each of OPS, numbered from 1.
fn events(ops: Vec<Op>) -> Vec<Event> {
    let of = |(seq, op)| Event {
        id: id(seq),
        parents: Version::default(),
        task: None,
        time_ms: 0,
        op,
    };
    (1..).zip(ops).map(of).collect()
}

fn create(doc: DocId, path: &str) -> Op {
    Op::Create {
        doc,
        path: path.into(),
        bytes: false,
    }
}

fn insert(doc: DocId) -> Op {
    Op::Insert {
        doc,
        pos: 0,
        text: "x".into(),
    }
}

/// Pattern D. Catches: a file that the list keeps out by its old name is shown after a rename.
#[test]
fn a_renamed_document_keeps_each_name_that_it_had() {
    let rename = Op::Rename {
        from: "old.txt".into(),
        to: "new.txt".into(),
    };
    let evs = events(vec![create(A, "old.txt"), create(B, "b.txt"), rename]);
    let live = BTreeMap::from([("new.txt".into(), A), ("b.txt".into(), B)]);
    let (docs, of) = named(&evs, live, |_, _| vec![Source::Unknown]);
    let paths = |doc| docs[&doc].paths.iter().collect::<Vec<_>>();
    assert_eq!(paths(A), [Path::new("new.txt"), Path::new("old.txt")]);
    assert_eq!(paths(B), [Path::new("b.txt")]);
    assert_eq!(of[&id(3)], BTreeSet::from([A]));
}

/// Pattern D. Catches: an event that names another event, and so a document only by it, passes as one of no document.
#[test]
fn an_event_about_another_event_is_of_its_document() {
    let conflict = Op::Conflict {
        doc: A,
        base: Version::default(),
        sides: [vec![id(2)], vec![]],
        lines: 0..1,
    };
    let resolve = Op::Resolve {
        conflict: id(3),
        keep: vec![id(2)],
    };
    let redact = Op::Redact { target: id(2) };
    let evs = events(vec![
        create(A, "a.txt"),
        insert(A),
        conflict,
        resolve,
        redact,
    ]);
    let (_, of) = named(&evs, BTreeMap::new(), |_, _| vec![Source::Unknown]);
    for seq in 1..=5 {
        assert_eq!(of[&id(seq)], BTreeSet::from([A]), "event {seq}");
    }
}

/// Pattern D. Catches: the folder of one writer taken for the text of another one in the same document.
#[test]
fn each_writer_of_a_text_is_named_with_its_document() {
    let evs = events(vec![
        create(A, "a.txt"),
        insert(A),
        create(B, "b.txt"),
        insert(A),
    ]);
    let at = |ev: &Event, _| vec![Source::Folder(format!("/p{}", ev.id.seq).into())];
    let (docs, _) = named(&evs, BTreeMap::new(), at);
    let folders = |ns: &[u64]| {
        ns.iter()
            .map(|n| Source::Folder(format!("/p{n}").into()))
            .collect()
    };
    assert_eq!(docs[&A].from, folders(&[1, 2, 4]));
    assert_eq!(docs[&B].from, folders(&[3]));
}

/// Pattern D. A document that no event wrote text of has no source, so nothing says that it may be shown.
#[test]
fn a_document_with_no_begin_has_no_source() {
    let live = BTreeMap::from([("a.txt".into(), A)]);
    let (docs, _) = named(&[], live, |_, _| vec![Source::Unknown]);
    assert_eq!(docs[&A].from, BTreeSet::new());
    assert_eq!(docs[&A].paths, BTreeSet::from(["a.txt".into()]));
}

/// Pattern D. The first events of a document can be folded in a snapshot, whose text has no writer. Catches: a document that is
/// shown because the writer of its last change is known.
#[test]
fn a_document_whose_first_events_are_folded_has_an_unknown_source() {
    let evs = events(vec![insert(A), create(B, "b.txt"), insert(B)]);
    let known = Source::Folder("/p".into());
    let (docs, _) = named(&evs, BTreeMap::new(), |_, _| vec![known.clone()]);
    let folded = BTreeSet::from([known.clone(), Source::Unknown]);
    assert_eq!(docs[&A].from, folded);
    assert_eq!(docs[&B].from, BTreeSet::from([known]));
}

/// Pattern D. What each kind of writer says of its folder. Catches: a writer with no folder that passes as one with a folder.
#[test]
fn only_a_writer_that_names_a_folder_has_a_source() {
    let of = |kind, name: &str, machine: &str| {
        from_spec(Some(WriterSpec {
            kind,
            name: name.into(),
            machine: machine.into(),
        }))
    };
    let folder = Some(Source::Folder("/p".into()));
    assert_eq!(of(WriterKind::Outside, "outside:disk", "/p"), folder);
    assert_eq!(
        of(WriterKind::Outside, "outside:disk", "local"),
        Some(Source::Unknown)
    );
    assert_eq!(of(WriterKind::Agent, "a1", "hub"), Some(Source::Unknown));
    assert_eq!(of(WriterKind::Agent, "a1", "/p"), folder);
    assert_eq!(of(WriterKind::Outside, "ext:claude:1-ab", "/p"), folder);
    assert_eq!(of(WriterKind::Person, "user", "hub"), Some(Source::Unknown));
    assert_eq!(
        of(WriterKind::Git, "git:abc", "local"),
        Some(Source::Unknown)
    );
    assert_eq!(of(WriterKind::Hub, "hub", "hub"), None);
    assert_eq!(from_spec(None), Some(Source::Unknown));
}
