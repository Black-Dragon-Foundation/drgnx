//! Files and commits in, as events.
//!
//! A file is diffed against the document's text at `seen`, the version the outside tool read, and its events name the
//! document's events at `seen` as their parents. So they are concurrent with what was typed after `seen`, and the merge
//! keeps both.

use crate::Top;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use skra::{DocId, Event, EventId, Op, StreamId, TaskId, Version, WriterId, content_hash};
use spor::{Cause, OnDisk, Store, TakeFrom, WriterKind, WriterSpec};

use crate::bytes::{chars_of_bytes, chars_of_text};
use crate::diff::char_edits;
use crate::plain;

/// What an ingest did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ingested {
    /// Events the stream took.
    pub events: u32,
    /// Files that changed (made, edited or removed).
    pub files: u32,
    /// Files that were text and are bytes now.
    pub became_bytes: Vec<PathBuf>,
    /// Files of a take of the disk that were left out: the hub does not know the editor's text of them.
    pub not_known: Vec<PathBuf>,
}

/// Who an ingest's edits are of and what they answer: `writer`'s edits against the text at `seen`, the take carrying
/// `cause` (`Cause::default()` says there is none).
#[derive(Clone, Copy, Debug)]
pub struct By<'a> {
    /// The writer the events are of.
    pub writer: WriterId,
    /// The version the writer read: the events' parents.
    pub seen: &'a Version,
    /// What the take answers.
    pub cause: &'a Cause,
}

fn registered(st: &mut Store, kind: WriterKind, name: String) -> villa::Result<WriterId> {
    st.writer(WriterSpec {
        kind,
        name,
        machine: "local".into(),
    })
}

/// The writer of an outside tool (`outside:<tool>`).
pub fn outside_writer(st: &mut Store, tool: &str) -> villa::Result<WriterId> {
    if tool.is_empty() {
        return Err(villa::Error::invalid("an outside tool has no name"));
    }
    registered(st, WriterKind::Outside, format!("outside:{tool}"))
}

/// The writer of a commit (`git:<commit id>`).
pub fn git_writer(st: &mut Store, commit: gix::ObjectId) -> villa::Result<WriterId> {
    registered(st, WriterKind::Git, format!("git:{commit}"))
}

/// The events of one ingest, numbered from the writer's next free number.
struct Emit {
    writer: WriterId,
    seq: u64,
    task: Option<TaskId>,
    time_ms: u64,
    evs: Vec<Event>,
}

impl Emit {
    fn push(&mut self, parents: Vec<EventId>, op: Op) -> EventId {
        let id = EventId {
            writer: self.writer,
            seq: self.seq,
        };
        self.seq += 1;
        self.evs.push(Event {
            id,
            parents: Version::of(parents),
            task: self.task,
            time_ms: self.time_ms,
            op,
        });
        id
    }

    /// A document id no other writer's is likely to have: a hash of the writer and the next number.
    fn doc(&self) -> DocId {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in self.writer.0.iter().chain(self.seq.to_le_bytes().iter()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        DocId(h)
    }
}

/// A new document at `path` with `chars`.
fn create(e: &mut Emit, front: &mut Vec<EventId>, path: &Path, chars: &[char], as_bytes: bool) {
    let doc = e.doc();
    let id = e.push(
        std::mem::take(front),
        Op::Create {
            doc,
            path: path.to_path_buf(),
            bytes: as_bytes,
        },
    );
    *front = vec![id];
    if !chars.is_empty() {
        e.push(
            vec![],
            Op::Insert {
                doc,
                pos: 0,
                text: chars.iter().collect(),
            },
        );
    }
}

/// A new document held as bytes, or as text when the bytes are UTF-8.
fn create_file(e: &mut Emit, front: &mut Vec<EventId>, path: &Path, bytes: &[u8]) {
    match chars_of_text(bytes) {
        Some(chars) => create(e, front, path, &chars, false),
        None => create(e, front, path, &chars_of_bytes(bytes), true),
    }
}

fn read_error(path: &Path) -> impl FnOnce(std::io::Error) -> villa::Error + '_ {
    move |e| villa::Error::io(format!("reading {} failed", path.display())).with_source(e)
}

/// Takes what is on disk now: `files` (path and bytes; none: the file is gone) as the edits of `writer`, who wrote
/// them.  Each file's difference is made against the version that was on disk last ([`Store::disk_base`]), so text that
/// is in no file stays beside the change, and the version with the file's text is noted as on disk in the same commit.
pub fn take_disk_files(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    writer: WriterId,
    cause: &Cause,
) -> villa::Result<Ingested> {
    for path in files.keys() {
        plain(path)?;
    }
    let seen = st.stream_version(b, s)?;
    let by = By {
        writer,
        seen: &seen,
        cause,
    };
    apply(b, st, s, files, by, TakeFrom::Ingest, true)
}

/// [`take_disk_files`] of the files `paths` of the checkout `top`.  A path with no file there is a file that is gone.
pub fn take_disk_dir(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    top: &Top,
    paths: &[PathBuf],
    writer: WriterId,
    cause: &Cause,
) -> villa::Result<Ingested> {
    let files = read_files(b, top.dir(), paths)?;
    take_disk_files(b, st, s, files, writer, cause)
}

fn read_files(
    b: &saman::Blocking,
    root: &Path,
    paths: &[PathBuf],
) -> villa::Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    let mut files = BTreeMap::new();
    for path in paths {
        plain(path)?;
        let abs = root.join(path);
        let content = match eitri::fs::read(b, &abs) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(read_error(&abs)(e)),
        };
        files.insert(path.clone(), content);
    }
    Ok(files)
}

/// Brings stream `s` to `files` (path and bytes; none: the file is gone), as `by`'s edits.  `disk`: the files are what
/// is on disk ([`take_disk_files`]).
fn apply(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    by: By<'_>,
    from: TakeFrom,
    disk: bool,
) -> villa::Result<Ingested> {
    let By {
        writer,
        seen,
        cause,
    } = by;
    let mut e = Emit {
        writer,
        seq: st.next_seq(writer)?,
        task: st.stream(s)?.task,
        time_ms: stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0)),
        evs: Vec::new(),
    };
    let docs = st.paths(b, s)?;
    let mut front = st.path_parents(b, s)?;
    let mut out = Ingested::default();
    // for a take of the disk: each file's text, and the version it is when it has no event of this batch
    let mut held: Vec<(DocId, [u8; 32], Version)> = Vec::new();
    let mut from_disk: Vec<PathBuf> = Vec::new();
    for (path, content) in files {
        // what the user typed there is in no file and not in the stream: no change of the file is put beside it
        let marked = disk
            && match docs.get(&path).copied() {
                Some(doc) => st.not_known_for_disk(doc)?,
                None => st.not_known_for_disk_at(s, &path)?,
            };
        if marked {
            st.notice(
                s,
                &format!("not-taken:{}", path.display()),
                &format!(
                    "A change of {} was not taken: the hub does not know the editor's text of this file. Save it in the \
                     editor, or choose in the strip above it.",
                    path.display()
                ),
            )?;
            out.not_known.push(path);
            continue;
        }
        if disk {
            from_disk.push(path.clone());
        }
        match (docs.get(&path).copied(), content) {
            (None, None) => {}
            (None, Some(bytes)) => {
                let doc = e.doc();
                create_file(&mut e, &mut front, &path, &bytes);
                held.push((doc, content_hash(&bytes), Version::of(Vec::new())));
                out.files += 1;
            }
            (Some(doc), None) => {
                let was = match disk {
                    true => st.doc_at_any(b, s, doc, seen)?,
                    false => st.doc_at(b, s, doc, seen)?,
                };
                if was.exists {
                    let id = e.push(std::mem::take(&mut front), Op::Remove { doc });
                    front = vec![id];
                    out.files += 1;
                }
            }
            (Some(doc), Some(bytes)) => {
                let new = if st.doc_is_bytes(b, s, doc)? {
                    Some(chars_of_bytes(&bytes))
                } else {
                    chars_of_text(&bytes)
                };
                let Some(new) = new else {
                    let id = e.push(std::mem::take(&mut front), Op::Remove { doc });
                    front = vec![id];
                    let made = e.doc();
                    held.push((made, content_hash(&bytes), Version::of(Vec::new())));
                    create(&mut e, &mut front, &path, &chars_of_bytes(&bytes), true);
                    out.became_bytes.push(path);
                    out.files += 1;
                    continue;
                };
                let base = if disk {
                    st.disk_base(b, s, doc, Some(&new))?
                } else {
                    seen.clone()
                };
                let at = match disk {
                    true => st.doc_at_any(b, s, doc, &base)?,
                    false => st.doc_at(b, s, doc, &base)?,
                };
                held.push((doc, content_hash(&bytes), Version::of(at.parents.clone())));
                let edits = char_edits(&at.text, &new);
                if edits.is_empty() {
                    continue;
                }
                let mut prev = at.parents;
                for edit in edits {
                    if !edit.del.is_empty() {
                        let id = e.push(
                            prev,
                            Op::Delete {
                                doc,
                                pos: edit.pos,
                                len: edit.del.len(),
                                text: edit.del.iter().collect(),
                            },
                        );
                        prev = vec![id];
                    }
                    if !edit.ins.is_empty() {
                        let id = e.push(
                            prev,
                            Op::Insert {
                                doc,
                                pos: edit.pos,
                                text: edit.ins.iter().collect(),
                            },
                        );
                        prev = vec![id];
                    }
                }
                out.files += 1;
            }
        }
    }
    let rows: Vec<(DocId, OnDisk)> = held
        .into_iter()
        .filter(|_| disk)
        .map(|(doc, hash, was)| {
            let last = e.evs.iter().rev().find(|ev| {
                matches!(&ev.op, Op::Insert { doc: d, .. } | Op::Delete { doc: d, .. } if *d == doc)
            });
            let version = last.map_or(was, |ev| Version::of(vec![ev.id]));
            (doc, OnDisk { hash, version })
        })
        .collect();
    if e.evs.is_empty() {
        for (doc, row) in &rows {
            st.put_on_disk(s, *doc, row)?;
        }
    } else {
        let taken = st.take_on_disk(b, s, &e.evs, cause, from, rows)?;
        out.events = taken.added;
    }
    for path in &from_disk {
        st.disk_taken(s, path)?;
    }
    Ok(out)
}

/// The files `paths` under `root`, as `by`'s edits against the text of stream `s`. A path with no file under `root` is
/// a file that is gone.
pub fn ingest_dir(
    b2: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    root: &Path,
    paths: &[PathBuf],
    by: By<'_>,
) -> villa::Result<Ingested> {
    let files = read_files(b2, root, paths)?;
    apply(b2, st, s, files, by, TakeFrom::Ingest, false)
}

/// The files `files` (path and bytes; none: the file is gone) as `by`'s edits against the text of stream `s`:
/// [`ingest_dir`] for bytes the caller holds already (a change that is not on disk yet).
pub fn ingest_files(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    by: By<'_>,
) -> villa::Result<Ingested> {
    for path in files.keys() {
        plain(path)?;
    }
    apply(b, st, s, files, by, TakeFrom::Ingest, false)
}

/// The files of commit `c` as the git writer's edits against the stream now. A file of the stream that the commit has
/// not is removed.
///
/// Only tests can call it (feature `test-hooks`): a restore of a commit that a private file was left out of is not
/// handled in all cases.
#[cfg(any(test, feature = "test-hooks"))]
pub fn ingest_commit(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    repo: &gix::Repository,
    c: gix::ObjectId,
) -> villa::Result<Ingested> {
    use crate::io_err;
    use gix::objs::tree::EntryKind;

    let tree = repo
        .find_commit(c)
        .map_err(io_err("reading a git commit failed"))?
        .tree()
        .map_err(io_err("reading a git tree failed"))?;
    let walk = st.walk(b, s)?;
    let mut files: BTreeMap<PathBuf, Option<Vec<u8>>> =
        walk.files.into_keys().map(|p| (p, None)).collect();
    let entries = tree
        .traverse()
        .breadthfirst
        .files()
        .map_err(io_err("walking a git tree failed"))?;
    for entry in entries {
        if matches!(
            entry.mode.kind(),
            EntryKind::Blob | EntryKind::BlobExecutable
        ) {
            let blob = repo
                .find_blob(entry.oid)
                .map_err(io_err("reading a git blob failed"))?;
            let path = PathBuf::from(entry.filepath.to_string());
            plain(&path)?;
            // a file that the walk leaves out is not changed, and not removed
            if !walk.left_out.contains_key(&path) {
                files.insert(path, Some(blob.data.clone()));
            }
        }
    }
    let writer = git_writer(st, c)?;
    let seen = st.stream_version(b, s)?;
    let mut out = apply(
        b,
        st,
        s,
        files,
        By {
            writer,
            seen: &seen,
            cause: &Cause::default(),
        },
        TakeFrom::Git,
        false,
    )?;
    out.not_known.extend(walk.left_out.into_keys());
    Ok(out)
}
