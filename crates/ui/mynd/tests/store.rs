//! The document store (`mynd::DocStore`): the one owner of the app's documents and the views' cursors over them, Send
//! and Sync, so an extension edits from its own thread with no wait on the UI thread. Its one writer is
//! `DocStore::edit`; each edit is one version on the bus, and the UI sees it by following the bus
//! (`Documents::follow`, which never assumes it saw every change). A save takes its job under the store's lock, writes
//! the file off it, and lands its receipt under it.
//! test-pattern: documents from files in the sandbox's HOME; edit from an extension thread and the UI thread (or save
//! between edits), then read the text, the versions, the view's version and rows, the file and a restart's text.

use crate::common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use common::engine;
use mynd::{DocStore, Documents};
use proptest::prelude::*;
use skjal::Document;
use skjal::surface::Surface;
use skra::{DocId, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const EXT: WriterId = WriterId([9; 16]);

fn ins(at: usize, s: &str) -> Edit {
    Edit {
        at,
        del: 0,
        ins: s.into(),
    }
}

/// A document over a file NAME holding TEXT in HOME, with its journal under HOME's `journal`.
fn file_doc(b: &saman::Blocking, home: &Path, name: &str, text: &str) -> (Document, PathBuf) {
    let p = home.join(name);
    eitri::replace_file(b, &p, text.as_bytes()).expect("write the file");
    let d = Document::open_file(b, &p, false)
        .expect("open the file")
        .with_journal_root(home.join("journal"));
    (d, p)
}

/// View V's version now (read through a formula of a slab of its own, dropped after).
fn version_of(e: &mut tafl::Engine, v: tafl::Obj<mynd::view::ViewModel>) -> u64 {
    let s = e.slab(tafl::InstanceKey {
        doc: std::sync::Arc::from("test"),
        path: std::sync::Arc::from(&[][..]),
    });
    let f = e.formula(s, tafl::Stage::Formula, move |r| v.get(r).version);
    let n = e.pull(f);
    e.drop_slab(s);
    n
}

/// The text of document DOC in STORE.
fn text_of(store: &DocStore, doc: DocId) -> String {
    store.text(doc.0, 0, usize::MAX).expect("the text")
}

#[test]
fn the_store_and_its_documents_are_send_and_sync() {
    saman::entry(|_b| {
        fn shared<T: Send + Sync + 'static>() {}
        shared::<skjal::Docs>();
        shared::<DocStore>();
        let s = DocStore::new();
        let id = s.open(Document::untitled(DocId(1)));
        let v = std::thread::scope(|t| {
            // the other thread is a plain thread: it takes its own token
            t.spawn(|| saman::entry(|b| s.edit(b, id, EXT, ins(0, "x"))))
                .join()
                .expect("the thread")
        })
        .expect("the thread takes the token")
        .expect("an edit from another thread");
        assert_eq!(v, 1, "the first edit is not version 1");
        assert_eq!(text_of(&s, id), "x", "the other thread's edit did not land");
    })
    .unwrap();
}

#[test]
fn an_extension_thread_and_the_ui_thread_edit_at_once() {
    saman::entry(|b| {
        const N: usize = 100;
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let (d, _) = file_doc(b, sb.home(), "a.txt", "");
        let doc = docs.open_text(d);
        let v = docs.open_view(&mut e, doc).expect("the view");
        let store = docs.store();
        let (theirs, mine) = std::thread::scope(|t| {
            let h = t.spawn(|| {
                // the extension's thread is a plain thread: it takes its own token
                saman::entry(|b| {
                    (0..N)
                        .map(|_| {
                            store
                                .edit(b, doc, EXT, ins(0, "e"))
                                .expect("the extension's edit")
                        })
                        .collect::<Vec<u64>>()
                })
                .expect("the extension's thread takes the token")
            });
            let mine: Vec<u64> = (0..N)
                .map(|_| {
                    docs.edit(b, &mut e, v, ME, ins(0, "u"))
                        .expect("the user's edit")
                })
                .collect();
            (h.join().expect("the extension's thread"), mine)
        });
        for side in [&theirs, &mine] {
            assert!(
                side.windows(2).all(|w| w[0] < w[1]),
                "one side's versions are not strictly ordered: {side:?}"
            );
        }
        let all: BTreeSet<u64> = theirs.iter().chain(&mine).copied().collect();
        assert_eq!(
            all,
            (1..=(2 * N) as u64).collect(),
            "the versions are not one each, 1 to {}",
            2 * N
        );
        let text = text_of(&store, doc);
        assert_eq!(
            (text.matches('e').count(), text.matches('u').count()),
            (N, N),
            "an edit was lost"
        );
        docs.follow(&mut e);
        let seen = version_of(&mut e, v);
        assert_eq!(
            seen,
            (2 * N) as u64,
            "the UI did not see both writers' edits through the bus"
        );
        assert_eq!(docs.edits_written(), (2 * N) as u64);
    })
    .unwrap();
}

// two threads edit as one writer at once: each edit draws the writer's next number and takes it, so no two events of the
// writer have one number, the journal holds every edit once, and the text holds every edit (the journal's open and
// appends wait on the disk with no lock of the store held, so the numbers are ordered by the one writer, not the lock)
#[test]
fn two_threads_of_one_writer_never_draw_one_event_number() {
    saman::entry(|b| {
        const N: usize = 200;
        let sb = raun::Sandbox::new();
        let (d, p) = file_doc(b, sb.home(), "a.txt", "");
        let store = DocStore::new();
        let doc = store.open(d);
        std::thread::scope(|t| {
            let edits = |ch: &'static str| {
                let store = &store;
                move || {
                    saman::entry(|b| {
                        for _ in 0..N {
                            store
                                .edit(b, doc, EXT, ins(0, ch))
                                .expect("an edit of the writer");
                        }
                    })
                    .expect("the thread takes the token")
                }
            };
            let (one, two) = (t.spawn(edits("a")), t.spawn(edits("b")));
            one.join().expect("the first thread");
            two.join().expect("the second thread");
        });
        store.sync_journals(b).expect("the journal is on disk");
        let (events, _) = skra::Journal::read_from(
            b,
            &sb.home().join("journal"),
            skra::doc_id_of(&p),
            skra::JournalPos::default(),
        )
        .expect("the journal reads");
        let ids: BTreeSet<u64> = events.iter().map(|e| e.id.seq).collect();
        assert_eq!(events.len(), 2 * N, "every edit is one event");
        assert_eq!(ids.len(), 2 * N, "two events of one writer have one number");
        let text = text_of(&store, doc);
        assert_eq!(
            (text.matches('a').count(), text.matches('b').count()),
            (N, N),
            "an edit was lost"
        );
    })
    .unwrap();
}

#[test]
fn a_slow_follower_on_a_ring_of_two_ends_with_the_right_text() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let limits = straumr::Limits {
            max_changes: 2,
            ..straumr::Limits::default()
        };
        let mut docs = Documents::with_store(DocStore::with_limits(limits));
        let (d, _) = file_doc(b2, sb.home(), "slow.txt", "");
        let doc = docs.open_text(d);
        let v = docs.open_view(&mut e, doc).expect("the view");
        let mut w = common::win("dark");
        docs.register("slow", move |ui, _| {
            ui.view(v)
                .width(kvardi::Lp(400.0))
                .height(kvardi::Lp(100.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "slow", mynd::Args::new(), common::at(400.0, 100.0))
            .expect("open");
        common::frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let store = docs.store();
        for n in 0..10 {
            store
                .edit(b2, doc, EXT, ins(n, &n.to_string()))
                .expect("the extension's edit");
        }
        common::frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let seen = version_of(&mut e, v);
        assert_eq!(
            seen, 10,
            "the follower did not catch up to the store's version"
        );
        let b = docs.find(docs.root(i).expect("the root"), "view")[0];
        let rows = docs.view_rows(b);
        assert_eq!(
            rows.first().map(|r| r.1.as_str()),
            Some("0123456789"),
            "the follower's view does not show every edit"
        );
    })
    .unwrap();
}

#[test]
fn an_extension_edit_while_a_save_runs_is_replayed_once_after_a_restart() {
    saman::entry(|b| {
        let (sb, _e) = engine();
        let store = DocStore::new();
        let (d, path) = file_doc(b, sb.home(), "s.txt", "hello\n");
        let doc = store.open(d);
        store
            .edit(b, doc, ME, ins(0, "a "))
            .expect("the user's edit");
        let job = store.save_job(doc).expect("the save's job");
        store
            .edit(b, doc, EXT, ins(0, "b "))
            .expect("the extension's edit while the save runs");
        let receipt = job.run(b).expect("the file write");
        store.saved(doc, receipt).expect("the save point");
        assert_eq!(
            eitri::read_string(b, &path, 1 << 20).expect("read the file"),
            "a hello\n",
            "the file does not hold the text the job took"
        );
        let now = text_of(&store, doc);
        assert_eq!(now, "b a hello\n");
        store.sync_journals(b).expect("the journals on disk");
        let back = Document::restore(b, &sb.home().join("journal"), doc, Some(&path))
            .expect("the restart");
        assert_eq!(
            back.buffer().slice(0..back.buffer().len_chars()),
            now,
            "the edit made while the save ran was not replayed exactly once"
        );
    })
    .unwrap();
}

#[test]
fn an_extension_edit_and_a_user_edit_go_through_the_one_writer() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let (d, _) = file_doc(b, sb.home(), "a.txt", "hello\n");
        let doc = docs.open_text(d);
        let v = docs.open_view(&mut e, doc).expect("open the view");
        let version = |e: &mut tafl::Engine| version_of(e, v);
        let v0 = version(&mut e);
        let n = docs.view_number(v);
        // the extension host's own handle (sattr's `set_surface`), used from the extension's side
        let mut s: Box<dyn Surface> = Box::new(docs.store());
        s.edit(b, doc.0, EXT, 0, 0, "ext ".into())
            .expect("the extension's edit");
        assert_eq!(
            s.text(doc.0, 0, 100).expect("the text"),
            "ext hello\n",
            "the extension's edit did not land"
        );
        assert_eq!(
            s.projection(n, 0..1).expect("the rows"),
            "ext hello\n",
            "the view does not show the extension's edit"
        );
        docs.follow(&mut e);
        assert_eq!(
            docs.edits_written(),
            1,
            "the extension's edit went around the one writer"
        );
        let v1 = version(&mut e);
        assert!(
            v1 > v0,
            "the extension's edit did not bump the view's version"
        );
        docs.edit(b, &mut e, v, ME, ins(0, "me "))
            .expect("the user's edit");
        assert_eq!(
            docs.edits_written(),
            2,
            "the user's edit went around the one writer"
        );
        assert!(
            version(&mut e) > v1,
            "the user's edit did not bump the view's version"
        );
        assert_eq!(s.text(doc.0, 0, 100).expect("the text"), "me ext hello\n");
        let writers = s.writers(doc.0).expect("the writers");
        assert!(
            writers.contains(&EXT) && writers.contains(&ME),
            "the writers are {writers:?}, not the extension and the user"
        );
    })
    .unwrap();
}

/// Writer BY's edits OPS (each at a place clamped to the text then) in DOC of STORE: their versions.
fn edits(
    b: &saman::Blocking,
    store: &DocStore,
    doc: DocId,
    by: WriterId,
    ops: &[(usize, String)],
) -> Vec<u64> {
    ops.iter()
        .map(|(at, s)| {
            // the text only grows, so a place read now is still inside it when the edit lands
            let len = text_of(store, doc).chars().count();
            store
                .edit(b, doc, by, ins((*at).min(len), s))
                .expect("the edit")
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    /// Random edits from two threads land once each, in one order of versions, and a restart gives the same text.
    #[test]
    fn random_edits_from_two_threads_and_a_restart_keep_one_order(
        a in prop::collection::vec((0usize..64, "[a-z]{1,3}"), 1..24),
        b in prop::collection::vec((0usize..64, "[a-z]{1,3}"), 1..24),
    ) {
        let sb = raun::Sandbox::new();
        let store = DocStore::new();
        // each thread here is a plain thread: it takes its own token
        let (d, path) = saman::entry(|tok| file_doc(tok, sb.home(), "p.txt", "start\n"))
            .expect("the test thread takes the token");
        let doc = store.open(d);
        let (va, vb) = std::thread::scope(|t| {
            let h = t.spawn(|| saman::entry(|tok| edits(tok, &store, doc, EXT, &b)));
            (
                saman::entry(|tok| edits(tok, &store, doc, ME, &a)).expect("a token"),
                h.join().expect("the other thread").expect("a token"),
            )
        });
        prop_assert!(va.windows(2).all(|w| w[0] < w[1]), "one thread's versions go back: {:?}", va);
        prop_assert!(vb.windows(2).all(|w| w[0] < w[1]), "one thread's versions go back: {:?}", vb);
        let all: BTreeSet<u64> = va.iter().chain(&vb).copied().collect();
        prop_assert_eq!(all.len(), a.len() + b.len(), "two edits shared a version");
        prop_assert_eq!(store.version(), (a.len() + b.len()) as u64);
        let now = text_of(&store, doc);
        saman::entry(|tok| store.sync_journals(tok))
            .expect("the test thread takes the token")
            .expect("the journals on disk");
        let journal = sb.home().join("journal");
        let back = saman::entry(|tok| Document::restore(tok, &journal, doc, Some(&path)))
            .expect("the test thread takes the token")
            .expect("the restart");
        prop_assert_eq!(back.buffer().slice(0..back.buffer().len_chars()), now);
    }
}
