//! The streams against the real hub: the real binary on a stand-in machine, an editor (the link, and the journal it writes
//! with `skra`) and the hub that takes the journal into its stream store and publishes the change on the bus.
//!
//! test-pattern: handshake (C): the link's own state says when it is ready, and each wait is on a delivery of the followed
//! store (`skuld::wait_until_async`, whose deadline only bounds a failure).

use crate::support;

use erindi::{Hub as Link, Opts};
use runstav::methods::streams::{
    Events, EventsParams, Journal, JournalDoc, JournalParams, OpenParams, Opened,
};
use skra::{DocId, Event, EventId, Journal as EditorJournal, Op, Version, WriterId};
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;
use straumr::{Delivery, Delta, StoreId};
use support::{FAILED_AFTER, Hub, Root};

const CALL: Duration = Duration::from_secs(30);

/// The next delivery of the followed stores, within 10 s: one that never comes fails the row, naming WHAT.
async fn next(
    changes: &RefCell<tokio::sync::mpsc::UnboundedReceiver<Delivery>>,
    what: &str,
) -> Delivery {
    skuld::wait_until_async(what, 10, || async { changes.borrow_mut().try_recv().ok() }).await
}

/// An editor that opens a project's streams, types into its journal with the hub running, and sees the change on the bus.
#[test]
fn a_real_hub_takes_an_editor_journal_and_publishes_the_change() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async {
            let root = Root::new(b);
            let proj: PathBuf = root.dir.path().join("h").join("proj");
            eitri::fs::create_dir_all_async(&proj).await.unwrap();
            let mut hub = Hub::start(b, &root, 1);
            hub.wait_ready(b, &root.socket(b));
            let link = Link::open_at(
                root.socket(b),
                Opts::default(),
                &saman::Handle::current().unwrap(),
            );
            skuld::wait_until_async("the link is ready", FAILED_AFTER.as_secs(), || async {
                link.state().is_ready().then_some(())
            })
            .await;
            let opened = link
                .call::<_, Opened>(
                    "streams/open",
                    &OpenParams {
                        root: proj.display().to_string(),
                        branch: "main".into(),
                    },
                    CALL,
                )
                .await;
            assert!(opened.is_ok(), "streams/open: {opened:?}");
            let opened = opened.unwrap();
            let journal = link
                .call::<_, Journal>(
                    "streams/journal",
                    &JournalParams {
                        root: proj.display().to_string(),
                        paths: vec!["a.txt".into()],
                        limit: None,
                        cursor: None,
                    },
                    CALL,
                )
                .await;
            assert!(journal.is_ok(), "streams/journal: {journal:?}");
            let journal = journal.unwrap();
            // the answer gives the editor what it cannot know alone: the id of each path's document
            assert_eq!(
                journal.docs,
                [JournalDoc {
                    path: "a.txt".into(),
                    doc: skra::doc_id_of(&proj.join("a.txt")).0,
                    parents: None,
                }]
            );
            let folder = PathBuf::from(journal.folder);
            assert!(
                folder.is_absolute(),
                "the journal folder: {}",
                folder.display()
            );
            let changes = RefCell::new(link.follow(&["streams"]));
            match next(&changes, "the resync to the head").await {
                Delivery::Resync(r) => assert_eq!(r.store, StoreId::from("streams")),
                other => panic!("the first delivery is a resync to the head: {other:?}"),
            }
            // the editor, the journal's one writer, types
            let w = WriterId([7; 16]);
            let doc = DocId(1);
            support::name_journal(b, &folder, doc, &proj.join("a.rs"));
            let j = EditorJournal::open(b, &folder, doc).unwrap();
            let create = Event {
                id: EventId { writer: w, seq: 0 },
                parents: Version::of(Vec::new()),
                task: None,
                time_ms: 0,
                op: Op::Create {
                    doc,
                    path: PathBuf::from("a.rs"),
                    bytes: false,
                },
            };
            let insert = Event {
                id: EventId { writer: w, seq: 1 },
                parents: Version::of(vec![create.id]),
                task: None,
                time_ms: 10,
                op: Op::Insert {
                    doc,
                    pos: 0,
                    text: "fn a() {}\n".into(),
                },
            };
            j.append(b, &create).unwrap();
            j.append(b, &insert).unwrap();
            j.sync(b).unwrap();
            // the record that names the file may be a take of its own, which has no document
            loop {
                match next(&changes, "the change of the take").await {
                    Delivery::Change(c) => {
                        assert_eq!(c.store, StoreId::from("streams"));
                        match c.delta {
                            Delta::Streams { streams, docs } => {
                                assert!(!streams.is_empty(), "{docs:?}");
                                if !docs.is_empty() {
                                    break;
                                }
                            }
                            other => panic!("a stream change names its streams: {other:?}"),
                        }
                    }
                    other => panic!("a take is one change: {other:?}"),
                }
            }
            let events = link
                .call::<_, Events>(
                    "streams/events",
                    &EventsParams {
                        stream: opened.trunk,
                        doc: None,
                        from: Vec::new(),
                        limit: None,
                        cursor: None,
                    },
                    CALL,
                )
                .await;
            assert!(events.is_ok(), "streams/events: {events:?}");
            assert_eq!(events.unwrap().events.len(), 2, "the create and the insert");
            hub.end(b);
        })
    })
    .unwrap()
}
