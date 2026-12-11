//! The event numbers of a writer are one counter for the whole document set (spec 4.7.1): two documents of one writer never
//! draw the same number, a restart numbers above every journal (also of documents it did not open) and above the hub's
//! floor. The hub drops an event whose `(writer, seq)` its stream has, so a repeated number loses the edit.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; no hub, no port.

use std::io::Write;
use std::path::{Path, PathBuf};

use skjal::{Docs, Document};
use skra::{DocId, Event, EventId, Journal, JournalPos, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);

fn file(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(b, &p, 0o600).expect("a file in the sandbox");
    f.write_all(text.as_bytes()).expect("write");
    p
}

fn ins(at: usize, s: &str) -> Edit {
    Edit {
        at,
        del: 0,
        ins: s.into(),
    }
}

fn events(b: &saman::Blocking, root: &Path, doc: DocId) -> Vec<Event> {
    Journal::read_from(b, root, doc, JournalPos::default())
        .expect("the journal reads")
        .0
}

fn open(b: &saman::Blocking, path: &Path, root: &Path) -> Document {
    Document::open_file(b, path, false)
        .expect("open")
        .with_journal_root(root.to_path_buf())
}

#[test]
fn two_documents_of_one_writer_never_draw_the_same_number() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let (a, b) = (file(b2, &sb, "a.txt", "aa"), file(b2, &sb, "b.txt", "bb"));
        let (da, db) = (open(b2, &a, &root), open(b2, &b, &root));
        let (ia, ib) = (da.id, db.id);
        let mut docs = Docs::new();
        docs.insert(da);
        docs.insert(db);
        docs.get_mut(ia)
            .expect("a")
            .edit(b2, ME, ins(2, "1"))
            .expect("edit a");
        docs.get_mut(ib)
            .expect("b")
            .edit(b2, ME, ins(2, "1"))
            .expect("edit b");
        docs.get_mut(ia)
            .expect("a")
            .edit(b2, ME, ins(3, "2"))
            .expect("edit a again");
        for d in docs.iter() {
            d.sync_journal(b2).expect("sync");
        }
        let mut ids: Vec<EventId> = events(b2, &root, ia)
            .iter()
            .chain(events(b2, &root, ib).iter())
            .map(|e| e.id)
            .collect();
        assert_eq!(ids.len(), 3);
        ids.sort();
        ids.dedup();
        assert_eq!(
            ids.len(),
            3,
            "the first edits of both documents have their own numbers: the hub keeps both"
        );
    })
    .unwrap();
}

#[test]
fn a_restart_numbers_above_the_journals_of_documents_it_did_not_open() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let (a, c) = (file(b, &sb, "a.txt", "aa"), file(b, &sb, "c.txt", "cc"));
    let (ia, ic) = (skra::doc_id_of(&a), skra::doc_id_of(&c));
    {
        let mut docs = Docs::new();
        docs.insert(open(b, &a, &root));
        docs.insert(open(b, &c, &root));
        for i in 0..5 {
            docs.get_mut(ic)
                .expect("c")
                .edit(b, ME, ins(2, &i.to_string()))
                .expect("edit c");
        }
        docs.get_mut(ia)
            .expect("a")
            .edit(b, ME, ins(2, "x"))
            .expect("edit a");
        for d in docs.iter() {
            d.sync_journal(b).expect("sync");
        }
    }
    // the process ended; the next one opens only document a
    let top = events(b, &root, ic)
        .iter()
        .chain(events(b, &root, ia).iter())
        .map(|e| e.id.seq)
        .max()
        .expect("events");
    let mut docs = Docs::new();
    docs.insert(Document::restore(b, &root, ia, Some(&a)).expect("replays"));
    docs.get_mut(ia)
        .expect("a")
        .edit(b, ME, ins(0, ">"))
        .expect("edit after the restart");
    docs.get_mut(ia).expect("a").sync_journal(b).expect("sync");
    let newest = events(b, &root, ia).last().expect("an event").id.seq;
    assert!(
        newest > top,
        "the new number {newest} is above every number the journals hold ({top}), also document c's"
    );
}).unwrap();
}

#[test]
fn the_floor_the_hub_names_raises_the_counter() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let a = file(b, &sb, "a.txt", "aa");
        let mut docs = Docs::new();
        let id = {
            let d = open(b, &a, &root);
            let id = d.id;
            docs.insert(d);
            id
        };
        docs.seq_space().raise(ME, 50);
        docs.get_mut(id)
            .expect("a")
            .edit(b, ME, ins(2, "x"))
            .expect("edit");
        docs.get_mut(id).expect("a").sync_journal(b).expect("sync");
        let seq = events(b, &root, id)[0].id.seq;
        assert!(seq >= 50, "the number {seq} is at or above the hub's floor");
        assert_eq!(docs.seq_space().next(ME), seq + 1);
    })
    .unwrap();
}

fn ids_of_all(b: &saman::Blocking, root: &Path, docs: &[DocId]) -> Vec<EventId> {
    docs.iter()
        .flat_map(|d| events(b, root, *d))
        .map(|e| e.id)
        .collect()
}

#[derive(Clone, Debug)]
enum Step {
    Type(usize, usize, String),
    Save(usize),
    Restart,
}

fn step() -> impl proptest::strategy::Strategy<Value = Step> {
    use proptest::prelude::*;
    prop_oneof![
        6 => (0usize..3, any::<usize>(), "[a-z]{1,4}").prop_map(|(d, at, s)| Step::Type(d, at, s)),
        2 => (0usize..3).prop_map(Step::Save),
        2 => Just(Step::Restart),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Over random typing in three documents of one writer, saves and restarts (each restart opens a new set from the
    /// journals), no number is used twice across the documents, and none repeats after a restart.
    #[test]
    fn event_ids_are_unique_across_documents_over_edits_saves_and_restarts(
        steps in proptest::collection::vec(step(), 1..24),
    ) {
        // the case runs with the test thread's blocking token B
        saman::entry(|b| -> Result<(), proptest::test_runner::TestCaseError> {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let paths: Vec<PathBuf> = (0..3).map(|i| file(b, &sb, &format!("{i}.txt"), "x")).collect();
        let ids: Vec<DocId> = paths.iter().map(|p| skra::doc_id_of(p)).collect();
        let mut docs = Docs::new();
        for p in &paths {
            docs.insert(open(b, p, &root));
        }
        let mut lens = [1usize; 3];
        for s in steps {
            match s {
                Step::Type(d, at, text) => {
                    let at = at % (lens[d] + 1);
                    lens[d] += text.chars().count();
                    docs.get_mut(ids[d]).expect("doc").edit(b, ME, ins(at, &text)).expect("edit");
                }
                Step::Save(d) => docs.get_mut(ids[d]).expect("doc").save(b).expect("saves"),
                Step::Restart => {
                    for d in docs.iter() {
                        d.sync_journal(b).expect("sync");
                    }
                    let mut next = Docs::new();
                    for (p, id) in paths.iter().zip(&ids) {
                        next.insert(Document::restore(b, &root, *id, Some(p)).expect("replays"));
                    }
                    docs = next;
                }
            }
        }
        for d in docs.iter() {
            d.sync_journal(b).expect("sync");
        }
        let all = ids_of_all(b, &root, &ids);
        let mut sorted = all.clone();
        sorted.sort();
        sorted.dedup();
        proptest::prop_assert_eq!(sorted.len(), all.len(), "an event id was used twice: {:?}", all);
        Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}

/// An owner that keeps the set behind a lock and takes no turn of its own: `edit_in` alone must keep the numbers apart.
struct Door(std::sync::Arc<std::sync::Mutex<Docs>>, DocId);

impl skjal::Slot for Door {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R> {
        f(saman::lock(&self.0).get_mut(self.1)?)
    }
}

#[test]
fn two_edit_in_calls_of_one_writer_on_two_documents_never_draw_the_same_number() {
    saman::entry(|b| {
        const N: usize = 200;
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let (pa, pb) = (file(b, &sb, "a.txt", ""), file(b, &sb, "b.txt", ""));
        let (da, db) = (open(b, &pa, &root), open(b, &pb, &root));
        let ids = [da.id, db.id];
        let mut docs = Docs::new();
        docs.insert(da);
        docs.insert(db);
        let docs = std::sync::Arc::new(std::sync::Mutex::new(docs));
        let threads: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let door = Door(docs.clone(), id);
                saman::spawn_thread("edit-in", move |b| {
                    for _ in 0..N {
                        skjal::edit_in(b, &door, ME, ins(0, "x")).expect("an edit");
                    }
                })
                .expect("a thread")
            })
            .collect();
        for t in threads {
            saman::join(b, t).expect("an editor ends");
        }
        for id in ids {
            let journal = saman::lock(&docs)
                .get(id)
                .expect("open")
                .journal_sync()
                .expect("the journal is open");
            journal.sync(b).expect("sync");
        }
        let numbers: Vec<u64> = ids
            .iter()
            .flat_map(|id| events(b, &root, *id))
            .map(|e| e.id.seq)
            .collect();
        let unique: std::collections::BTreeSet<u64> = numbers.iter().copied().collect();
        assert_eq!(numbers.len(), 2 * N, "every edit is one event");
        assert_eq!(
            unique.len(),
            2 * N,
            "two events of one writer have one number"
        );
    })
    .unwrap();
}
