//! The document's state (`skjal::DocState`): the one enum, its events, and the one writer `Document::transition`. An edit
//! makes it dirty since that event, a save runs `Saving` up to its last event, an edit made while saving is kept, a failed
//! save is conflicted with its kind, a read-only document refuses edits and saves, `Close` works from every state but
//! `Closed`, and `Closed` takes nothing.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME.

use std::path::PathBuf;

use skjal::{CloseWhy, Conflict, DocEvent, DocState, Document, ReadOnlyWhy};
use skra::{DocId, EventId, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);

fn ins(at: usize, s: &str) -> Edit {
    Edit {
        at,
        del: 0,
        ins: s.into(),
    }
}

fn file(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    eitri::replace_file(b, &p, text.as_bytes()).expect("write the file");
    p
}

/// The id of the document's last event.
fn last(d: &Document) -> EventId {
    *d.version().0.last().expect("the document has an event")
}

fn id(n: u64) -> EventId {
    EventId { writer: ME, seq: n }
}

#[test]
fn an_edit_of_a_clean_document_makes_it_dirty_since_that_event() {
    saman::entry(|b| {
        let mut d = Document::untitled(DocId(1));
        assert_eq!(d.state(), &DocState::Clean { v: None });
        d.edit(b, ME, ins(0, "a")).expect("the edit");
        let first = last(&d);
        assert_eq!(d.state(), &DocState::Dirty { since: first });
        d.edit(b, ME, ins(1, "b")).expect("the second edit");
        assert_eq!(
            d.state(),
            &DocState::Dirty { since: first },
            "a second edit keeps the first unsaved event"
        );
    })
    .unwrap();
}

#[test]
fn a_save_of_a_dirty_document_is_saving_upto_its_last_event() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d = Document::open_file(b, &file(b, &sb, "a.txt", "x"), false).expect("open");
        d.edit(b, ME, ins(0, "a")).expect("the edit");
        let first = last(&d);
        d.edit(b, ME, ins(1, "b")).expect("the second edit");
        let upto = last(&d);
        d.transition(DocEvent::SaveStarted { upto: Some(upto) })
            .expect("a dirty document saves");
        assert_eq!(
            d.state(),
            &DocState::Saving {
                since: Some(first),
                upto: Some(upto),
                edited: None
            }
        );
    })
    .unwrap();
}

#[test]
fn an_edit_while_saving_ends_dirty_after_saved() {
    saman::entry(|b| {
        let mut d = Document::untitled(DocId(2));
        d.edit(b, ME, ins(0, "a")).expect("the edit");
        let upto = last(&d);
        d.transition(DocEvent::SaveStarted { upto: Some(upto) })
            .expect("the save starts");
        d.edit(b, ME, ins(1, "b")).expect("an edit while saving");
        let during = last(&d);
        assert!(
            matches!(d.state(), DocState::Saving { edited: Some(e), .. } if *e == during),
            "the edit is kept: {:?}",
            d.state()
        );
        d.transition(DocEvent::Saved).expect("the save ends");
        assert_eq!(d.state(), &DocState::Dirty { since: during });
        // without an edit meanwhile, the end is clean at the event the save reached
        d.transition(DocEvent::SaveStarted { upto: Some(during) })
            .expect("the second save starts");
        d.transition(DocEvent::Saved).expect("it ends");
        assert_eq!(d.state(), &DocState::Clean { v: Some(during) });
    })
    .unwrap();
}

#[test]
fn a_failed_save_is_conflicted_with_its_kind() {
    saman::entry(|b| {
        let mut d = Document::untitled(DocId(3));
        d.edit(b, ME, ins(0, "a")).expect("the edit");
        let first = last(&d);
        d.transition(DocEvent::SaveStarted { upto: Some(first) })
            .expect("the save starts");
        d.transition(DocEvent::SaveFailed {
            kind: villa::Kind::Io,
        })
        .expect("the failure is taken");
        assert_eq!(
            d.state(),
            &DocState::Conflicted {
                why: Conflict::SaveFailed {
                    kind: villa::Kind::Io
                },
                since: Some(first)
            }
        );
    })
    .unwrap();
}

#[test]
fn a_read_only_document_refuses_edited_and_save_started() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d = Document::open_file(b, &file(b, &sb, "ro.txt", "x"), true).expect("open");
        assert_eq!(
            d.state(),
            &DocState::ReadOnly {
                why: ReadOnlyWhy::Mapped
            }
        );
        assert!(d.read_only());
        for ev in [
            DocEvent::Edited { id: id(0) },
            DocEvent::SaveStarted { upto: None },
        ] {
            let e = d.transition(ev).expect_err("a read-only document refuses");
            assert_eq!(e.kind(), villa::Kind::Refused);
        }
        assert_eq!(
            d.state(),
            &DocState::ReadOnly {
                why: ReadOnlyWhy::Mapped
            },
            "a refused event changes nothing"
        );
    })
    .unwrap();
}

#[test]
fn close_is_allowed_from_every_state_but_closed() {
    let states = [
        DocState::Opening { path: None },
        DocState::Clean { v: None },
        DocState::Dirty { since: id(0) },
        DocState::Saving {
            since: Some(id(0)),
            upto: Some(id(1)),
            edited: None,
        },
        DocState::Conflicted {
            why: Conflict::OutsideChange { hash: None },
            since: None,
        },
        DocState::ReadOnly {
            why: ReadOnlyWhy::Perm,
        },
    ];
    for s in states {
        assert_eq!(
            s.next(&DocEvent::Close(CloseWhy::User)).expect("close"),
            DocState::Closed {
                why: CloseWhy::User
            },
            "close from {}",
            s.name()
        );
    }
    let closed = DocState::Closed {
        why: CloseWhy::User,
    };
    let e = closed
        .next(&DocEvent::Close(CloseWhy::Deleted))
        .expect_err("a closed document closes no more");
    assert_eq!(e.kind(), villa::Kind::Refused);
}

#[test]
fn closed_takes_no_event() {
    let closed = DocState::Closed {
        why: CloseWhy::OpenFailed(villa::Kind::NotFound),
    };
    let events = [
        DocEvent::Loaded { ro: None },
        DocEvent::Restored {
            unsaved: None,
            outside: None,
        },
        DocEvent::Edited { id: id(0) },
        DocEvent::SaveStarted { upto: None },
        DocEvent::Saved,
        DocEvent::SaveFailed {
            kind: villa::Kind::Io,
        },
        DocEvent::DiskChanged { hash: None },
        DocEvent::Reloaded { v: None },
        DocEvent::KeepMine,
        DocEvent::Close(CloseWhy::User),
    ];
    for ev in events {
        let e = closed
            .next(&ev)
            .expect_err("a closed document takes nothing");
        assert_eq!(e.kind(), villa::Kind::Refused, "{ev:?}");
    }
}
