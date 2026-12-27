//! What the bridge's tests share: a store in a temporary folder, writers, files put into a stream as events, and a git
//! repository's files read back.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hulda::Secret;
use skra::{DocId, Event, EventId, Op, StreamId, Version, WriterId};
use spor::{Cause, Store, TakeFrom, WriterKind, WriterSpec};

/// Branch `name` of the one repository of these tests.
pub fn on(name: &str) -> spor::RepoBranch {
    spor::RepoBranch {
        repo: PathBuf::from("/repo"),
        name: name.to_owned(),
    }
}

pub fn store(b: &saman::Blocking, dir: &Path) -> Store {
    let bus = straumr::Bus::new(straumr::Limits::default());
    Store::open(b, dir, Secret::new([7; 32]), bus).expect("the store opens")
}

pub fn writer(st: &mut Store, kind: WriterKind, name: &str) -> WriterId {
    st.writer(WriterSpec {
        kind,
        name: name.into(),
        machine: "m1".into(),
    })
    .expect("a writer")
}

pub fn person(st: &mut Store, name: &str) -> WriterId {
    writer(st, WriterKind::Person, name)
}

fn doc_id(w: WriterId, seq: u64) -> DocId {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in w.0.iter().chain(seq.to_le_bytes().iter()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    DocId(h)
}

fn event(w: WriterId, seq: u64, parents: Vec<EventId>, op: Op) -> Event {
    Event {
        id: EventId { writer: w, seq },
        parents: Version::of(parents),
        task: None,
        time_ms: seq * 10,
        op,
    }
}

fn take(b: &saman::Blocking, st: &mut Store, s: StreamId, evs: &[Event]) {
    st.take(b, s, evs, &Cause::default(), TakeFrom::Tool)
        .expect("a take");
}

/// A document at `path` with `content`, by writer `w`. A document held as bytes has one char for each byte.
pub fn put(
    b2: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    w: WriterId,
    path: &str,
    content: &[u8],
    as_bytes: bool,
) -> DocId {
    let seq = st.next_seq(w).expect("a seq");
    let doc = doc_id(w, seq);
    let parents = st.path_parents(b2, s).expect("path parents");
    let mut evs = vec![event(
        w,
        seq,
        parents,
        Op::Create {
            doc,
            path: PathBuf::from(path),
            bytes: as_bytes,
        },
    )];
    if !content.is_empty() {
        let text: String = if as_bytes {
            content.iter().map(|&b| char::from(b)).collect()
        } else {
            String::from_utf8(content.to_vec()).expect("UTF-8 content")
        };
        evs.push(event(w, seq + 1, vec![], Op::Insert { doc, pos: 0, text }));
    }
    take(b2, st, s, &evs);
    doc
}

/// An insert into a document, as [`insert`] takes it (as `bru::By` holds who ingests): `text` at `pos` of `doc`,
/// after `parents`.
pub struct Ins<'a> {
    pub doc: DocId,
    pub pos: usize,
    pub text: &'a str,
    pub parents: Vec<EventId>,
}

/// The insert `ins` by `w`. Its id.
pub fn insert(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    w: WriterId,
    ins: Ins<'_>,
) -> EventId {
    let Ins {
        doc,
        pos,
        text,
        parents,
    } = ins;
    let seq = st.next_seq(w).expect("a seq");
    let ev = event(
        w,
        seq,
        parents,
        Op::Insert {
            doc,
            pos,
            text: text.into(),
        },
    );
    let id = ev.id;
    take(b, st, s, &[ev]);
    id
}

/// The events a new edit of `doc` names as its parents now: the document's maximal events.
pub fn tip(b: &saman::Blocking, st: &mut Store, s: StreamId, doc: DocId) -> Vec<EventId> {
    let v = st.stream_version(b, s).expect("a version");
    st.doc_at(b, s, doc, &v).expect("a document").parents
}

/// The document is removed by `w`.
pub fn remove(b: &saman::Blocking, st: &mut Store, s: StreamId, w: WriterId, doc: DocId) {
    let seq = st.next_seq(w).expect("a seq");
    let parents = st.path_parents(b, s).expect("path parents");
    take(b, st, s, &[event(w, seq, parents, Op::Remove { doc })]);
}

/// The bytes of the file at `path` in the stream now.
pub fn text(b: &saman::Blocking, st: &mut Store, s: StreamId, path: &str) -> Vec<u8> {
    st.text(b, s, Path::new(path))
        .expect("a read")
        .unwrap_or_else(|| panic!("no document at {path}"))
}

/// Every file of the stream now: path and bytes.
pub fn files(b: &saman::Blocking, st: &mut Store, s: StreamId) -> BTreeMap<String, Vec<u8>> {
    let paths: Vec<PathBuf> = st.paths(b, s).expect("paths").into_keys().collect();
    paths
        .into_iter()
        .map(|p| {
            let bytes = st.text(b, s, &p).expect("a read").expect("a document");
            (p.to_string_lossy().into_owned(), bytes)
        })
        .collect()
}

/// A new repository in `dir`.
pub fn repo(dir: &Path) -> gix::Repository {
    gix::init(dir).expect("a repository")
}

/// The files of commit `c`: path and bytes.
pub fn tree_files(repo: &gix::Repository, c: gix::ObjectId) -> BTreeMap<String, Vec<u8>> {
    use gix::objs::tree::EntryKind;
    let tree = repo
        .find_commit(c)
        .expect("a commit")
        .tree()
        .expect("a tree");
    let mut out = BTreeMap::new();
    for e in tree.traverse().breadthfirst.files().expect("a walk") {
        if matches!(e.mode.kind(), EntryKind::Blob | EntryKind::BlobExecutable) {
            let blob = repo.find_blob(e.oid).expect("a blob");
            out.insert(e.filepath.to_string(), blob.data.clone());
        }
    }
    out
}
