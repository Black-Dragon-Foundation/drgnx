//! The streams service against a real store in a temporary folder (Tasks 13, 14 and 15): the journal intake, the one stream of
//! a task, the edit tools and the worktrees. Nothing here mocks a part of the hub: the store, the journals and the files
//! are real; only the hub's own task graph is a stand-in (`Hooks::declared`).

mod anchor;
mod places;

use super::*;
use forseti::disk::DiskSource;
use runstav::methods::streams::{EditParams, SettingSetParams, StreamRef};
use skra::{DocId, Event, EventId, Journal, Op, Version, WriterId};
use spor::{WriterKind, WriterSpec};
use std::sync::Arc;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

fn open_service(b: &saman::Blocking, dir: &Path) -> Service {
    Service::open(
        b,
        &dir.join("streams"),
        Bus::new(straumr::Limits::default()),
    )
    .unwrap()
}

/// [`open_service`] from async code: one blocking hop (the store opens its files).
async fn service(dir: &Path) -> Service {
    let dir = dir.to_owned();
    crate::clock::blocking(move |b| open_service(b, &dir))
        .await
        .unwrap()
}

/// The folder of the editor's journals, which must be inside the service's folder. A journal that these tests make with a
/// path is of a file of the test's own project ([`name_journal`]).
fn journal_root(svc: &Service, project: &Path) -> PathBuf {
    let dir = svc.journals();
    assert!(
        dir.starts_with(svc.dir()) && dir != svc.dir(),
        "the journal folder {} of {} is under the service folder {}",
        dir.display(),
        project.display(),
        svc.dir().display()
    );
    dir
}

/// The project of the journals' folder ROOT: the folder that [`service`] was made in.
fn project_of(root: &Path) -> &Path {
    root.ancestors().nth(3).unwrap()
}

/// The journal of `doc` in ROOT names its file, FILE, when nothing of it does yet.
fn name_journal(b: &saman::Blocking, root: &Path, doc: DocId, file: &Path) {
    if Journal::file_of(b, root, doc).is_some() {
        return;
    }
    let dir = root.join(format!("{:016x}", doc.0));
    eitri::fs::create_dir_all(b, &dir).unwrap();
    let seg = skra::Segment::open(b, &dir, "0000.seg").unwrap();
    seg.append(&skra::Record::Text {
        doc,
        path: Some(file.to_path_buf()),
        text: Vec::new(),
    })
    .unwrap();
    seg.sync(b).unwrap();
}

async fn person(svc: &Service, name: &str) -> WriterId {
    let spec = WriterSpec {
        kind: WriterKind::Person,
        name: name.into(),
        machine: "editor".into(),
    };
    svc.call(move |_b, st| st.writer(spec))
        .await
        .unwrap()
        .unwrap()
}

/// The editor: the one writer of a document's journal. Its first event creates the document at `path`.
struct Editor {
    journal: Journal,
    w: WriterId,
    doc: DocId,
    seq: u64,
    last: Option<EventId>,
    chars: usize,
    task: Option<TaskId>,
}

impl Editor {
    fn new(
        b: &saman::Blocking,
        root: &Path,
        w: WriterId,
        doc: u64,
        path: &str,
        task: Option<TaskId>,
    ) -> Editor {
        name_journal(b, root, DocId(doc), &project_of(root).join(path));
        let mut e = Editor {
            journal: Journal::open(b, root, DocId(doc)).unwrap(),
            w,
            doc: DocId(doc),
            seq: 0,
            last: None,
            chars: 0,
            task,
        };
        e.push(
            b,
            Op::Create {
                doc: DocId(doc),
                path: PathBuf::from(path),
                bytes: false,
            },
        );
        e
    }

    fn push(&mut self, b: &saman::Blocking, op: Op) {
        let id = EventId {
            writer: self.w,
            seq: self.seq,
        };
        // a text event has the document's text events as parents; the path event (Create) is no parent of one
        let text = matches!(op, Op::Insert { .. } | Op::Delete { .. });
        let ev = Event {
            id,
            parents: Version::of(if text {
                self.last.into_iter().collect()
            } else {
                Vec::new()
            }),
            task: self.task,
            time_ms: self.seq * 10,
            op,
        };
        self.journal.append(b, &ev).unwrap();
        self.seq += 1;
        if text {
            self.last = Some(id);
        }
    }

    /// A save of the journal's text, whose bytes have the hash `hash`.
    fn save(&mut self, b: &saman::Blocking, hash: [u8; 32]) {
        let seqs = vec![(self.w, self.seq)];
        self.journal
            .saving(self.doc, self.last, hash, seqs.clone())
            .unwrap()
            .sync(b)
            .unwrap();
        self.journal
            .mark_saved(b, self.doc, self.last, seqs)
            .unwrap();
        self.journal.sync(b).unwrap();
    }

    /// Types `text` at the end.
    fn type_text(&mut self, b: &saman::Blocking, text: &str) {
        self.push(
            b,
            Op::Insert {
                doc: self.doc,
                pos: self.chars,
                text: text.into(),
            },
        );
        self.chars += text.chars().count();
        self.journal.sync(b).unwrap();
    }
}

async fn editor_writer(svc: &Service) -> WriterId {
    let spec = WriterSpec {
        kind: WriterKind::Person,
        name: "user".into(),
        machine: "editor".into(),
    };
    svc.call(move |_b, st| st.writer(spec))
        .await
        .unwrap()
        .unwrap()
}

/// A record that is whole but is no record does not stop intake: it is skipped and told, the position moves on, and the
/// events on both sides are taken.
#[test]
fn a_bad_record_is_quarantined_and_the_other_events_are_taken() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let told = Arc::new(std::sync::Mutex::new(Vec::<Quarantined>::new()));
            let hooks = {
                let told = told.clone();
                Hooks {
                    quarantined: Arc::new(move |q| saman::lock(&told).push(q.clone())),
                    ..Hooks::default()
                }
            };
            svc.set_hooks(hooks);
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let mut e = Editor::new(b2, &root, w, 1, "a.txt", None);
            e.type_text(b2, "one\n");
            let seq = e.seq;
            drop(e);
            let dir = root.join(format!("{:016x}", 1));
            let seg = skra::Segment::open(b2, &dir, "0000.seg").unwrap();
            let mut bytes = Vec::new();
            skra::frame(&[1, 99, 0], &mut bytes);
            let mut f = eitri::open_append_async(&dir.join("0000.seg"), None)
                .await
                .unwrap();
            std::io::Write::write_all(&mut f, &bytes).unwrap();
            drop((f, seg));
            let seg = skra::Segment::open(b2, &dir, "0000.seg").unwrap();
            seg.append(&skra::Record::Event(Event {
                id: EventId { writer: w, seq },
                parents: Version::default(),
                task: None,
                time_ms: 0,
                op: Op::Create {
                    doc: DocId(1),
                    path: PathBuf::from("b.txt"),
                    bytes: false,
                },
            }))
            .unwrap();
            seg.sync(b2).unwrap();
            let got = svc.intake_once().await.unwrap();
            assert_eq!(got.added, 3, "both sides of the bad record: {got:?}");
            assert_eq!(saman::lock(&told).len(), 1, "the bad record is told once");
            assert!(matches!(
                saman::lock(&told)[0].record.why,
                skra::BadWhy::Undecodable { .. }
            ));
            let again = svc.intake_once().await.unwrap();
            assert_eq!(again.added, 0);
            assert_eq!(
                saman::lock(&told).len(),
                1,
                "the position moved past it: it is not told again"
            );
            let b = svc
                .call(move |b, st| st.text(b, trunk, Path::new("b.txt")))
                .await
                .unwrap()
                .unwrap();
            assert!(
                b.is_some(),
                "the event after the bad record is in the stream"
            );
        })
    })
    .unwrap();
}

/// A frame with a sound length and CRC whose record kind nobody knows, appended to the document's journal.
fn append_bad_frame(b: &saman::Blocking, root: &Path, doc: u64) {
    let dir = root.join(format!("{doc:016x}"));
    let mut bytes = Vec::new();
    skra::frame(&[1, 99, 0], &mut bytes);
    let mut f = eitri::open_append(b, &dir.join("0000.seg"), None).unwrap();
    std::io::Write::write_all(&mut f, &bytes).unwrap();
}

/// An event of the test's own, for a journal: `w`'s number `seq`, after `parents`.
fn event(w: WriterId, seq: u64, parents: &[EventId], op: Op) -> Event {
    Event {
        id: EventId { writer: w, seq },
        parents: Version::of(parents.to_vec()),
        task: None,
        time_ms: seq,
        op,
    }
}

fn create(doc: u64, path: &str) -> Op {
    Op::Create {
        doc: DocId(doc),
        path: PathBuf::from(path),
        bytes: false,
    }
}

/// Appends `evs` to the journal of `doc` under `root` and waits until they are on disk.
fn journal_events(b: &saman::Blocking, root: &Path, doc: u64, evs: &[Event]) {
    let made = evs.iter().find_map(|e| match &e.op {
        Op::Create { path, .. } => Some(path.clone()),
        _ => None,
    });
    let file = made.unwrap_or_else(|| format!("doc-{doc}").into());
    name_journal(b, root, DocId(doc), &project_of(root).join(file));
    let j = Journal::open(b, root, DocId(doc)).unwrap();
    for e in evs {
        j.append(b, e).unwrap();
    }
    j.sync(b).unwrap();
}

/// What the test needs of the held-event scenes: a trunk, its journal folder, two writers and the parent `p` (a create of
/// a document in journal 1 that the stream does not have until the test writes it).
struct Held {
    svc: Service,
    trunk: StreamId,
    root: PathBuf,
    p: Event,
    child_of_p: Vec<Event>,
    _d: tempfile::TempDir,
}

async fn held_scene(b: &saman::Blocking, children: u64) -> Held {
    let d = tempfile::tempdir().unwrap();
    let svc = service(d.path()).await;
    let trunk = trunk_of(&svc, d.path()).await;
    let root = journal_root(&svc, d.path());
    let (w1, w2) = (person(&svc, "one").await, person(&svc, "two").await);
    let p = event(w2, 0, &[], create(1, "a.txt"));
    // journal 2: events that name `p` as their parent, then a create with no parent at all
    let mut j2 = Vec::new();
    for i in 0..children {
        j2.push(event(
            w1,
            i,
            &[p.id],
            Op::Insert {
                doc: DocId(1),
                pos: 0,
                text: "x".into(),
            },
        ));
    }
    j2.push(event(w1, children, &[], create(3, "c.txt")));
    journal_events(b, &root, 2, &j2);
    let child_of_p = j2[..children as usize].to_vec();
    Held {
        svc,
        trunk,
        root,
        p,
        child_of_p,
        _d: d,
    }
}

async fn count_events(svc: &Service, s: StreamId) -> usize {
    svc.call(move |b, st| st.events(b, s, None, &Version::default()).map(|e| e.len()))
        .await
        .unwrap()
        .unwrap()
}

async fn quarantined_of(svc: &Service, root: &Path, doc: u64) -> Vec<skra::BadRecord> {
    let r = root.to_path_buf();
    svc.call(move |_b, st| st.quarantined(&r, DocId(doc)))
        .await
        .unwrap()
        .unwrap()
}

/// A bad record is a row of the quarantine table, a change on the bus that names its document, and the position moves past it.
#[test]
fn a_bad_record_gives_a_row_a_bus_change_and_a_moved_position() {
    saman::entry(|b3| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let bus = Bus::new(straumr::Limits::default());
            let (at, b2) = (d.path().join("streams"), bus.clone());
            let svc = crate::clock::blocking(move |b| Service::open(b, &at, b2))
                .await
                .unwrap()
                .unwrap();
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let mut e = Editor::new(b3, &root, w, 1, "a.txt", None);
            e.type_text(b3, "one\n");
            drop(e);
            append_bad_frame(b3, &root, 1);
            let (instance, version) = svc
                .call(|_b, st| (st.instance().to_owned(), st.version().unwrap()))
                .await
                .unwrap();
            let mut sub = bus.subscribe([straumr::Cursor {
                store: straumr::StoreId::from("streams"),
                instance_id: instance,
                version,
            }]);
            svc.intake_once().await.unwrap();
            let rows = quarantined_of(&svc, &root, 1).await;
            assert_eq!(rows.len(), 1, "a row for the bad record: {rows:?}");
            assert!(
                matches!(&rows[0].why, skra::BadWhy::Undecodable { bytes, .. } if !bytes.is_empty()),
                "{rows:?}"
            );
            let heard: Vec<String> = std::iter::from_fn(|| sub.try_next())
                .filter_map(|d| match d {
                    straumr::Delivery::Change(c) => match c.delta {
                        straumr::Delta::Streams { docs, .. } => Some(docs),
                        _ => None,
                    },
                    straumr::Delivery::Resync(_) => None,
                })
                .flatten()
                .collect();
            assert!(
                heard.contains(&"1".to_string()),
                "the change names document 1: {heard:?}"
            );
            let r = root.clone();
            let pos = svc
                .call(move |_b, st| st.journal_pos(&r, DocId(1)))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let end = eitri::fs::metadata_async(root.join(format!("{:016x}", 1)).join("0000.seg"))
                .await
                .unwrap()
                .len();
            assert_eq!(pos.offset, end, "the position is past the bad record");
            svc.intake_once().await.unwrap();
            assert_eq!(quarantined_of(&svc, &root, 1).await.len(), 1, "one row");
        })
    })
    .unwrap();
}

/// An event whose parent the stream lacks waits for it, and the events around it are taken at once; when the parent lands,
/// the event follows.
#[test]
fn an_event_waits_for_its_parent_and_does_not_block_the_others() {
    saman::entry(|b| {
        run(async {
            let h = held_scene(b, 1).await;
            h.svc.set_hold(100, std::time::Duration::from_secs(3600));
            let first = h.svc.intake_once().await.unwrap();
            assert_eq!(first.added, 1, "the create with no parent: {first:?}");
            assert_eq!(count_events(&h.svc, h.trunk).await, 1);
            assert!(quarantined_of(&h.svc, &h.root, 2).await.is_empty());
            journal_events(b, &h.root, 1, std::slice::from_ref(&h.p));
            let second = h.svc.intake_once().await.unwrap();
            assert_eq!(second.added, 2, "the parent, then its child: {second:?}");
            assert_eq!(count_events(&h.svc, h.trunk).await, 3);
            assert!(
                quarantined_of(&h.svc, &h.root, 2).await.is_empty(),
                "nothing was quarantined"
            );
        })
    })
    .unwrap();
}

/// An event that waited past the time limit is quarantined as a missing parent, and the position moves on.
#[test]
fn an_event_that_waited_too_long_is_quarantined_as_a_missing_parent() {
    saman::entry(|b2| {
        run(async {
            let h = held_scene(b2, 1).await;
            h.svc.set_hold(100, std::time::Duration::ZERO);
            let got = h.svc.intake_once().await.unwrap();
            assert_eq!(got.added, 1, "the create with no parent: {got:?}");
            let rows = quarantined_of(&h.svc, &h.root, 2).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert!(
                matches!(&rows[0].why, skra::BadWhy::MissingParent { parent, event: Some(e) }
                    if *parent == h.p.id && h.child_of_p.contains(e)),
                "{rows:?}"
            );
            let r = h.root.clone();
            let pos = h
                .svc
                .call(move |_b, st| st.journal_pos(&r, DocId(2)))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let end =
                eitri::fs::metadata_async(h.root.join(format!("{:016x}", 2)).join("0000.seg"))
                    .await
                    .unwrap()
                    .len();
            assert_eq!(
                pos.offset, end,
                "the position is past the quarantined event"
            );
            h.svc.intake_once().await.unwrap();
            assert_eq!(quarantined_of(&h.svc, &h.root, 2).await.len(), 1, "once");
            let marked = is_marked(&h.svc, &h.root, 2).await;
            assert!(marked, "the text is not known");
        })
    })
    .unwrap();
}

/// A document waits for at most `max` events: the ones past the bound are quarantined, the others wait.
#[test]
fn the_wait_is_bounded_by_the_number_of_events() {
    saman::entry(|b| {
        run(async {
            let h = held_scene(b, 2).await;
            assert_eq!(h.child_of_p.len(), 2);
            h.svc.set_hold(1, std::time::Duration::from_secs(3600));
            let got = h.svc.intake_once().await.unwrap();
            assert_eq!(got.added, 1, "only the create with no parent: {got:?}");
            let rows = quarantined_of(&h.svc, &h.root, 2).await;
            assert_eq!(rows.len(), 1, "one over the bound: {rows:?}");
            assert!(
                matches!(&rows[0].why, skra::BadWhy::MissingParent { parent, event: Some(e) }
                    if *parent == h.p.id && h.child_of_p.contains(e)),
                "{rows:?}"
            );
            journal_events(b, &h.root, 1, std::slice::from_ref(&h.p));
            let next = h.svc.intake_once().await.unwrap();
            assert_eq!(
                next.added, 2,
                "the parent and the child that waited: {next:?}"
            );
        })
    })
    .unwrap();
}

/// A job that panics fails its own caller; the owner thread goes on and the next job runs.
#[test]
fn a_panic_in_a_job_fails_that_job_and_the_owner_goes_on() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        let r = svc
            .call(|_b, _st| -> u8 { panic!("a job of the test panics") })
            .await;
        assert!(
            r.is_err(),
            "the caller of the job that panicked gets an error"
        );
        let next = svc.call(|_b, st| st.version()).await;
        assert!(next.is_ok(), "the owner went on: {next:?}");
    })
}

/// `streams/undo` undoes the caller's own events: the user's editor writer, not a writer the params name.
#[test]
fn an_undo_takes_the_writer_from_the_caller() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let mut e = Editor::new(b2, &root, w, 1, "a.txt", None);
            e.type_text(b2, "hello\n");
            svc.intake_once().await.unwrap();
            let p: runstav::methods::streams::UndoParams =
                serde_json::from_value(serde_json::json!({"stream": trunk.0, "req": "u1"}))
                    .unwrap();
            let undone = svc.undo("user", p).await.unwrap();
            assert_eq!(undone.events, 1, "the user's last insert is undone");
            let text = svc
                .call(move |b, st| st.text(b, trunk, Path::new("a.txt")))
                .await
                .unwrap()
                .unwrap();
            assert_ne!(text.as_deref(), Some(b"hello\n".as_slice()));
        })
    })
    .unwrap();
}

fn task7_hooks(notes: Arc<std::sync::Mutex<Vec<Violation>>>) -> Hooks {
    Hooks {
        declared: Arc::new(|t| (t.0 == 7).then(|| vec!["src/*.rs".to_string()])),
        note: Arc::new(move |v| saman::lock(&notes).push(v.clone())),
        quarantined: Arc::new(|_| {}),
        ..Hooks::default()
    }
}

fn ext() -> Agent {
    Agent {
        sid: "ext:claude:1-abcdef".into(),
        root: None,
    }
}

/// The key of the test's one project on `main`.
async fn main_of(svc: &Service) -> spor::RepoBranch {
    svc.call(|_b, st| crate::streams::repo_branch_in(st, "main"))
        .await
        .unwrap()
}

async fn trunk_of(svc: &Service, project: &Path) -> StreamId {
    svc.open_project(project, "main").await.unwrap().0
}

/// A task has one stream, forked from the trunk, and a second edit of the task goes to the same one.
#[test]
fn a_task_gets_one_stream_forked_from_trunk() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        let trunk = trunk_of(&svc, d.path()).await;
        let a = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let b = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        assert_eq!(a, b, "one stream for one task");
        assert_ne!(a, trunk, "a task's stream is not the trunk");
        let other = svc
            .stream_for(Some(TaskId(8)), &main_of(&svc).await)
            .await
            .unwrap();
        assert_ne!(other, a, "another task has its own");
        let parent = svc
            .call(move |_b, st| st.stream(a).map(|s| s.parent))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(parent, Some(trunk), "forked from the branch's trunk");
    })
}

#[test]
fn edits_without_a_task_go_to_trunk() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let s = svc.stream_for(None, &main_of(&svc).await).await.unwrap();
            assert_eq!(s, trunk);
            // the editor's journal events with no task are the trunk's
            let root = journal_root(&svc, d.path());
            let w = person(&svc, "me").await;
            let mut e = Editor::new(b2, &root, w, 1, "a.txt", None);
            e.type_text(b2, "hello\n");
            svc.intake_once().await.unwrap();
            let text = svc
                .call(move |b, st| st.text(b, trunk, Path::new("a.txt")))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(text.as_deref(), Some(b"hello\n".as_slice()));
        })
    })
    .unwrap();
}

/// The hub is stopped while the editor types 5,000 events; when it starts again, it takes them all, and the editor lost none.
#[test]
fn typing_continues_with_the_hub_stopped() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let (root, w) = {
                let svc = service(d.path()).await;
                trunk_of(&svc, d.path()).await;
                (journal_root(&svc, d.path()), person(&svc, "me").await)
            };
            // the hub is gone: the editor, the journal's one writer, goes on
            let mut e = Editor::new(b2, &root, w, 1, "a.txt", None);
            for _ in 0..4_999 {
                e.type_text(b2, "x");
            }
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let taken = svc.intake_once().await.unwrap();
            assert_eq!(taken.added, 5_000, "{taken:?}");
            let n = svc
                .call(move |b, st| st.text(b, trunk, Path::new("a.txt")))
                .await
                .unwrap()
                .unwrap()
                .map_or(0, |b| b.len());
            assert_eq!(n, 4_999);
        })
    })
    .unwrap();
}

/// A hub that ended after some intake and before the next: each event is taken once, and the second intake starts where the
/// store's own record of the journal says.
#[test]
fn journal_intake_after_hub_crash_adds_each_event_once() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = person(&svc, "me").await;
            let mut e = Editor::new(b, &root, w, 1, "a.txt", None);
            for _ in 0..99 {
                e.type_text(b, "a");
            }
            let first = svc.intake_once().await.unwrap();
            assert_eq!(first.added, 100, "{first:?}");
            // the hub ends with no stop: its store's thread ends after the drop, and the file's lease goes with it (as with
            // a process that ended). The next hub opens only once the lease is free: a second writer is refused
            drop(svc);
            let file = d.path().join("streams").join("streams.db");
            crate::clock::blocking(move |b| urdr::wait_lease_free(b, &file))
                .await
                .unwrap()
                .unwrap();
            for _ in 0..50 {
                e.type_text(b, "b");
            }
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let second = svc.intake_once().await.unwrap();
            assert_eq!(
                (second.added, second.duplicates),
                (50, 0),
                "the new events only, none twice: {second:?}"
            );
            let third = svc.intake_once().await.unwrap();
            assert_eq!(third.added, 0, "nothing new: {third:?}");
        })
    })
    .unwrap();
}

/// The hub only reads the editor's journal: every file stays as the editor left it.
#[test]
fn the_hub_never_writes_an_editor_journal() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = person(&svc, "me").await;
            let mut e = Editor::new(b2, &root, w, 1, "a.txt", None);
            e.type_text(b2, "one\n");
            // every file under DIR and its bytes (one blocking hop)
            let snapshot = |dir: &Path| {
                let dir = dir.to_path_buf();
                crate::clock::blocking(move |b| -> Vec<(PathBuf, Vec<u8>)> {
                    let mut out = Vec::new();
                    let mut stack = vec![dir];
                    while let Some(p) = stack.pop() {
                        for ent in eitri::fs::read_dir(b, &p).unwrap() {
                            let path = ent.unwrap().path();
                            if eitri::fs::is_dir(b, &path) {
                                stack.push(path);
                            } else {
                                let bytes = eitri::fs::read(b, &path).unwrap();
                                out.push((path, bytes));
                            }
                        }
                    }
                    out.sort();
                    out
                })
            };
            let before = snapshot(&root).await.unwrap();
            let taken = svc.intake_once().await.unwrap();
            assert_eq!(taken.added, 2, "{taken:?}");
            assert_eq!(
                snapshot(&root).await.unwrap(),
                before,
                "the journal is as the editor left it"
            );
        })
    })
    .unwrap();
}

/// A document above the stream's own `merge.coarse-above` setting is named in the status, with why.
#[test]
fn status_names_a_coarse_budget_fallback() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = person(&svc, "me").await;
            let mut e = Editor::new(b, &root, w, 9, "big.txt", None);
            e.type_text(b, &"0123456789abcde\n".repeat(1024));
            svc.intake_once().await.unwrap();
            svc.setting_set(
                "user",
                SettingSetParams {
                    stream: trunk.0,
                    key: "merge.coarse-above".into(),
                    value: runstav::methods::config::SettingValue(serde_json::json!(1024)),
                    req: runstav::types::Bounded("r1".into()),
                },
            )
            .await
            .unwrap();
            let asked = StreamRef { stream: trunk.0 };
            let (st, _) = svc.status(asked, false).await.unwrap();
            assert_eq!(st.coarse.len(), 1, "{:?}", st.coarse);
            assert_eq!(
                (
                    st.coarse[0].doc,
                    st.coarse[0].why.as_str(),
                    st.coarse[0].limit
                ),
                (9, "above-setting", 1024)
            );
        })
    })
    .unwrap();
}

fn edit_new(stream: StreamId, path: &str, text: &str) -> EditParams {
    EditParams {
        stream: stream.0,
        path: path.into(),
        edits: Vec::new(),
        text: Some(text.into()),
        seen: Vec::new(),
    }
}

async fn events_of(svc: &Service, s: StreamId) -> Vec<Event> {
    svc.call(move |b, st| st.events(b, s, None, &Version::of(Vec::new())))
        .await
        .unwrap()
        .unwrap()
}

/// An edit tool's events are the agent's own writer's, with the task, in the task's stream.
#[test]
fn an_edit_tool_event_names_the_agent() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        let notes = Arc::default();
        svc.set_hooks(task7_hooks(notes));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let done = svc
            .edit_as(&ext(), edit_new(s, "src/a.rs", "fn a() {}\n"))
            .await
            .unwrap();
        assert_eq!(done.added, 2, "a create and an insert");
        let agent = svc
            .call(|_b, st| {
                st.writer(WriterSpec {
                    kind: WriterKind::Outside,
                    name: "ext:claude:1-abcdef".into(),
                    machine: "hub".into(),
                })
            })
            .await
            .unwrap()
            .unwrap();
        let evs = events_of(&svc, s).await;
        assert_eq!(evs.len(), 2);
        for ev in &evs {
            assert_eq!(ev.id.writer, agent, "{ev:?}");
            assert_eq!(ev.task, Some(TaskId(7)));
        }
    })
}

/// A session has one writer for each folder that it wrote in, and its undo takes back what it wrote in each. Pattern D.
/// Catches: an undo that finds the writer of one folder only.
#[test]
fn an_undo_of_an_agent_has_each_folder_it_wrote_in() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(task7_hooks(Arc::default()));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        for (root, path) in [("/p1", "src/a.rs"), ("/p2", "src/b.rs")] {
            let who = Agent {
                root: Some(root.into()),
                ..ext()
            };
            let edited = svc.edit_as(&who, edit_new(s, path, "fn a() {}\n")).await;
            edited.unwrap();
        }
        for (req, path) in [("u1", "src/b.rs"), ("u2", "src/a.rs")] {
            let p = serde_json::from_value(serde_json::json!({"stream": s.0, "req": req})).unwrap();
            let undone = svc.undo(&ext().sid, p).await.unwrap();
            assert_eq!(undone.events, 1, "{path}");
            let text = svc.call(move |b, st| st.text(b, s, Path::new(path))).await;
            let text = text.unwrap().unwrap().unwrap_or_default();
            assert!(text.is_empty(), "{path}: {text:?}");
        }
        let p = serde_json::from_value(serde_json::json!({"stream": s.0, "req": "u3"})).unwrap();
        assert_eq!(svc.undo("another", p).await.unwrap().events, 0);
    })
}

/// A path the task's plan does not name is refused, and writes no event.
#[test]
fn an_edit_tool_outside_declared_paths_is_refused() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(task7_hooks(Arc::default()));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let r = svc.edit_as(&ext(), edit_new(s, "docs/x.md", "x\n")).await;
        assert!(r.is_err(), "a path outside the plan's files is refused");
        let e = r.unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        assert!(events_of(&svc, s).await.is_empty(), "no event");
    })
}

/// The agent's own write in its worktree outside the declared paths is put back from the stream, and one note names the
/// agent and the file.
#[test]
fn write_outside_declared_paths_is_reverted_and_reported() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        let notes = Arc::default();
        svc.set_hooks(task7_hooks(Arc::clone(&notes)));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let made = svc
            .edit_as(&ext(), edit_new(s, "src/a.rs", "fn a() {}\n"))
            .await
            .unwrap();
        assert_eq!(made.added, 2);
        let before = events_of(&svc, s).await.len();
        let wt = svc.worktree(s, Need::Agent).await.unwrap();
        assert!(wt.starts_with(svc.dir()), "{}", wt.display());
        assert_eq!(
            eitri::fs::read_to_string_async(wt.join("src/a.rs"))
                .await
                .unwrap(),
            "fn a() {}\n",
            "the worktree is the stream's text"
        );
        eitri::fs::create_dir_all_async(wt.join("docs"))
            .await
            .unwrap();
        eitri::fs::write_async(wt.join("docs/x.md"), "stray\n")
            .await
            .unwrap();
        let v = svc
            .check_worktree(s, &ext(), &[PathBuf::from("docs/x.md")])
            .await
            .unwrap();
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(
            !eitri::fs::present_async(&wt.join("docs/x.md")).await,
            "restored from the stream"
        );
        let seen = saman::lock(&notes).clone();
        assert_eq!(seen.len(), 1, "one note: {seen:?}");
        assert_eq!(
            (seen[0].agent.as_str(), seen[0].path.as_path()),
            ("ext:claude:1-abcdef", Path::new("docs/x.md"))
        );
        assert_eq!(events_of(&svc, s).await.len(), before, "no event for it");
    })
}

/// The row that the intake writes for a file that the hub keeps no text of: by its document, or by its path.
async fn keep_out(svc: &Service, s: StreamId, doc: DocId, rel: Option<&'static str>) {
    let root = svc.dir().to_path_buf();
    svc.call(move |_b, st| {
        let row = spor::JournalBase {
            segment: 0,
            offset: 0,
            hash: [0; 32],
            stream: s,
            stream_doc: doc,
            anchor: None,
            why: Some(spor::WITHHELD.to_owned()),
            unsaved: false,
            rel: rel.map(PathBuf::from),
            replaces: None,
        };
        st.put_journal_base(&root, doc, &row)
    })
    .await
    .unwrap()
    .unwrap();
}

/// A worktree of a stream with a private file is made, checked and counted, and the file in it keeps its bytes.
#[test]
fn a_worktree_leaves_a_private_file_as_it_is() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let (svc, src, s) = source(d.path()).await;
        svc.edit_as(&ext(), edit_new(s, "src/key.rs", "held\n"))
            .await
            .unwrap();
        let doc = svc
            .call(move |b, st| st.paths(b, s))
            .await
            .unwrap()
            .unwrap()[Path::new("src/key.rs")];
        keep_out(&svc, s, doc, None).await;
        // a private file that the stream never had, outside the paths of the task
        keep_out(&svc, s, DocId(9), Some("docs/key.md")).await;
        let events = events_of(&svc, s).await.len();
        // the folder is there already, with the file in it
        let dir = svc.worktree_path(s);
        eitri::fs::create_dir_all_async(dir.join("src"))
            .await
            .unwrap();
        eitri::fs::write_async(dir.join("src/key.rs"), "on disk\n")
            .await
            .unwrap();
        let wt = svc.worktree(s, Need::Agent).await.unwrap();
        assert_eq!(wt, dir);
        // the check of the hub's own write of the kept file says nothing
        let kept = [PathBuf::from("src/key.rs")];
        svc.check_worktree(s, &ext(), &kept).await.unwrap();
        let told = svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
        assert!(told.iter().all(|e| e.kind != "notice"), "{told:?}");
        eitri::fs::create_dir_all_async(wt.join("docs"))
            .await
            .unwrap();
        eitri::fs::write_async(wt.join("docs/key.md"), "mine\n")
            .await
            .unwrap();
        let changed = [PathBuf::from("src/key.rs"), PathBuf::from("docs/key.md")];
        let v = svc.check_worktree(s, &ext(), &changed).await.unwrap();
        assert!(v.is_empty(), "{v:?}");
        for (path, text) in [("src/key.rs", "on disk\n"), ("docs/key.md", "mine\n")] {
            let got = eitri::fs::read_to_string_async(wt.join(path)).await;
            assert_eq!(got.unwrap(), text, "{path}");
        }
        assert_eq!(events_of(&svc, s).await.len(), events, "no text is taken");
        // an agent's change of the kept file is told
        eitri::fs::write_async(wt.join("src/key.rs"), "agent\n")
            .await
            .unwrap();
        svc.check_worktree(s, &ext(), &kept).await.unwrap();
        // a private file that is not in the folder is not a deleted one
        for file in ["src/key.rs", "docs/key.md"] {
            eitri::fs::remove_file_async(wt.join(file)).await.unwrap();
        }
        items_of(&src, forseti::disk::ItemKind::StreamWorktree).await;
        let state = svc
            .call(move |_b, st| st.worktree_state(s))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(state, spor::WorktreeState::Materialised { .. }),
            "{state:?}"
        );
        // the user is told that the change was not taken
        let told = svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
        let not_taken = told
            .iter()
            .any(|e| e.kind == "notice" && e.payload.contains("not-taken:src/key.rs"));
        assert!(not_taken, "{told:?}");
    })
}

/// A link in the worktree at a private file is not followed into the folder that takes its place.
#[test]
fn a_worktree_does_not_copy_what_a_link_at_a_private_file_leads_to() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let (svc, _, s) = source(d.path()).await;
        svc.edit_as(&ext(), edit_new(s, "src/key.rs", "held\n"))
            .await
            .unwrap();
        let doc = svc
            .call(move |b, st| st.paths(b, s))
            .await
            .unwrap()
            .unwrap()[Path::new("src/key.rs")];
        keep_out(&svc, s, doc, None).await;
        let at = svc.worktree_path(s).join("src");
        eitri::fs::create_dir_all_async(&at).await.unwrap();
        let other = d.path().join("other");
        eitri::fs::write_async(&other, "other\n").await.unwrap();
        eitri::fs::symlink_async(&other, at.join("key.rs"))
            .await
            .unwrap();
        let got = svc.worktree(s, Need::Agent).await;
        assert!(got.is_err(), "{got:?}");
        let md = eitri::fs::symlink_metadata_async(at.join("key.rs"))
            .await
            .unwrap();
        assert!(md.file_type().is_symlink(), "the folder stays as it is");
    })
}

/// The store's thread answers while a worktree of many files is made: the files are written off it.
#[test]
fn the_store_answers_while_a_worktree_is_made() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = Arc::new(service(d.path()).await);
        svc.set_hooks(task7_hooks(Arc::default()));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        for n in 0..50 {
            let new = edit_new(s, &format!("src/f{n}.rs"), "fn a() {}\n");
            svc.edit_as(&ext(), new).await.unwrap();
        }
        // the sync of the new worktree is held
        let held = eitri::fs::disk::slow(&svc.worktree_path(s));
        let other = svc.clone();
        let made = saman::spawn("make-worktree", async move {
            other.worktree(s, Need::Agent).await
        });
        let held = crate::clock::blocking(move |_| {
            held.reached();
            held
        })
        .await
        .unwrap();
        let answered = stund::timeout(
            std::time::Duration::from_secs(10),
            svc.call(|_b, st| st.version().map(|_| ())),
        )
        .await;
        held.release();
        assert!(answered.is_ok(), "the store's thread waits for the disk");
        let wt = made.await.unwrap().unwrap();
        assert!(eitri::fs::present_async(&wt.join("src/f49.rs")).await);
    })
}

/// A text that the recovery of an unfinished write set aside is told of.
#[test]
fn the_recovery_of_a_write_names_the_text_that_it_kept() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join(".git/drgnx");
        eitri::fs::create_dir_all_async(&state).await.unwrap();
        let file = d.path().join("a.txt");
        let hex = |id: eitri::safe::Id| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let name = hex(eitri::safe::id(file.as_os_str().as_encoded_bytes()))[..32].to_owned();
        // a write of `new` over `old` that died, after which another program saved a third text
        eitri::fs::write_async(&file, "third\n").await.unwrap();
        eitri::fs::write_async(state.join(format!("{name}.side")), "other\n")
            .await
            .unwrap();
        let record = format!(
            "tx\n\n{}\n{}\n{}",
            hex(eitri::safe::id(b"old\n")),
            hex(eitri::safe::id(b"new\n")),
            file.display()
        );
        eitri::fs::write_async(state.join(format!("{name}.intent")), record)
            .await
            .unwrap();
        let notes = crate::undo::revert::recover_writes(d.path()).await;
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].1.contains("kept"), "{notes:?}");
    })
}

/// A direct write to a declared path is taken as the agent's edit.
#[test]
fn a_direct_write_inside_declared_paths_is_attributed_to_the_agent() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(task7_hooks(Arc::default()));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let wt = svc.worktree(s, Need::Agent).await.unwrap();
        assert!(wt.starts_with(svc.dir()), "{}", wt.display());
        eitri::fs::create_dir_all_async(wt.join("src"))
            .await
            .unwrap();
        eitri::fs::write_async(wt.join("src/b.rs"), "fn b() {}\n")
            .await
            .unwrap();
        let v = svc
            .check_worktree(s, &ext(), &[PathBuf::from("src/b.rs")])
            .await
            .unwrap();
        assert!(v.is_empty(), "{v:?}");
        let text = svc
            .call(move |b, st| st.text(b, s, Path::new("src/b.rs")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text.as_deref(), Some(b"fn b() {}\n".as_slice()));
        let agent = svc
            .call(|_b, st| {
                st.writer(WriterSpec {
                    kind: WriterKind::Outside,
                    name: "ext:claude:1-abcdef".into(),
                    machine: "hub".into(),
                })
            })
            .await
            .unwrap()
            .unwrap();
        let evs = events_of(&svc, s).await;
        assert!(!evs.is_empty() && evs.iter().all(|e| e.id.writer == agent));
    })
}

/// The temporary file of the hub's own write, which waits for its call of the store, stays: it is no file outside the
/// declared paths, and without it the write could not land.
#[test]
fn the_temporary_file_of_a_write_is_left_in_an_agents_worktree() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(task7_hooks(Arc::default()));
        trunk_of(&svc, d.path()).await;
        let s = svc
            .stream_for(Some(TaskId(7)), &main_of(&svc).await)
            .await
            .unwrap();
        let wt = svc.worktree(s, Need::Agent).await.unwrap();
        let temp = PathBuf::from(".drgnx-pair-4242-0");
        eitri::fs::write_async(wt.join(&temp), "fn b() {}\n")
            .await
            .unwrap();
        let v = svc
            .check_worktree(s, &ext(), std::slice::from_ref(&temp))
            .await
            .unwrap();
        assert!(v.is_empty(), "{v:?}");
        assert_eq!(
            eitri::fs::read_to_string_async(wt.join(&temp))
                .await
                .unwrap(),
            "fn b() {}\n"
        );
    })
}

#[test]
fn a_declared_path_is_a_file_a_glob_or_a_folder() {
    use paths::allowed;
    let declared = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let d = declared(&["src/a.rs", "tests/*.rs", "docs/"]);
    assert!(allowed(&d, Path::new("src/a.rs")));
    assert!(allowed(&d, Path::new("tests/x.rs")));
    assert!(allowed(&d, Path::new("docs/deep/y.md")));
    assert!(!allowed(&d, Path::new("src/b.rs")));
    assert!(
        !allowed(&d, Path::new("tests/sub/x.rs")),
        "a `*` stays in one name"
    );
    assert!(!allowed(&d, Path::new("../src/a.rs")));
    assert!(!allowed(
        &declared(&["/etc/passwd"]),
        Path::new("/etc/passwd")
    ));
    assert!(!allowed(&declared(&[]), Path::new("src/a.rs")));
}

/// The disk register's view of a stream's worktree and of the log store.
async fn source(d: &Path) -> (Arc<Service>, Arc<StreamsSource>, StreamId) {
    let svc = Arc::new(service(d).await);
    svc.set_hooks(task7_hooks(Arc::default()));
    trunk_of(&svc, d).await;
    let s = svc
        .stream_for(Some(TaskId(7)), &main_of(&svc).await)
        .await
        .unwrap();
    svc.edit_as(&ext(), edit_new(s, "src/a.rs", "fn a() {}\n"))
        .await
        .unwrap();
    let src = Arc::new(StreamsSource::new(svc.clone()));
    (svc, src, s)
}

/// F with the source SRC on a blocking thread (the disk register asks it from one): its answer.
async fn on_src<R: Send + 'static>(
    src: &Arc<StreamsSource>,
    f: impl FnOnce(&saman::Blocking, &StreamsSource) -> R + Send + 'static,
) -> R {
    let src = src.clone();
    crate::clock::blocking(move |b| f(b, &src)).await.unwrap()
}

/// SRC's items of KIND.
async fn items_of(
    src: &Arc<StreamsSource>,
    kind: forseti::disk::ItemKind,
) -> Vec<forseti::disk::DiskItem> {
    on_src(src, move |b, s| {
        s.items(b, 0)
            .unwrap()
            .into_iter()
            .filter(|i| i.kind == kind)
            .collect()
    })
    .await
}

/// Whether SRC keeps item ID.
async fn live(src: &Arc<StreamsSource>, id: &str) -> bool {
    let id = id.to_owned();
    on_src(src, move |b, s| s.live(b, &id)).await
}

/// A worktree that holds a file the log has not taken is the only copy of that file: the source says keep.
#[test]
fn a_worktree_with_edits_not_in_the_log_is_never_evicted() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let (svc, src, s) = source(d.path()).await;
        let wt = svc.worktree(s, Need::Build).await.unwrap();
        assert!(wt.starts_with(svc.dir()), "{}", wt.display());
        svc.release(s, WriterId([0; 16])).await.unwrap();
        eitri::fs::write_async(wt.join("src/new.rs"), "fn new() {}\n")
            .await
            .unwrap();
        let items = items_of(&src, forseti::disk::ItemKind::StreamWorktree).await;
        assert_eq!(items.len(), 1, "{items:?}");
        assert!(live(&src, &items[0].id).await, "an unlogged file keeps it");
        assert!(eitri::fs::present_async(&wt.join("src/new.rs")).await);
    })
}

/// The log store is the truth of every stream: reported, and always live.
#[test]
fn the_log_store_is_reported_pinned() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let (_svc, src, _s) = source(d.path()).await;
        let items = items_of(&src, forseti::disk::ItemKind::StreamLog).await;
        assert_eq!(items.len(), 1, "{items:?}");
        assert!(items[0].bytes > 0);
        assert!(live(&src, &items[0].id).await);
        let id = items[0].id.clone();
        assert!(
            on_src(&src, move |b, s| s.remove(b, &id).is_err()).await,
            "never removed"
        );
    })
}

/// A merged stream's worktree is not live, is removed through the source, and is made again from the stream when wanted.
#[test]
fn a_merged_streams_worktree_is_evictable_at_once() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let (svc, src, s) = source(d.path()).await;
        let trunk = trunk_of(&svc, d.path()).await;
        let wt = svc.worktree(s, Need::Build).await.unwrap();
        assert!(wt.starts_with(svc.dir()), "{}", wt.display());
        svc.call(move |b, st| st.merge(b, trunk, s).map(drop))
            .await
            .unwrap()
            .unwrap();
        let items = items_of(&src, forseti::disk::ItemKind::StreamWorktree).await;
        let mine = items
            .iter()
            .find(|i| i.id.contains(&format!("{:x}", s.0)))
            .expect("the merged stream's worktree is listed");
        assert!(!live(&src, &mine.id).await, "merged: not kept");
        let id = mine.id.clone();
        let freed = on_src(&src, move |b, s| s.remove(b, &id)).await.unwrap();
        assert!(freed > 0);
        assert!(!eitri::fs::present_async(&wt).await, "removed");
        let again = svc.worktree(s, Need::Build).await.unwrap();
        assert_eq!(
            eitri::fs::read_to_string_async(again.join("src/a.rs"))
                .await
                .unwrap(),
            "fn a() {}\n"
        );
    })
}

#[test]
fn the_seal_key_is_made_only_when_there_is_none() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let first = seal_key(b, d.path()).expect("a missing key is made");
        let again = seal_key(b, d.path()).expect("the key is read");
        assert_eq!(first.expose(), again.expose(), "the same key every time");

        // a key file that is cut short is damage, not a missing key: it is refused and not replaced
        let path = d.path().join("seal.key");
        eitri::fs::write(b, &path, [1u8; 10]).unwrap();
        let refused = seal_key(b, d.path()).expect_err("a key of the wrong length");
        assert_eq!(refused.kind(), villa::Kind::Invalid);
        assert_eq!(
            eitri::fs::read(b, &path).unwrap(),
            vec![1u8; 10],
            "the damaged file is left as it is"
        );

        // a key that cannot be read for another reason (here: a folder in its place) is an error too, never a new key
        let other = tempfile::tempdir().unwrap();
        eitri::fs::create_dir(b, other.path().join("seal.key")).unwrap();
        assert!(
            seal_key(b, other.path()).is_err(),
            "an unreadable key is not replaced by a new one"
        );
    })
    .unwrap();
}

/// A journal that cannot be read costs its own file, by name, and no other one. A journal that names no file either is told
/// by its id: its file would else count as saved.
#[test]
fn a_journal_that_cannot_be_read_names_its_file_and_the_others_answer() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let mut good = Editor::new(b2, &root, w, 1, "a.txt", None);
            good.type_text(b2, "good\n");
            let other = person(&svc, "second window").await;
            let mut bad = Editor::new(b2, &root, other, 2, "b.txt", None);
            bad.type_text(b2, "bad\n");
            let texts = svc.unsaved_texts(d.path()).await.unwrap().texts;
            let names: Vec<&str> = texts.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(names, ["a.txt", "b.txt"]);
            drop(bad);
            drop(Journal::open(b2, &root, DocId(3)).unwrap());
            let mut bytes = Vec::new();
            skra::frame(&[1, 99, 0], &mut bytes);
            for doc in [2, 3] {
                let segment = root.join(format!("{doc:016x}")).join("0000.seg");
                let mut f = eitri::open_append_async(&segment, None).await.unwrap();
                std::io::Write::write_all(&mut f, &bytes).unwrap();
            }
            let got = svc.unsaved_texts(d.path()).await.unwrap();
            let names: Vec<&str> = got.texts.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(names, ["a.txt"]);
            let unknown: Vec<&str> = got.unknown.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(unknown, ["b.txt"]);
            assert_eq!(got.unplaced, [3]);
        })
    })
    .unwrap();
}

/// The unsaved text of a private file goes to nobody, and each file has its own word: a file beside it is given as always.
/// The lists are asked at each call, with no intake between.
#[test]
fn the_unsaved_text_of_a_private_file_goes_to_no_reader() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let journals = [(1, "a.txt"), (2, "b.key"), (3, "c.log"), (4, "d.txt")];
            for (n, name) in journals {
                let w = WriterId([n as u8; 16]);
                Editor::new(b, &root, w, n, name, None).type_text(b, "SECRETWORD");
            }
            let got = svc.unsaved_texts(d.path()).await.unwrap();
            assert_eq!(got.texts.len(), 4, "all are normal: {:?}", got.unknown);
            svc.set_hooks(Hooks {
                private: Arc::new(|paths: Vec<PathBuf>| {
                    let word = |p: &PathBuf| match p.extension().and_then(|e| e.to_str()) {
                        Some("key") => Privacy::Denied,
                        Some("log") => Privacy::Ignored,
                        _ => Privacy::Normal,
                    };
                    Ok(paths.iter().map(word).collect())
                }),
                ..Hooks::default()
            });
            let got = svc.unsaved_texts(d.path()).await.unwrap();
            let names: Vec<&str> = got.texts.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(names, ["a.txt", "d.txt"]);
            let unknown: Vec<&str> = got.unknown.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(unknown, ["b.key", "c.log"]);
            assert!(!format!("{:?}", got.unknown).contains("SECRET"));
            // an answer that is too short says nothing of the files after it
            svc.set_hooks(Hooks {
                private: Arc::new(|_: Vec<PathBuf>| Ok(vec![Privacy::Normal])),
                ..Hooks::default()
            });
            let got = svc.unsaved_texts(d.path()).await.unwrap();
            assert_eq!((got.texts.len(), got.unknown.len()), (1, 3));
        })
    })
    .unwrap();
}

/// A reader gets the file, or the whole text that the editor shows: not the stream's text, which the trunk may not have,
/// and not the draft mixed with what another program wrote into the file.
#[test]
fn a_reader_gets_the_file_or_a_draft_with_its_base() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let file = d.path().join("new.rs");
            let hash = |t: &str| skra::content_hash(t.as_bytes());
            eitri::fs::write(b, &file, "one\n").unwrap();
            let doc = skra::doc_id_of(&file);
            let mut e = Editor {
                journal: Journal::open(b, &root, doc).unwrap(),
                w,
                doc,
                seq: 0,
                last: None,
                chars: 4,
                task: None,
            };
            let (at, one) = (Some(file.as_path()), hash("one\n"));
            e.journal
                .base_text(b, doc, one, at, Box::new(|| Ok(b"one\n".to_vec())))
                .unwrap();
            let texts = || async {
                let got = svc.unsaved_texts(d.path()).await.unwrap();
                assert!(got.unknown.is_empty() && got.unplaced.is_empty(), "{got:?}");
                let text = |t: &[u8]| String::from_utf8(t.to_vec()).unwrap();
                let all = got.texts.iter().map(|(p, t)| (p.clone(), text(t)));
                all.collect::<Vec<_>>()
            };
            let draft = |t: &str| vec![("new.rs".to_owned(), t.to_owned())];
            assert!(texts().await.is_empty(), "nothing is typed");
            e.type_text(b, "two\n");
            assert_eq!(texts().await, draft("one\ntwo\n"));
            // another program writes the file, the hub takes it in, and the editor did not look at it yet
            eitri::fs::write(b, &file, "ONE\n").unwrap();
            svc.intake_once().await.unwrap();
            assert_eq!(texts().await, draft("one\ntwo\n"));
            // the editor took the other line in
            let step = skra::Step {
                doc,
                first: EventId {
                    writer: WriterId([9; 16]),
                    seq: 0,
                },
                parents: Version::of(e.last.into_iter().collect()),
                time_ms: 1,
                kind: skra::StepKind::Typed { continues: false },
                user: false,
                made: skra::Made::Disk,
                group: None,
                line: 0,
                edits: vec![skra::StepEdit {
                    at: 0,
                    del: "one\n".into(),
                    ins: "ONE\n".into(),
                    ..skra::StepEdit::default()
                }],
                before: Vec::new(),
                after: Vec::new(),
            };
            let taken = skra::Disk {
                doc,
                path: Some(file.clone()),
                edits: step.edits.clone(),
                step: Some(step),
                file: hash("ONE\n"),
                clean: false,
                head: None,
                time_ms: 1,
            };
            e.journal
                .append_disk(b, taken, Box::new(|| Ok(b"ONE\n".to_vec())))
                .unwrap();
            e.journal.sync(b).unwrap();
            assert_eq!(texts().await, draft("ONE\ntwo\n"));
            // the last typing is taken back: the file has the text again
            e.push(
                b,
                Op::Delete {
                    doc,
                    pos: 4,
                    len: 4,
                    text: "two\n".into(),
                },
            );
            e.journal.sync(b).unwrap();
            assert!(texts().await.is_empty(), "a reader gets the file");
        })
    })
    .unwrap();
}

/// The journals of all files are in one folder. Each project gets the text of its own files: not that of another project,
/// of a checkout inside it, of a folder beside it whose name starts with its own, or of a journal that names no file.
#[test]
fn a_journal_is_of_the_project_whose_file_it_names() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let at = |path: &str| d.path().join(path);
            for project in ["one", "one/inner", "one-more"] {
                eitri::fs::create_dir_all(b, at(project).join(".git")).unwrap();
                let head = at(project).join(".git/HEAD");
                eitri::fs::write(b, head, "ref: refs/heads/main\n").unwrap();
            }
            let (one, inner) = (at("one"), at("one/inner"));
            trunk_of(&svc, &one).await;
            trunk_of(&svc, &inner).await;
            let root = svc.journals();
            for (n, path) in ["one/a.rs", "one/inner/a.rs", "one-more/a.rs"]
                .into_iter()
                .enumerate()
            {
                let doc = skra::doc_id_of(&at(path));
                name_journal(b, &root, doc, &at(path));
                let w = WriterId([n as u8 + 1; 16]);
                Editor::new(b, &root, w, doc.0, "a.rs", None).type_text(b, path);
            }
            let nameless = Journal::open(b, &root, DocId(9)).unwrap();
            nameless
                .append(b, &event(WriterId([9; 16]), 0, &[], create(9, "b.rs")))
                .unwrap();
            nameless.sync(b).unwrap();
            for (project, want) in [(&one, "one/a.rs"), (&inner, "one/inner/a.rs")] {
                let got = svc.unsaved_texts(project).await.unwrap();
                let texts: Vec<(&str, &[u8])> =
                    got.texts.iter().map(|(p, t)| (p.as_str(), &**t)).collect();
                assert_eq!(texts, [("a.rs", want.as_bytes())]);
                assert!(got.unplaced.is_empty(), "{:?}", got.unplaced);
            }
        })
    })
    .unwrap();
}

/// One agent writes a different file in each of two tasks' forks of one trunk, and both forks are merged: the trunk has
/// both texts. Each fork numbered the agent's events from the trunk's top, so the second merge dropped them as events the
/// trunk had.
#[test]
fn two_forks_of_one_writer_both_reach_the_trunk() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let svc = service(d.path()).await;
        svc.set_hooks(Hooks {
            declared: Arc::new(|_| Some(vec!["src/*.rs".to_string()])),
            note: Arc::new(|_| {}),
            quarantined: Arc::new(|_| {}),
            ..Hooks::default()
        });
        let trunk = trunk_of(&svc, d.path()).await;
        let mut forks = Vec::new();
        for task in [7, 8] {
            let p =
                serde_json::json!({ "from": trunk.0, "task": task, "req": format!("fork-{task}") });
            let view = svc
                .fork("user", serde_json::from_value(p).unwrap())
                .await
                .unwrap();
            forks.push(StreamId(view.id));
        }
        svc.edit_as(&ext(), edit_new(forks[0], "src/a.rs", "fn a() {}\n"))
            .await
            .unwrap();
        svc.edit_as(&ext(), edit_new(forks[1], "src/b.rs", "fn b() {}\n"))
            .await
            .unwrap();
        for (n, fork) in forks.iter().enumerate() {
            let p =
                serde_json::json!({ "into": trunk.0, "from": fork.0, "req": format!("merge-{n}") });
            svc.merge("user", serde_json::from_value(p).unwrap())
                .await
                .unwrap();
        }
        let (a, b) = svc
            .call(move |b, st| -> villa::Result<_> {
                Ok((
                    st.text(b, trunk, Path::new("src/a.rs"))?,
                    st.text(b, trunk, Path::new("src/b.rs"))?,
                ))
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(a.as_deref(), Some("fn a() {}\n".as_bytes()));
        assert_eq!(b.as_deref(), Some("fn b() {}\n".as_bytes()));
    })
}

/// Each editor run writes as its own writer. The user's undo takes back the last change in the stream's order, of
/// whichever run made it, and the hub writes the inverse as a writer of its own that writes no new text.
#[test]
fn the_users_undo_covers_every_editor_writer_and_is_written_by_the_hub() {
    saman::entry(|b2| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let first = editor_writer(&svc).await;
            let second = svc
                .call(|_b, st| {
                    st.writer(WriterSpec {
                        kind: WriterKind::Person,
                        name: "a second run".into(),
                        machine: "editor".into(),
                    })
                })
                .await
                .unwrap()
                .unwrap();
            let mut a = Editor::new(b2, &root, first, 1, "a.txt", None);
            a.type_text(b2, "one\n");
            svc.intake_once().await.unwrap();
            let mut z = Editor::new(b2, &root, second, 2, "b.txt", None);
            z.type_text(b2, "two\n");
            svc.intake_once().await.unwrap();
            for (req, a_text, b_text) in [("u1", "one\n", ""), ("u2", "", "")] {
                let p = serde_json::json!({"stream": trunk.0, "req": req});
                let undone = svc
                    .undo("user", serde_json::from_value(p).unwrap())
                    .await
                    .unwrap();
                assert_eq!(undone.events, 1, "{req}");
                let (a_now, b_now) = svc
                    .call(move |b, st| -> villa::Result<_> {
                        Ok((
                            st.text(b, trunk, Path::new("a.txt"))?,
                            st.text(b, trunk, Path::new("b.txt"))?,
                        ))
                    })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(a_now.as_deref(), Some(a_text.as_bytes()), "{req}");
                assert_eq!(b_now.as_deref(), Some(b_text.as_bytes()), "{req}");
            }
            let last = events_of(&svc, trunk).await.pop().unwrap();
            let spec = svc
                .call(move |_b, st| st.writer_of(last.id.writer))
                .await
                .unwrap()
                .expect("a registered writer");
            assert_eq!(spec.kind, WriterKind::Hub, "{spec:?}");
        })
    })
    .unwrap();
}

/// A writer that an editor run made for itself: no one has registered it.
fn run_writer(n: u8) -> WriterId {
    WriterId([n; 16])
}

/// A create of journal `doc` at `path` and one insert of `text`, by `w`.
fn typed(w: WriterId, doc: u64, path: &str, text: &str) -> [Event; 2] {
    [
        event(w, 0, &[], create(doc, path)),
        event(
            w,
            1,
            &[],
            Op::Insert {
                doc: DocId(doc),
                pos: 0,
                text: text.into(),
            },
        ),
    ]
}

async fn spec_of(svc: &Service, w: WriterId) -> Option<WriterSpec> {
    svc.call(move |_b, st| st.writer_of(w)).await.unwrap()
}

/// The text that the stream holds at `path`, also when no reader gets it.
async fn held_in(svc: &Service, s: StreamId, path: &'static str) -> String {
    svc.call(move |b, st| {
        let doc = st.paths(b, s).unwrap()[Path::new(path)];
        let v = st.stream_version(b, s).unwrap();
        let at = st.doc_at_any(b, s, doc, &v).unwrap();
        at.text.iter().collect()
    })
    .await
    .unwrap()
}

async fn text_in(svc: &Service, s: StreamId, path: &'static str) -> Option<String> {
    svc.call(move |b, st| st.text(b, s, Path::new(path)))
        .await
        .unwrap()
        .unwrap()
        .map(|t| String::from_utf8(t).unwrap())
}

/// An editor run makes its writer with no hub: the intake registers it with the first events it takes, as an editor's.
#[test]
fn a_run_that_was_offline_is_taken_later_under_its_own_writer() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = run_writer(7);
            journal_events(b, &root, 1, &typed(w, 1, "a.txt", "offline"));
            assert_eq!(spec_of(&svc, w).await, None);
            svc.intake_once().await.unwrap();
            assert_eq!(
                text_in(&svc, trunk, "a.txt").await.as_deref(),
                Some("offline")
            );
            let spec = spec_of(&svc, w).await.expect("registered");
            assert_eq!(spec.kind, WriterKind::Person);
            assert_eq!(spec.machine, "editor");
            assert_eq!(spec.name, "07".repeat(16));
        })
    })
    .unwrap();
}

/// Two runs, one after the other, in one document's journal: each numbers from 0 as its own writer.
#[test]
fn two_runs_write_in_one_journal() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let first = typed(run_writer(7), 1, "a.txt", "one ");
            journal_events(b, &root, 1, &first);
            svc.intake_once().await.unwrap();
            let next = event(
                run_writer(8),
                0,
                &[first[1].id],
                Op::Insert {
                    doc: DocId(1),
                    pos: 4,
                    text: "two".into(),
                },
            );
            journal_events(b, &root, 1, &[next]);
            svc.intake_once().await.unwrap();
            assert_eq!(
                text_in(&svc, trunk, "a.txt").await.as_deref(),
                Some("one two")
            );
        })
    })
    .unwrap();
}

/// A journal writes as an editor only: one that names an agent's writer is not taken, keeps its file, and the user is told.
#[test]
fn a_journal_that_names_an_agents_writer_is_refused() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let agent = svc
                .call(|_b, st| crate::streams::edit::agent_writer(st, &ext()))
                .await
                .unwrap()
                .unwrap();
            journal_events(b, &root, 1, &typed(agent, 1, "a.txt", "not mine"));
            svc.intake_once().await.unwrap();
            assert_eq!(count_events(&svc, trunk).await, 0);
            assert_eq!(
                spec_of(&svc, agent).await.unwrap().kind,
                WriterKind::Outside
            );
            let (kept, _) = Journal::read_from(b, &root, DocId(1), Default::default()).unwrap();
            assert_eq!(kept.len(), 2, "the journal keeps the text");
            let told = svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
            assert!(
                told.iter()
                    .any(|e| e.kind == "notice" && e.payload.contains("writer")),
                "{told:?}"
            );
        })
    })
    .unwrap();
}

/// A journal with no whole event that reads makes no writer.
#[test]
fn a_damaged_first_event_registers_no_writer() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            journal_events(b, &root, 1, &[]);
            append_bad_frame(b, &root, 1);
            let before = svc
                .call(|_b, st| st.writers_of(WriterKind::Person, "editor"))
                .await
                .unwrap()
                .unwrap();
            svc.intake_once().await.unwrap();
            let after = svc
                .call(|_b, st| st.writers_of(WriterKind::Person, "editor"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after, before);
        })
    })
    .unwrap();
}

/// What one editor run types on its own clashed event, also through a second event, stands on that event and not on the
/// one that the stream has under the id: all of it is set aside.
#[test]
fn typing_of_the_same_writer_on_a_clashed_event_is_set_aside_with_it() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = run_writer(7);
            let good = typed(w, 1, "a.txt", "good ");
            journal_events(b, &root, 1, &good);
            svc.intake_once().await.unwrap();
            let insert = |seq: u64, parent: EventId, pos: usize, text: &str| {
                event(
                    w,
                    seq,
                    &[parent],
                    Op::Insert {
                        doc: DocId(1),
                        pos,
                        text: text.into(),
                    },
                )
            };
            let clash = insert(1, good[1].id, 5, "clashed");
            let after = insert(2, clash.id, 12, " after");
            let later = insert(3, after.id, 18, " later");
            journal_events(b, &root, 1, &[clash.clone(), after.clone(), later.clone()]);
            svc.intake_once().await.unwrap();
            assert_eq!(held_in(&svc, trunk, "a.txt").await, "good ");
            assert!(is_marked(&svc, &root, 1).await, "the text is not known");
            let whole: Vec<Event> = quarantined_of(&svc, &root, 1)
                .await
                .into_iter()
                .filter_map(|r| match r.why {
                    skra::BadWhy::Clash { event } => Some(event),
                    _ => None,
                })
                .collect();
            assert_eq!(whole, [clash, after, later]);
        })
    })
    .unwrap();
}

/// A clash does not stop a journal for ever: the event and what stands on it are in the quarantine with their text, the
/// user is told, and an edit that does not stand on it is taken. Nothing typed is in neither place.
#[test]
fn a_clash_is_set_aside_with_its_text_and_the_journal_goes_on() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = run_writer(7);
            let good = typed(w, 1, "a.txt", "good ");
            journal_events(b, &root, 1, &good);
            svc.intake_once().await.unwrap();
            let insert = |seq: u64, parent: EventId, pos: usize, text: &str| {
                event(
                    w,
                    seq,
                    &[parent],
                    Op::Insert {
                        doc: DocId(1),
                        pos,
                        text: text.into(),
                    },
                )
            };
            // the number of the first insert again, with another text, and typing on top of it
            let clash = insert(1, good[1].id, 5, "clashed");
            let after = insert(2, clash.id, 12, " after");
            let beside = event(
                run_writer(8),
                0,
                &[good[1].id],
                Op::Insert {
                    doc: DocId(1),
                    pos: 5,
                    text: "beside".into(),
                },
            );
            journal_events(b, &root, 1, &[clash.clone(), after.clone(), beside]);
            svc.intake_once().await.unwrap();
            assert_eq!(held_in(&svc, trunk, "a.txt").await, "good beside");
            let held: Vec<String> = quarantined_of(&svc, &root, 1)
                .await
                .into_iter()
                .filter_map(|r| match r.why {
                    skra::BadWhy::Clash { event } => match event.op {
                        Op::Insert { text, .. } => Some(text),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            assert_eq!(held, ["clashed", " after"]);
            // the rows keep the journal's events whole: their parents, their place and their kind, also the one that only
            // stands on the clashed one
            let whole: Vec<Event> = quarantined_of(&svc, &root, 1)
                .await
                .into_iter()
                .filter_map(|r| match r.why {
                    skra::BadWhy::Clash { event } => Some(event),
                    _ => None,
                })
                .collect();
            assert_eq!(whole, [clash.clone(), after.clone()]);
            assert!(is_marked(&svc, &root, 1).await, "the text is not known");
            let told = svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
            assert!(
                told.iter()
                    .any(|e| e.kind == "notice" && e.payload.contains("quarantine:")),
                "{told:?}"
            );
        })
    })
    .unwrap();
}

/// A number that JSON does not hold exactly is set aside, not taken.
#[test]
fn a_journal_number_of_2_to_the_53_is_quarantined() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            journal_events(
                b,
                &root,
                1,
                &[event(run_writer(7), 1 << 53, &[], create(1, "a.txt"))],
            );
            svc.intake_once().await.unwrap();
            assert_eq!(count_events(&svc, trunk).await, 0);
            assert_eq!(quarantined_of(&svc, &root, 1).await.len(), 1);
        })
    })
    .unwrap();
}

/// What a reader gets of `path` in stream `s`: the text, or why there is none.
async fn is_marked(svc: &Service, root: &Path, doc: u64) -> bool {
    let root = root.to_path_buf();
    svc.call(move |_b, st| st.marked(&root, DocId(doc)))
        .await
        .unwrap()
        .unwrap()
}

async fn read_of(
    svc: &Service,
    s: StreamId,
    path: &'static str,
) -> Result<Option<Vec<u8>>, String> {
    svc.call(move |b, st| st.text(b, s, Path::new(path)).map_err(|e| e.to_string()))
        .await
        .unwrap()
}

/// A new file's `Create` is in no text: a `Base` after it sets no typing aside.
#[test]
fn a_create_before_the_first_base_is_no_typing() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let mut e = Editor::new(b, &root, w, 2, "b.txt", None);
            let file = d.path().join("b.txt");
            eitri::fs::write(b, &file, "x\n").unwrap();
            let hash = skra::content_hash(b"x\n");
            e.journal.base(b, e.doc, hash, Some(&file)).unwrap();
            e.type_text(b, "one ");
            svc.intake_once().await.unwrap();
            let got = read_of(&svc, trunk, "b.txt").await;
            assert!(matches!(&got, Ok(Some(_))), "{got:?}");
        })
    })
    .unwrap();
}

/// The journal says that the text the editor types on is not the text of its file before (a `Base` of another text): the
/// stream's text of that document would be a wrong one, so no reader gets it.
#[test]
fn a_text_that_the_editors_journal_contradicts_is_not_given_to_a_reader() {
    saman::entry(|b| {
        run(async {
            let d = tempfile::tempdir().unwrap();
            let svc = service(d.path()).await;
            let trunk = trunk_of(&svc, d.path()).await;
            let root = journal_root(&svc, d.path());
            let w = editor_writer(&svc).await;
            let hash = |t: &str| skra::content_hash(t.as_bytes());
            let mut aside = Editor::new(b, &root, w, 1, "a.txt", None);
            aside.type_text(b, "typed ");
            let other = person(&svc, "second window").await;
            let mut clean = Editor::new(b, &root, other, 2, "b.txt", None);
            clean.journal.base(b, clean.doc, hash(""), None).unwrap();
            clean.type_text(b, "one ");
            clean.save(b, hash("one "));
            // the same text again: the file did not change between the two runs
            clean
                .journal
                .base(b, clean.doc, hash("one "), None)
                .unwrap();
            clean.type_text(b, "two ");
            clean.save(b, hash("one two "));
            svc.intake_once().await.unwrap();
            for p in ["a.txt", "b.txt"] {
                assert!(read_of(&svc, trunk, p).await.unwrap().is_some(), "{p}");
            }
            // unsaved typing, then the file was found changed
            aside
                .journal
                .base(b, aside.doc, hash("changed"), None)
                .unwrap();
            aside.journal.sync(b).unwrap();
            // a saved document whose file changed, then more typing on it
            clean
                .journal
                .base(b, clean.doc, hash("formatted"), None)
                .unwrap();
            clean.journal.sync(b).unwrap();
            svc.intake_once().await.unwrap();
            assert!(
                read_of(&svc, trunk, "b.txt").await.is_ok(),
                "nothing is typed on the new text yet"
            );
            clean.type_text(b, "three");
            svc.intake_once().await.unwrap();
            for p in ["a.txt", "b.txt"] {
                let why = read_of(&svc, trunk, p).await.unwrap_err();
                assert!(why.contains("not known") && why.contains(p), "{why}");
                assert!(
                    svc.edit_as(&ext(), edit_new(trunk, p, "over it\n"))
                        .await
                        .is_err(),
                    "an agent's edit would be against a wrong text: {p}"
                );
            }
            // the others answer, and the marked ones are named with why
            // a run has its own writer: an id is one in the whole store
            let third = person(&svc, "third window").await;
            let mut more = Editor::new(b, &root, third, 3, "c.txt", None);
            more.type_text(b, "third");
            let got = svc.unsaved_texts(d.path()).await.unwrap();
            let names: Vec<&str> = got.texts.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(names, ["c.txt"]);
            let marked: Vec<&str> = got.unknown.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(marked, ["a.txt", "b.txt"]);
            assert!(
                got.unknown
                    .iter()
                    .all(|(_, why)| why.words.contains("changed")),
                "{:?}",
                got.unknown
            );
        })
    })
    .unwrap();
}
