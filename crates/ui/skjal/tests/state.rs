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
                edited: None,
                changed: None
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
        let hash = [7; 32];
        d.transition(DocEvent::Saved { hash })
            .expect("the save ends");
        assert_eq!(d.state(), &DocState::Dirty { since: during });
        // without an edit meanwhile, the end is clean at the event the save reached
        d.transition(DocEvent::SaveStarted { upto: Some(during) })
            .expect("the second save starts");
        d.transition(DocEvent::Saved { hash }).expect("it ends");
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
        d.transition(failed()).expect("the failure is taken");
        assert_eq!(
            d.state(),
            &DocState::Conflicted {
                why: Conflict::SaveFailed {
                    kind: villa::Kind::Io,
                    why: "the disk is full".into(),
                },
                since: Some(first)
            }
        );
    })
    .unwrap();
}

/// The state after EVENTS, from a document with one unsaved event.
fn after(events: &[DocEvent]) -> villa::Result<DocState> {
    let mut s = DocState::Dirty { since: id(0) };
    for ev in events {
        s = s.next(ev)?;
    }
    Ok(s)
}

const OURS: [u8; 32] = [7; 32];
const THEIRS: [u8; 32] = [8; 32];

fn save() -> DocEvent {
    DocEvent::SaveStarted { upto: Some(id(0)) }
}

fn failed() -> DocEvent {
    DocEvent::SaveFailed {
        kind: villa::Kind::Io,
        why: "the disk is full".into(),
    }
}

fn outside(why: Conflict) -> DocEvent {
    DocEvent::Outside { why }
}

fn seen(hash: [u8; 32]) -> DocEvent {
    outside(Conflict::DiskChanged { hash })
}

#[test]
fn a_disk_change_during_a_save_is_never_ignored() {
    let saved = DocEvent::Saved { hash: OURS };
    for (what, end) in [("written", &saved), ("failed", &failed())] {
        for why in [Conflict::DiskChanged { hash: THEIRS }, Conflict::Gone] {
            assert_eq!(
                after(&[save(), outside(why.clone()), end.clone()]).expect("the save ends"),
                DocState::Conflicted {
                    why: why.clone(),
                    since: Some(id(0))
                },
                "a save that was {what}, and the file seen as {why:?}"
            );
        }
    }
    // the last look counts: the file was changed, and the save wrote over it after that
    assert_eq!(
        after(&[save(), seen(THEIRS), seen(OURS), saved]).expect("the save ends"),
        DocState::Clean { v: Some(id(0)) }
    );
}

#[test]
fn the_editors_own_save_is_not_an_outside_change() {
    let saved = DocEvent::Saved { hash: OURS };
    assert_eq!(
        after(&[save(), seen(OURS), saved.clone()]).expect("the save ends"),
        DocState::Clean { v: Some(id(0)) },
        "the file event came before the end of the save"
    );
    assert_eq!(
        after(&[save(), saved, DocEvent::DiskSame]).expect("the save ends"),
        DocState::Clean { v: Some(id(0)) },
        "and after it"
    );
}

#[test]
fn no_save_starts_from_a_conflict_without_a_choice() {
    let conflict = after(&[seen(THEIRS)]).expect("a conflict");
    let e = conflict
        .next(&save())
        .expect_err("the file has a text that the user did not see");
    assert_eq!(e.kind(), villa::Kind::Refused);
    assert!(matches!(
        after(&[seen(THEIRS), DocEvent::KeepMine, save()]),
        Ok(DocState::Saving { .. })
    ));
    // the file has its old text again, or its changes came in: there is nothing to choose
    for end in [DocEvent::DiskSame, DocEvent::TookIn] {
        assert_eq!(
            after(&[seen(THEIRS), end]).expect("no conflict"),
            DocState::Dirty { since: id(0) }
        );
    }
    // a save that failed changed nothing: it may be tried again
    assert!(matches!(
        after(&[save(), failed(), save()]),
        Ok(DocState::Saving { .. })
    ));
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
            changed: None,
        },
        DocState::Conflicted {
            why: Conflict::Gone,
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
        DocEvent::Saved { hash: [0; 32] },
        DocEvent::BackToSaved { v: None },
        DocEvent::DiskSame,
        failed(),
        outside(Conflict::Gone),
        DocEvent::TookIn,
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
