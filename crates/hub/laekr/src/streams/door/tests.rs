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
    let (docs, of) = named(&evs, live, |_| true);
    let paths = |doc| docs[&doc].paths.iter().collect::<Vec<_>>();
    assert_eq!(paths(A), [Path::new("new.txt"), Path::new("old.txt")]);
    assert_eq!(paths(B), [Path::new("b.txt")]);
    assert_eq!(docs[&A].made, Some(("old.txt".into(), true)));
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
    let (_, of) = named(&evs, BTreeMap::new(), |_| true);
    for seq in 1..=5 {
        assert_eq!(of[&id(seq)], BTreeSet::from([A]), "event {seq}");
    }
}

/// Pattern D. A document whose making is not in the events has no known folder, so nothing says that it may be shown.
#[test]
fn a_document_with_no_begin_says_so() {
    let live = BTreeMap::from([("a.txt".into(), A)]);
    let (docs, _) = named(&events(vec![insert(A)]), live, |_| true);
    assert_eq!(docs[&A].made, None);
    assert_eq!(docs[&A].paths, BTreeSet::from(["a.txt".into()]));
}
