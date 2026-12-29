//! The outside agents' edit tools (`stream_read`, `stream_edit`, `stream_write`): an edit is events of the agent's own
//! writer, taken as `TakeFrom::Tool`, in the stream of the agent's task, on its declared paths only.

use std::path::{Path, PathBuf};

use runstav::methods::streams::{Edit, EditParams, Edited};
use sha2::{Digest, Sha256};
use skra::{DocId, Event, EventId, Op, StreamId, TaskId, Version, WriterId, content_hash};
use spor::{Cause, OnDisk, Store, TakeFrom, WriterKind, WriterSpec};

use super::{Hooks, Service, paths};

/// Who edits: a session of the hub (`s-…`) or a bound outside agent (`ext:KIND:…`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub sid: String,
    /// The folder that its text is of: the project or worktree that it writes in now. None: it is not known.
    pub root: Option<PathBuf>,
}

/// The agent's own writer in the registry: one for each agent session and folder that it writes in, the same each time. A
/// session can write in more than one folder (a job in another worktree, a bridge that comes back in another project).
pub(crate) fn agent_writer(st: &mut Store, who: &Agent) -> villa::Result<WriterId> {
    let kind = if stjorn::outside::is_ext(&who.sid) {
        WriterKind::Outside
    } else {
        WriterKind::Agent
    };
    st.writer(WriterSpec {
        kind,
        name: who.sid.clone(),
        machine: match &who.root {
            Some(root) => root.to_string_lossy().into_owned(),
            None => "hub".into(),
        },
    })
}

/// The id of the document that a tool makes at `path` of stream `s`: a function of both, so a repeat finds the same one.
/// It has the number of the event that makes it, so a new file at the path of a renamed one gets an id of its own.
fn doc_for(s: StreamId, path: &Path, seq: u64) -> DocId {
    let mut h = Sha256::new();
    h.update(s.0.to_le_bytes());
    h.update(seq.to_le_bytes());
    h.update(path.as_os_str().as_encoded_bytes());
    let d = h.finalize();
    let mut n = [0u8; 8];
    n.copy_from_slice(&d[..8]);
    DocId(u64::from_le_bytes(n))
}

fn now_ms() -> u64 {
    (crate::clock::wall_secs() * 1000.0).max(0.0) as u64
}

/// An event's ids as the wire writes a version.
pub(super) fn ids_of(v: &Version) -> Vec<String> {
    v.0.iter().map(spor::id_str).collect()
}

/// The version that `ids` name.
pub(super) fn version_of(ids: &[String]) -> villa::Result<Version> {
    let mut out = Vec::with_capacity(ids.len());
    for s in ids {
        out.push(
            spor::parse_id(s)
                .ok_or_else(|| villa::Error::invalid(format!("{s:?} is not an event id")))?,
        );
    }
    Ok(Version::of(out))
}

/// Numbers the events of one writer in a row.
struct Maker {
    w: WriterId,
    seq: u64,
    task: Option<TaskId>,
}

impl Maker {
    fn make(&mut self, parents: Vec<EventId>, op: Op) -> Event {
        let id = EventId {
            writer: self.w,
            seq: self.seq,
        };
        self.seq += 1;
        Event {
            id,
            parents: Version::of(parents),
            task: self.task,
            time_ms: now_ms(),
            op,
        }
    }
}

/// Who the events of a change are by: a writer, and the task it works on.
#[derive(Clone, Copy)]
pub(crate) struct By(pub WriterId, pub Option<TaskId>);

/// Where the intake's disk take writes: the version that the old text is read at (none: the newest), and the id of a
/// document that the stream does not have.
#[derive(Clone, Copy)]
pub(crate) struct Onto<'a> {
    pub at: Option<&'a Version>,
    pub doc: DocId,
}

/// The one way a change of one file of the disk comes into stream `s`: the file at `rel` has `text` (none: it is gone)
/// and `by` wrote it.  The difference from the version that was on disk last ([`Store::disk_base`]) is that writer's
/// events, and the version with this text is noted as on disk in the same commit.  A writer of the disk writes the file
/// first and then calls this.  The number of events it took.
#[allow(clippy::too_many_arguments)]
pub(crate) fn take_disk(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    rel: &Path,
    text: Option<&str>,
    by: By,
    cause: &Cause,
) -> villa::Result<u32> {
    let Some(doc) = st.paths(b, s)?.get(rel).copied() else {
        // what the user typed in this new file is nowhere: no text of it is put in the stream beside that
        if st.not_known_for_disk_at(s, rel)? {
            return Ok(0);
        }
        let (_, added) = take_at(b, st, s, rel, text, by, None, cause)?;
        st.disk_taken(s, rel)?;
        return Ok(added);
    };
    let new: Option<Vec<char>> = text.map(|t| t.chars().collect());
    let at = st.disk_base(b, s, doc, new.as_deref())?;
    // a text that the file is not the full truth of is refused, as for every tool
    if st.not_known_for_disk(doc)? {
        st.doc_at(b, s, doc, &at)?;
    }
    let onto = Some(Onto { at: Some(&at), doc });
    let (_, added) = take_at(b, st, s, rel, text, by, onto, cause)?;
    st.disk_taken(s, rel)?;
    Ok(added)
}

/// [`take_disk`] with the version it starts from given (`onto`; none: a file the stream does not have): the version of
/// the document that has the file's text (none: the file is gone), and the number of events taken.
#[allow(clippy::too_many_arguments)]
pub(super) fn take_at(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    rel: &Path,
    text: Option<&str>,
    by: By,
    onto: Option<Onto<'_>>,
    cause: &Cause,
) -> villa::Result<(Option<Version>, u32)> {
    let was = onto.and_then(|o| Some((o.doc, o.at?.clone())));
    let evs = whole_text_events(b, st, s, by, rel, text, onto)?;
    let held = match text {
        None => None,
        Some(text) => {
            let made = evs.iter().find_map(|e| match e.op {
                Op::Create { doc, .. } => Some(doc),
                _ => None,
            });
            let doc = st.paths(b, s)?.get(rel).copied().or(made);
            let last = evs
                .iter()
                .rev()
                .find(|e| matches!(e.op, Op::Insert { .. } | Op::Delete { .. }));
            let version = match (last, &was, doc) {
                (Some(last), _, _) => Version::of(vec![last.id]),
                (None, Some((doc, at)), _) => Version::of(st.doc_at_any(b, s, *doc, at)?.parents),
                (None, None, Some(doc)) if made.is_none() => {
                    let at = st.stream_version(b, s)?;
                    Version::of(st.doc_at_any(b, s, doc, &at)?.parents)
                }
                (None, None, _) => Version::of(Vec::new()),
            };
            doc.map(|doc| {
                let hash = content_hash(text.as_bytes());
                (doc, OnDisk { hash, version })
            })
        }
    };
    let version = held.as_ref().map(|(_, row)| row.version.clone());
    if evs.is_empty() {
        if let Some((doc, row)) = &held {
            st.put_on_disk(s, *doc, row)?;
        }
        return Ok((version, 0));
    }
    let taken = st.take_on_disk(
        b,
        s,
        &evs,
        cause,
        TakeFrom::Tool,
        held.into_iter().collect(),
    )?;
    Ok((version, taken.added))
}

/// The events that make the text of the file at `path` of stream `s` be `text`: a new document, or the old text replaced.
/// None when the file has that text already, or when `text` is none (the file is to go).
pub(crate) fn whole_text_events(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    by: By,
    path: &Path,
    text: Option<&str>,
    onto: Option<Onto<'_>>,
) -> villa::Result<Vec<Event>> {
    let By(w, task) = by;
    let mut mk = Maker {
        w,
        seq: st.next_seq(w)?,
        task,
    };
    let doc = st.paths(b, s)?.get(path).copied();
    let mut evs = Vec::new();
    match (doc, text) {
        (None, None) => {}
        (None, Some(text)) => {
            let doc = onto.map_or_else(|| doc_for(s, path, mk.seq), |o| o.doc);
            let create = mk.make(
                st.path_parents(b, s)?,
                Op::Create {
                    doc,
                    path: path.to_path_buf(),
                    bytes: false,
                },
            );
            evs.push(create);
            // for the intake: typing of an editor's journal can be in the stream with no file for it (a journal with no
            // `Base`), and the file's text is then a change of that typing
            let typed = match onto {
                Some(o) => {
                    let v = match o.at {
                        Some(v) => v.clone(),
                        None => st.stream_version(b, s)?,
                    };
                    Some(st.doc_at_any(b, s, doc, &v)?).filter(|at| !at.parents.is_empty())
                }
                None => None,
            };
            match typed {
                Some(at) => {
                    let old: String = at.text.iter().collect();
                    changed_lines(&mut mk, doc, at.parents, &old, text, &mut evs);
                }
                // a text event's parents are the document's text events: a new document has none (the Create is a path
                // event)
                None if !text.is_empty() => evs.push(mk.make(
                    Vec::new(),
                    Op::Insert {
                        doc,
                        pos: 0,
                        text: text.to_owned(),
                    },
                )),
                None => {}
            }
        }
        (Some(doc), None) => {
            evs.push(mk.make(st.path_parents(b, s)?, Op::Remove { doc }));
        }
        (Some(doc), Some(text)) => {
            if st.doc_is_bytes(b, s, doc)? {
                return Err(villa::Error::refused(format!(
                    "{} is not text: a tool does not change it",
                    path.display()
                )));
            }
            let v = match onto.and_then(|o| o.at) {
                Some(v) => v.clone(),
                None => st.stream_version(b, s)?,
            };
            // the intake makes a text that is not known known again, so it reads past the mark
            let at = if onto.is_some() {
                st.doc_at_any(b, s, doc, &v)?
            } else {
                st.doc_at(b, s, doc, &v)?
            };
            let old: String = at.text.iter().collect();
            if old == text {
                return Ok(evs);
            }
            changed_lines(&mut mk, doc, at.parents, &old, text, &mut evs);
        }
    }
    Ok(evs)
}

/// The most that the line differences of one file's change take; the thread of the store waits for it.
const DIFF_LIMIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The events that change the text `old` of `doc`, whose text events end at `parents`, into `text`.
fn changed_lines(
    mk: &mut Maker,
    doc: DocId,
    mut parents: Vec<EventId>,
    old: &str,
    text: &str,
    evs: &mut Vec<Event>,
) {
    // the changed lines only (so the unchanged text keeps its authors), last first so an earlier position is not
    // moved by a later change; one causal chain from the version the text was read at
    use similar::{DiffOp, TextDiff};
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (
        old.split_inclusive('\n').collect(),
        text.split_inclusive('\n').collect(),
    );
    let mut start = vec![0usize];
    for l in &old_lines {
        start.push(start[start.len() - 1] + l.chars().count());
    }
    let mut edits: Vec<(usize, String, String)> = Vec::new();
    // a time limit: when it ends, the changes come out coarser and still give `text`
    let mut by = TextDiff::configure();
    by.timeout(DIFF_LIMIT);
    for op in by.diff_lines(old, text).ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete {
                old_index, old_len, ..
            } => edits.push((
                start[old_index],
                old_lines[old_index..old_index + old_len].concat(),
                String::new(),
            )),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => edits.push((
                start[old_index],
                String::new(),
                new_lines[new_index..new_index + new_len].concat(),
            )),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => edits.push((
                start[old_index],
                old_lines[old_index..old_index + old_len].concat(),
                new_lines[new_index..new_index + new_len].concat(),
            )),
        }
    }
    for (pos, del, ins) in edits.into_iter().rev() {
        if !del.is_empty() {
            let ev = mk.make(
                parents,
                Op::Delete {
                    doc,
                    pos,
                    len: del.chars().count(),
                    text: del,
                },
            );
            parents = vec![ev.id];
            evs.push(ev);
        }
        if !ins.is_empty() {
            let ev = mk.make(
                parents,
                Op::Insert {
                    doc,
                    pos,
                    text: ins,
                },
            );
            parents = vec![ev.id];
            evs.push(ev);
        }
    }
}

/// Document DOC as it was at version SEEN: what an edit's positions are in.
struct DocAt<'a> {
    doc: DocId,
    seen: &'a Version,
}

/// The events of `edits` (positions in the text of the document at `seen`): the last one first, so an earlier position is not
/// moved by a later change. `at` is the document and the version the positions are in.
fn edit_events(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    w: WriterId,
    task: Option<TaskId>,
    at: DocAt<'_>,
    edits: &[Edit],
) -> villa::Result<Vec<Event>> {
    let DocAt { doc, seen } = at;
    let at = st.doc_at(b, s, doc, seen)?;
    let mut mk = Maker {
        w,
        seq: st.next_seq(w)?,
        task,
    };
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|e| std::cmp::Reverse(e.at));
    let len = at.text.len() as u64;
    let mut parents = at.parents.clone();
    let mut evs = Vec::new();
    for e in sorted {
        if e.at.saturating_add(e.del) > len {
            return Err(villa::Error::invalid(format!(
                "an edit at {} of {} chars is past the end of the text ({len} chars)",
                e.at, e.del
            )));
        }
        let (pos, del) = (e.at as usize, e.del as usize);
        if del > 0 {
            let ev = mk.make(
                parents,
                Op::Delete {
                    doc,
                    pos,
                    len: del,
                    text: at.text[pos..pos + del].iter().collect(),
                },
            );
            parents = vec![ev.id];
            evs.push(ev);
        }
        if !e.ins.is_empty() {
            let ev = mk.make(
                parents,
                Op::Insert {
                    doc,
                    pos,
                    text: e.ins.clone(),
                },
            );
            parents = vec![ev.id];
            evs.push(ev);
        }
    }
    Ok(evs)
}

/// `p`'s edit as `who`, on the store's thread.
fn edit_inner(
    b: &saman::Blocking,
    st: &mut Store,
    hooks: &Hooks,
    who: &Agent,
    p: EditParams,
) -> villa::Result<Edited> {
    let s = StreamId(p.stream);
    let Some(task) = st.stream(s)?.task else {
        return Err(villa::Error::refused(format!(
            "stream {} is no task's: an agent edits the stream of its task, on the paths its task has declared",
            s.0
        )));
    };
    let declared = (hooks.declared)(task)
        .ok_or_else(|| villa::Error::refused(format!("task {} has no declared files", task.0)))?;
    let path = PathBuf::from(&p.path);
    if !paths::allowed(&declared, &path) {
        return Err(villa::Error::refused(format!(
            "{} is not one of the declared files of task {}",
            p.path, task.0
        )));
    }
    let w = agent_writer(st, who)?;
    let evs = match (&p.text, p.edits.is_empty()) {
        (Some(text), _) => whole_text_events(b, st, s, By(w, Some(task)), &path, Some(text), None)?,
        (None, true) => {
            return Err(villa::Error::invalid(
                "an edit names `edits` or the whole new `text`",
            ));
        }
        (None, false) => {
            let doc = st.paths(b, s)?.get(&path).copied().ok_or_else(|| {
                villa::Error::not_found(format!(
                    "stream {} has no file {}: write it whole first",
                    s.0, p.path
                ))
            })?;
            let seen = if p.seen.is_empty() {
                st.stream_version(b, s)?
            } else {
                version_of(&p.seen)?
            };
            edit_events(
                b,
                st,
                s,
                w,
                Some(task),
                DocAt { doc, seen: &seen },
                &p.edits,
            )?
        }
    };
    let cause = Cause {
        session: Some(who.sid.clone()),
        task: Some(task.0.to_string()),
        ..Cause::default()
    };
    let taken = st.take(b, s, &evs, &cause, TakeFrom::Tool)?;
    Ok(Edited {
        added: taken.added,
        version: ids_of(&st.stream_version(b, s)?),
    })
}

impl Service {
    /// `p`'s edit as `who`. A path outside the task's declared ones is `Kind::Refused` and writes no event.
    pub async fn edit_as(&self, who: &Agent, p: EditParams) -> villa::Result<Edited> {
        let (hooks, who) = (self.hooks(), who.clone());
        self.call(move |b, st| edit_inner(b, st, &hooks, &who, p))
            .await?
    }
}
