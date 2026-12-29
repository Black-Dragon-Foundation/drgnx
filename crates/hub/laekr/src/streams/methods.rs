//! The `streams/*` methods: the service's answers in the wire's shapes (`runstav::methods::streams`), and the front's
//! handlers that check the caller and the task and write the stream's entity.
//!
//! A command that changes a stream takes a request key: the service arms it in the store (`Store::request`), the store's one
//! `transition` keeps the outcome with the change, and a repeat of the key answers the first outcome.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use runstav::line::REPLY_BUDGET;
use runstav::methods::files::Privacy;
use runstav::methods::streams::{
    CoarseRow, ConflictRow, EditParams, Edited, Events, EventsParams, ForkParams,
    JOURNAL_PATHS_MAX, Journal, JournalDoc, JournalParams, ListParams, Listed, MergeParams, Merged,
    OpenParams, Opened, ResolveParams, Resolved, STREAMS_DEFAULT_LIMIT, STREAMS_MAX_LIMIT,
    SettingRow, SettingSet, SettingSetParams, Settings, Status, StatusParams, StreamRef,
    StreamView, TEXT_DEFAULT_BYTES, Taken, Text, TextParams, UndoParams, Undone,
};
use runstav::page::{Multi, Page, page_offset, page_vec};
use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use skra::{DocId, Event, Record, StreamId, TaskId, Version, WriterId};
use spor::{
    CoarseWhy, Kept, Store, StreamState, UndoScope, WriterKind, WriterSpec, id_str, parse_id,
};

use super::door::{self, Judge, Names};
use super::edit::{Agent, ids_of, version_of};
use super::journals::{files_in, is_of};
use super::{Places, Service};
use crate::host::Host;
use stofn::caller::Caller;

/// The front's part of the streams: the service, once the hub has started it.
#[derive(Default)]
pub struct Hub {
    service: OnceLock<Arc<Service>>,
}

impl Hub {
    /// [`Hub::start_at`] with the store and the other files in `dir`: a test's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn start(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        bus: straumr::Bus,
        disks: &urdr::disk::Disks,
        tree: &saman::tree::Tree,
    ) -> villa::Result<Arc<Service>> {
        self.start_at(b, Places::one(dir), bus, disks, tree)
    }

    /// The service with the store and the other files where PLACES has them; starts it once, as an owner of TREE: its stop
    /// ends the watch's thread, then the store's thread (after the jobs it has queued).
    pub fn start_at(
        &self,
        b: &saman::Blocking,
        places: Places,
        bus: straumr::Bus,
        disks: &urdr::disk::Disks,
        tree: &saman::tree::Tree,
    ) -> villa::Result<Arc<Service>> {
        if let Some(s) = self.service.get() {
            return Ok(s.clone());
        }
        let s = Arc::new(Service::open_at(b, places, bus, disks)?);
        let held = s.clone();
        tree.blocking(
            saman::tree::Spec::new("streams", saman::tree::Kind::Store),
            move |b| held.stop(b),
        );
        Ok(self.service.get_or_init(|| s).clone())
    }

    pub fn get(&self) -> Option<&Arc<Service>> {
        self.service.get()
    }
}

fn hex(w: WriterId) -> String {
    w.0.iter().map(|b| format!("{b:02x}")).collect()
}

fn event_hex(ev: &Event) -> String {
    let mut bytes = Vec::new();
    skra::encode(&Record::Event(ev.clone()), &mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn view(st: &Store, s: StreamId) -> villa::Result<StreamView> {
    let row = st.stream(s)?;
    let (state, into, why) = match row.state {
        StreamState::Open { .. } => ("open", None, None),
        StreamState::Merged { into, .. } => ("merged", Some(into.0), None),
        StreamState::Closed { why } => ("closed", None, Some(why.word().to_owned())),
    };
    Ok(StreamView {
        id: s.0,
        state: state.into(),
        into,
        why,
        task: row.task.map(|t| t.0),
        parent: row.parent.map(|p| p.0),
        branch: row.branch,
    })
}

/// `run` for the command with request key `(actor, req)`, or, when the store did it before, `again` with what it did. The key
/// that a refused command left armed is dropped.
fn keyed<R>(
    st: &mut Store,
    actor: &str,
    req: &str,
    run: impl FnOnce(&mut Store) -> villa::Result<R>,
    again: impl FnOnce(&mut Store, Kept) -> villa::Result<R>,
) -> villa::Result<R> {
    if let Some(kept) = st.request(actor, req)? {
        return again(st, kept);
    }
    let r = run(st);
    st.disarm();
    r
}

impl Service {
    /// A fork of stream `parent` for `task`; a repeat of `(actor, req)` gives the first fork.
    pub async fn fork(&self, actor: &str, p: ForkParams) -> villa::Result<StreamView> {
        let actor = actor.to_owned();
        self.call(move |b, st| {
            keyed(
                st,
                &actor,
                p.req.as_str(),
                |st| {
                    let parent = StreamId(p.from);
                    st.stream(parent)?;
                    let id = st.fork(b, parent, TaskId(p.task))?;
                    view(st, id)
                },
                |st, k| view(st, k.stream),
            )
        })
        .await?
    }

    pub async fn merge(&self, actor: &str, p: MergeParams) -> villa::Result<Merged> {
        let actor = actor.to_owned();
        self.call(move |b, st| {
            keyed(
                st,
                &actor,
                p.req.as_str(),
                |st| {
                    let (into, from) = (StreamId(p.into), StreamId(p.from));
                    st.stream(into)?;
                    st.stream(from)?;
                    let report = st.merge(b, into, from)?;
                    Ok(Merged {
                        into: view(st, into)?,
                        conflicts: report.conflicts.iter().map(id_str).collect(),
                    })
                },
                |st, k| {
                    Ok(Merged {
                        into: view(st, k.stream)?,
                        conflicts: Vec::new(),
                    })
                },
            )
        })
        .await?
    }

    /// The streams of the project's branch: its trunk and the forks of the trunk.
    pub async fn list(&self, p: ListParams) -> villa::Result<Listed> {
        let branch = self.opened_branch(Path::new(&p.root));
        let branch = match branch {
            Some(name) => self
                .repo_branch_at(Path::new(&p.root))
                .await
                .filter(|k| k.name == name),
            None => None,
        };
        let Some(branch) = branch else {
            return Ok(Listed {
                next: None,
                remaining: None,
                streams: Vec::new(),
            });
        };
        self.call(move |_b, st| -> villa::Result<Listed> {
            let all = st.streams()?;
            let Some(trunk) = all
                .iter()
                .find(|s| {
                    s.branch.as_deref() == Some(branch.name.as_str())
                        && s.repo.as_ref() == Some(&branch.repo)
                })
                .map(|s| s.id)
            else {
                return Ok(Listed {
                    next: None,
                    remaining: None,
                    streams: Vec::new(),
                });
            };
            let mut streams = Vec::new();
            for s in all
                .iter()
                .filter(|s| s.id == trunk || s.parent == Some(trunk))
            {
                streams.push(view(st, s.id)?);
            }
            Ok(Listed {
                streams,
                next: None,
                remaining: None,
            })
        })
        .await?
    }

    /// The status of a stream; when NAMED, with the names of its documents for the deny list, read at the same moment.
    pub(super) async fn status(
        &self,
        p: StreamRef,
        named: bool,
    ) -> villa::Result<(Status, Option<Names>)> {
        let (journals, secrets) = (self.journals(), self.secrets.clone());
        self.call(move |b, st| {
            let s = StreamId(p.stream);
            let names = named
                .then(|| Names::read(b, st, s, &journals, Judge::All(&secrets)))
                .transpose()?;
            let stream = view(st, s)?;
            let version = st.version()?;
            let mut writers = BTreeSet::new();
            for ev in st.events(b, s, None, &Version::default())? {
                writers.insert(hex(ev.id.writer));
            }
            let conflicts = st
                .conflicts(b, s)?
                .into_iter()
                .map(|c| ConflictRow {
                    id: id_str(&c.id),
                    doc: c.doc.0,
                    first_line: c.lines.start,
                    end_line: c.lines.end,
                    writers: c.writers.iter().map(|w| hex(*w)).collect(),
                    texts: c.texts.to_vec(),
                })
                .collect();
            let coarse = st
                .coarse_modes(b, s)?
                .into_iter()
                .map(|(doc, why)| {
                    let (why, limit) = match why {
                        CoarseWhy::AboveSetting { setting } => ("above-setting", setting),
                        CoarseWhy::AboveBudget { allowed } => ("above-budget", allowed),
                    };
                    CoarseRow {
                        doc: doc.0,
                        why: why.into(),
                        limit,
                    }
                })
                .collect();
            let takes = st
                .takes(b, s)?
                .into_iter()
                .map(|t| runstav::methods::streams::TakeView {
                    index: t.index as u64,
                    count: t.count as u64,
                    session: t.cause.session,
                    turn: t.cause.turn,
                    step: t.cause.step,
                    decision: t.cause.decision,
                    task: t.cause.task,
                })
                .collect();
            let status = Status {
                stream,
                version,
                writers: writers.into_iter().collect(),
                conflicts,
                coarse,
                takes,
                kept_out: None,
                next: None,
                remaining: None,
            };
            Ok((status, names))
        })
        .await?
    }

    /// The events after a version, and the stream's version; when NAMED, with the names of the stream's documents for the
    /// deny list, read at the same moment.
    async fn events(
        &self,
        p: EventsParams,
        named: bool,
    ) -> villa::Result<(Vec<Event>, Vec<String>, Option<Names>)> {
        let (from, journals) = (version_of(&p.from)?, self.journals());
        let secrets = self.secrets.clone();
        self.call(move |b, st| {
            let s = StreamId(p.stream);
            st.stream(s)?;
            let names = named
                .then(|| Names::read(b, st, s, &journals, Judge::All(&secrets)))
                .transpose()?;
            let events = st.events(b, s, p.doc.map(DocId), &from)?;
            Ok((events, ids_of(&st.stream_version(b, s)?), names))
        })
        .await?
    }

    /// The text at a path and the document there; when NAMED, with the names of the stream's documents for the deny list,
    /// read at the same moment. A file that the hub keeps no text of is read from the disk, where the reader may.
    pub(super) async fn text(
        &self,
        p: TextParams,
        named: bool,
    ) -> villa::Result<(Text, Option<DocId>, Option<Names>)> {
        let journals = self.journals();
        let path = PathBuf::from(&p.path);
        let at = path.clone();
        let (mut answer, doc, names, on_disk) = self
            .call(move |b, st| -> villa::Result<_> {
                let s = StreamId(p.stream);
                let info = st.stream(s)?;
                let names = named
                    .then(|| Names::read(b, st, s, &journals, Judge::At(&at)))
                    .transpose()?;
                let doc = st.paths(b, s)?.get(&at).copied();
                // a fork's text is not the text of the checkout: only a trunk has its file on the disk
                let on_disk = match (info.repo, info.branch) {
                    (Some(repo), Some(name))
                        if info.parent.is_none() && st.kept_out_of_history(b, s, &at)? =>
                    {
                        Some(spor::RepoBranch { repo, name })
                    }
                    _ => None,
                };
                let text = match on_disk {
                    Some(_) => None,
                    None => st
                        .text(b, s, &at)?
                        .map(|b| String::from_utf8_lossy(&b).into_owned()),
                };
                let answer = Text {
                    bytes: text.as_ref().map(|t| t.len() as u64),
                    text,
                    version: ids_of(&st.stream_version(b, s)?),
                    next_byte: None,
                };
                Ok((answer, doc, names, on_disk))
            })
            .await??;
        if let Some(branch) = on_disk {
            let text = self.disk_text(branch, path).await?;
            // NAMED: the reader is an agent, and the store has no events of this file for the door to judge
            let secret = |t: &str| stig::secret::content(t.as_bytes());
            if named && text.as_deref().is_some_and(secret) {
                return Err(villa::Error::refused(door::SECRET));
            }
            answer.bytes = text.as_ref().map(|t| t.len() as u64);
            answer.text = text;
        }
        Ok((answer, doc, names))
    }

    /// The file at REL (from the top of the checkout) of the checkout of BRANCH as it is on the disk now; none when it is
    /// gone. A denied or secret file is read by nobody, under this name or under the one that its links lead to, and the
    /// store gets no copy of the text.
    async fn disk_text(
        &self,
        branch: spor::RepoBranch,
        rel: PathBuf,
    ) -> villa::Result<Option<String>> {
        let roots = self.opened_on(&branch.name);
        let hooks = self.hooks();
        crate::clock::blocking(move |b| {
            let refused = || spor::no_history(&rel.display().to_string());
            let root = roots
                .iter()
                .find(|root| super::sessions::repo_branch(b, root, &branch.name) == branch)
                .ok_or_else(refused)?;
            let file = bru::Top::of(b, root).join(&rel);
            let true_path = match eitri::fs::canonicalize(b, &file) {
                Ok(at) => at,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(refused()),
            };
            // asked anew: the lists can have changed since the hub kept the text out
            let words = (hooks.private)(vec![file, true_path.clone()])?;
            let may = |w: &Privacy| matches!(w, Privacy::Normal | Privacy::Ignored);
            if words.len() != 2 || !words.iter().all(may) {
                return Err(refused());
            }
            // no link is followed in any part of the path: the bytes are of the file that was asked about
            let bytes = eitri::fs::read_capped(b, &true_path, 64 << 20).map_err(|_| refused())?;
            Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
        })
        .await?
    }
    /// The document at PATH of the stream, and the names of the stream's documents for the deny list.
    async fn names_at(&self, stream: u64, path: String) -> villa::Result<(Option<DocId>, Names)> {
        let journals = self.journals();
        self.call(move |b, st| {
            let s = StreamId(stream);
            let names = Names::read(b, st, s, &journals, Judge::At(Path::new(&path)))?;
            let doc = st.paths(b, s)?.get(Path::new(&path)).copied();
            Ok((doc, names))
        })
        .await?
    }

    pub async fn undo(&self, actor: &str, p: UndoParams) -> villa::Result<Undone> {
        let actor = actor.to_owned();
        self.call(move |b, st| {
            keyed(
                st,
                &actor,
                p.req.as_str(),
                |st| {
                    let s = StreamId(p.stream);
                    st.stream(s)?;
                    // the user's own, or an agent's, which has a writer for each folder that it wrote in
                    let user = actor == "user";
                    let writers = if user {
                        Vec::new()
                    } else {
                        writers_of_actor(b, st, s, &actor)?
                    };
                    let scope = match &p.scope.group {
                        Some(ids) => UndoScope::Group(
                            ids.iter()
                                .map(|i| {
                                    parse_id(i).ok_or_else(|| {
                                        villa::Error::invalid(format!("{i:?} is not an event id"))
                                    })
                                })
                                .collect::<villa::Result<_>>()?,
                        ),
                        None => UndoScope::Last,
                    };
                    let mut events = 0;
                    if user {
                        let (of, by) = writers_of_user(st)?;
                        events = st.undo_by(b, s, &of, by, scope.clone())?.len();
                    }
                    for w in writers {
                        events += st.undo_writer(b, s, w, scope.clone())?.len();
                        // the last change is one change
                        if events > 0 && matches!(scope, UndoScope::Last) {
                            break;
                        }
                    }
                    Ok(Undone {
                        events: u32::try_from(events).unwrap_or(u32::MAX),
                    })
                },
                |_, _| Ok(Undone { events: 0 }),
            )
        })
        .await?
    }

    pub async fn resolve(&self, actor: &str, p: ResolveParams) -> villa::Result<Resolved> {
        let actor = actor.to_owned();
        self.call(move |b, st| {
            let by_actor = actor.clone();
            keyed(
                st,
                &actor,
                p.req.as_str(),
                |st| {
                    let s = StreamId(p.stream);
                    st.stream(s)?;
                    let conflict = parse_id(&p.conflict).ok_or_else(|| {
                        villa::Error::invalid(format!("{:?} is not an event id", p.conflict))
                    })?;
                    let keep = p
                        .keep
                        .iter()
                        .map(|i| {
                            parse_id(i).ok_or_else(|| {
                                villa::Error::invalid(format!("{i:?} is not an event id"))
                            })
                        })
                        .collect::<villa::Result<Vec<_>>>()?;
                    let by = st.writer(WriterSpec {
                        kind: WriterKind::Person,
                        name: by_actor,
                        machine: "hub".into(),
                    })?;
                    let ev = st.resolve(b, s, conflict, keep, by)?;
                    Ok(Resolved {
                        event: id_str(&ev.id),
                    })
                },
                |_, _| {
                    Ok(Resolved {
                        event: p.conflict.clone(),
                    })
                },
            )
        })
        .await?
    }

    /// The folder of the editor's journals, and how far the journal of each document of the project at `p.root` is taken.
    pub async fn journal(&self, p: JournalParams) -> villa::Result<Journal> {
        let folder = self.journals();
        let at = folder.clone();
        let root = PathBuf::from(&p.root);
        let branch = match self.opened_branch(&root) {
            Some(_) => self.repo_branch_at(&root).await,
            None => None,
        };
        let asked = p.paths.clone();
        let (taken, docs) = self
            .call(
                move |b, st| -> villa::Result<(Vec<Taken>, Vec<JournalDoc>)> {
                    let mut out = Vec::new();
                    // a stream's paths are from the top of the checkout, not from the folder the editor opened
                    let top = bru::Top::of(b, &root);
                    for (doc, file) in files_in(b, &at)? {
                        if is_of(b, &file, top.dir())
                            && let Some(pos) = st.journal_pos(&at, doc)?
                        {
                            out.push(Taken {
                                doc: doc.0,
                                segment: pos.segment,
                                offset: pos.offset,
                            });
                        }
                    }
                    // a file the trunk has already is its document (a tool made it); any other is the editor's own id
                    let (stream, known) = match &branch {
                        Some(br) => {
                            let s = st.trunk(br)?;
                            (Some(s), st.paths(b, s)?)
                        }
                        None => (None, Default::default()),
                    };
                    let mut docs = Vec::new();
                    for path in &asked {
                        let full = root.join(path);
                        let rel = full.strip_prefix(top.dir()).unwrap_or(Path::new(path));
                        let (doc, parents) = match (stream, known.get(rel)) {
                            (Some(s), Some(d)) if !st.not_known(*d)? => {
                                let v = st.stream_version(b, s)?;
                                let at = st.doc_at(b, s, *d, &v)?;
                                (d.0, Some(at.parents.iter().map(id_str).collect()))
                            }
                            // the trunk's id of a file whose text is not known, with no parents: there is none to give
                            (_, Some(d)) => (d.0, None),
                            _ => (skra::doc_id_of(&full).0, None),
                        };
                        docs.push(JournalDoc {
                            path: path.clone(),
                            doc,
                            parents,
                        });
                    }
                    Ok((out, docs))
                },
            )
            .await??;
        Ok(Journal {
            folder: folder.display().to_string(),
            taken,
            next: None,
            remaining: None,
            docs,
        })
    }

    pub async fn setting_set(&self, actor: &str, p: SettingSetParams) -> villa::Result<SettingSet> {
        let actor = actor.to_owned();
        self.call(move |_b, st| {
            keyed(
                st,
                &actor,
                p.req.as_str(),
                |st| {
                    let s = StreamId(p.stream);
                    st.stream(s)?;
                    Ok(SettingSet {
                        version: st.set_setting(s, &p.key, &p.value.0)?,
                    })
                },
                |st, _| {
                    Ok(SettingSet {
                        version: st.version()?,
                    })
                },
            )
        })
        .await?
    }

    pub async fn settings(&self, p: StreamRef) -> villa::Result<Settings> {
        self.call(move |_b, st| -> villa::Result<Settings> {
            let s = StreamId(p.stream);
            st.stream(s)?;
            let (version, rows) = st.settings(s)?;
            Ok(Settings {
                version,
                values: rows
                    .into_iter()
                    .map(|(key, value)| SettingRow { key, value })
                    .collect(),
            })
        })
        .await?
    }
}

// ---- the front's handlers ----

/// A store's or the service's error as the wire says it.
pub(super) fn wire(e: villa::Error) -> Error {
    let code = match e.kind() {
        villa::Kind::Refused => ErrorCode::NotAllowed,
        villa::Kind::NotFound | villa::Kind::Invalid | villa::Kind::Conflict => {
            ErrorCode::InvalidParams
        }
        _ => ErrorCode::Internal,
    };
    Error::new(code, e.message().to_owned())
}

pub(super) fn invalid(path: &str, message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string()).with_path(path)
}

fn unavailable() -> Error {
    Error::new(
        ErrorCode::Internal,
        "the streams are not served: the hub has not started them",
    )
}

pub(super) fn service(f: &dyn Host) -> Result<&Arc<Service>, Error> {
    f.streams().get().ok_or_else(unavailable)
}

/// The writers whose events the user's undo takes back, and the writer of the inverse events. They are every editor's
/// writer (one for each editor run) and the hub's undo writer (also the one of an older version), whose events a group can
/// take back (a redo); the inverse is the hub's, of kind `Hub`: it writes no text that the document did not have.
fn writers_of_user(st: &mut Store) -> villa::Result<(Vec<WriterId>, WriterId)> {
    let spec = WriterSpec {
        kind: WriterKind::Hub,
        name: "user".into(),
        machine: "hub".into(),
    };
    let undo = st.writer(spec.clone())?;
    let mut of = st.writers_of(WriterKind::Person, door::EDITOR)?;
    let undos = st.writers_of(spec.kind, &spec.machine)?;
    of.extend(
        undos
            .into_iter()
            .filter(|w| st.writer_of(*w).as_ref() == Some(&spec)),
    );
    Ok((of, undo))
}

/// The writers whose events in S an agent session's undo takes back: its own, one for each folder that it wrote in, the one
/// of the newest event first. The caller names no writer: it cannot undo another's events.
fn writers_of_actor(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    actor: &str,
) -> villa::Result<Vec<WriterId>> {
    let mut seen = BTreeSet::new();
    let events = st.events(b, s, None, &Version::default())?;
    let newest_first = events.iter().rev().map(|e| e.id.writer);
    Ok(newest_first
        .filter(|w| seen.insert(*w))
        .filter(|w| {
            st.writer_of(*w).is_some_and(|spec| {
                spec.name == actor && matches!(spec.kind, WriterKind::Agent | WriterKind::Outside)
            })
        })
        .collect())
}

/// The key's actor: the agent's session, or the user.
fn actor(c: &Caller) -> String {
    c.sid.clone().unwrap_or_else(|| "user".into())
}

/// The record `stream:ID` in the graph, written by the hub (a pointer into the stream store).
async fn record(
    f: &dyn Host,
    method: &'static str,
    id: u64,
    branch: Option<String>,
    task: Option<i64>,
) -> Result<(), Error> {
    let hub = Caller {
        class: Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    f.writer()
        .write(&hub, method, move |tx| {
            norn::write::streams::put(tx, id, branch.as_deref(), task).map(drop)
        })
        .await
        .map_err(vitni::coord::fail)
}

pub async fn open(f: &dyn Host, c: &Caller, p: OpenParams) -> Result<Opened, Error> {
    let svc = service(f)?;
    let root = PathBuf::from(&p.root);
    if !root.is_absolute() {
        return Err(invalid("root", "the project's folder is an absolute path"));
    }
    let (trunk, cursor) = svc.open_project(&root, &p.branch).await.map_err(wire)?;
    let (late, of) = (svc.clone(), root.clone());
    saman::spawn("end-cut-writes", async move {
        if let Err(e) = late.end_cut_writes(&of, trunk).await {
            tracing::warn!("the unfinished writes of a project were not told: {e}");
        }
    })
    .detach("the open does not wait for a search of the project's folders");
    let following = svc.clone();
    crate::clock::blocking(move |b| following.follow(b))
        .await
        .and_then(|r| r)
        .map_err(wire)?;
    // the hub follows the project an editor opens, as it does a folder a session starts in, until the editor's connection
    // ends
    let editor = stjorn::host::HeldBy::Conn(c.conn_id);
    super::tap::watch_folder(f, &root, editor).await;
    record(f, "streams/open", trunk.0, Some(p.branch), None).await?;
    Ok(Opened {
        trunk: trunk.0,
        current: trunk.0,
        cursor,
    })
}

pub async fn fork(f: &dyn Host, c: &Caller, p: ForkParams) -> Result<StreamView, Error> {
    let svc = service(f)?;
    let n = i64::try_from(p.task).map_err(|_| invalid("task", "not a task"))?;
    let is_task = f
        .writer()
        .db
        .read(move |conn| Ok(urdr::graph::entity::by_n(conn, n)?.is_some_and(|e| e.kind == "task")))
        .await
        .map_err(vitni::coord::fail)?;
    if !is_task {
        return Err(invalid("task", format!("there is no task {}", p.task)));
    }
    let made = svc.fork(&actor(c), p).await.map_err(wire)?;
    record(f, "streams/fork", made.id, None, Some(n)).await?;
    Ok(made)
}

pub async fn merge(f: &dyn Host, c: &Caller, p: MergeParams) -> Result<Merged, Error> {
    service(f)?.merge(&actor(c), p).await.map_err(wire)
}

pub async fn list(f: &dyn Host, _c: &Caller, p: ListParams) -> Result<Listed, Error> {
    let scope = format!("streams/list|{}", p.root);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        STREAMS_DEFAULT_LIMIT,
        STREAMS_MAX_LIMIT,
        &scope,
    )?;
    let mut all = service(f)?.list(p).await.map_err(wire)?;
    // a stream is named by its number, which never changes
    let (streams, info) = page_vec(std::mem::take(&mut all.streams), &page, &scope, |s| s.id)?;
    all.streams = streams;
    all.next = info.next;
    all.remaining = info.remaining;
    Ok(all)
}

pub async fn status(f: &dyn Host, c: &Caller, p: StatusParams) -> Result<Status, Error> {
    let svc = service(f)?;
    let (mut s, names) = svc
        .status(StreamRef { stream: p.stream }, door::asks(c))
        .await
        .map_err(wire)?;
    // a conflict holds the texts of both sides
    let mut scope = format!("streams/status|{}", p.stream);
    if let Some(names) = &names {
        let kept = door::judge(f, svc, c, names, None).await?;
        let all = s.conflicts.len() + s.coarse.len();
        s.conflicts.retain(|r| kept.refuse(DocId(r.doc)).is_ok());
        s.coarse.retain(|r| kept.refuse(DocId(r.doc)).is_ok());
        s.kept_out = count(all - s.conflicts.len() - s.coarse.len());
        scope.push_str(&kept.scope());
    }
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        STREAMS_DEFAULT_LIMIT,
        STREAMS_MAX_LIMIT,
        &scope,
    )?;
    let mut pager = Multi::new(&page, 4)?;
    // each list is named by its place in its own order
    s.writers = pager.take_indexed("writers", std::mem::take(&mut s.writers))?;
    s.conflicts = pager.take_indexed("conflicts", std::mem::take(&mut s.conflicts))?;
    s.coarse = pager.take_indexed("coarse", std::mem::take(&mut s.coarse))?;
    s.takes = pager.take_indexed("takes", std::mem::take(&mut s.takes))?;
    let info = pager.finish(&scope);
    s.next = info.next;
    s.remaining = info.remaining;
    Ok(s)
}

/// N as the wire's count of what the deny list keeps from an agent: missing for none.
fn count(n: usize) -> Option<u64> {
    (n > 0).then_some(n as u64)
}

pub async fn events(f: &dyn Host, c: &Caller, p: EventsParams) -> Result<Events, Error> {
    let svc = service(f)?;
    let mut scope = format!("streams/events|{}|{:?}|{:?}", p.stream, p.doc, p.from);
    let (mut events, version, names) = svc.events(p.clone(), door::asks(c)).await.map_err(wire)?;
    let mut kept_out = None;
    if let Some(names) = &names {
        let kept = door::judge(f, svc, c, names, None).await?;
        if let Some(doc) = p.doc {
            kept.refuse(DocId(doc))?;
        }
        let all = events.len();
        events.retain(|ev| !kept.any(&names.of(&ev.id)));
        kept_out = count(all - events.len());
        scope.push_str(&kept.scope());
    }
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        STREAMS_DEFAULT_LIMIT,
        STREAMS_MAX_LIMIT,
        &scope,
    )?;
    // the events after a version come in the store's order, which only grows at its end: an event is named by its place
    let hexes = events.iter().map(event_hex).collect();
    let (events, info) = page_offset(hexes, &page, &scope)?;
    Ok(Events {
        events,
        version,
        kept_out,
        next: info.next,
        remaining: info.remaining,
    })
}

pub async fn text(f: &dyn Host, c: &Caller, p: TextParams) -> Result<Text, Error> {
    let from = p.from_byte.unwrap_or(0);
    let max = p
        .max_bytes
        .map_or(TEXT_DEFAULT_BYTES as usize, |m| m as usize)
        .clamp(1, REPLY_BUDGET);
    let svc = service(f)?;
    let (stream, path) = (p.stream, p.path.clone());
    let got = svc.text(p, door::asks(c)).await;
    if got.is_err() && door::asks(c) {
        // the deny list speaks before the reason why there is no text: that one is the user's, who can save the file
        let (doc, names) = svc.names_at(stream, path.clone()).await.map_err(wire)?;
        let kept = door::judge(f, svc, c, &names, Some(&path)).await?;
        kept.refuse_path(doc)?;
    }
    let (mut t, doc, names) = got.map_err(wire)?;
    if let Some(names) = &names {
        let kept = door::judge(f, svc, c, names, Some(&path)).await?;
        kept.refuse_path(doc)?;
    }
    if let Some(whole) = t.text.take() {
        // a read starts and ends at a character
        let mut start = usize::try_from(from).unwrap_or(usize::MAX).min(whole.len());
        while !whole.is_char_boundary(start) {
            start += 1;
        }
        let mut end = (start + max).min(whole.len());
        while !whole.is_char_boundary(end) {
            end -= 1;
        }
        // one character is always taken, so a read of a few bytes still moves on
        if end == start && start < whole.len() {
            end = start + whole[start..].chars().next().map_or(0, char::len_utf8);
        }
        t.next_byte = (end < whole.len()).then_some(end as u64);
        t.text = Some(whole[start..end].to_owned());
    }
    Ok(t)
}

pub async fn undo(f: &dyn Host, c: &Caller, p: UndoParams) -> Result<Undone, Error> {
    service(f)?.undo(&actor(c), p).await.map_err(wire)
}

pub async fn resolve(f: &dyn Host, c: &Caller, p: ResolveParams) -> Result<Resolved, Error> {
    service(f)?.resolve(&actor(c), p).await.map_err(wire)
}

pub async fn journal(f: &dyn Host, _c: &Caller, p: JournalParams) -> Result<Journal, Error> {
    let scope = format!("streams/journal|{}|{:?}", p.root, p.paths);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        STREAMS_DEFAULT_LIMIT,
        STREAMS_MAX_LIMIT,
        &scope,
    )?;
    if p.paths.len() > JOURNAL_PATHS_MAX {
        return Err(Error::new(
            ErrorCode::InvalidParams,
            format!("at most {JOURNAL_PATHS_MAX} paths"),
        )
        .with_path("paths"));
    }
    let mut j = service(f)?.journal(p).await.map_err(wire)?;
    // the documents with a journal are in the store's order: one is named by its place
    let (taken, info) = page_offset(std::mem::take(&mut j.taken), &page, &scope)?;
    j.taken = taken;
    j.next = info.next;
    j.remaining = info.remaining;
    Ok(j)
}

pub async fn setting_set(
    f: &dyn Host,
    c: &Caller,
    p: SettingSetParams,
) -> Result<SettingSet, Error> {
    service(f)?.setting_set(&actor(c), p).await.map_err(wire)
}

pub async fn settings(f: &dyn Host, _c: &Caller, p: StreamRef) -> Result<Settings, Error> {
    service(f)?.settings(p).await.map_err(wire)
}

pub async fn edit(f: &dyn Host, c: &Caller, p: EditParams) -> Result<Edited, Error> {
    let Some(sid) = c.sid.clone() else {
        return Err(Error::new(
            ErrorCode::NotAllowed,
            "an edit tool is an agent session's: the user edits through the editor",
        ));
    };
    let svc = service(f)?;
    let (doc, names) = svc.names_at(p.stream, p.path.clone()).await.map_err(wire)?;
    let kept = door::judge(f, svc, c, &names, Some(&p.path)).await?;
    kept.refuse_path(doc)?;
    let root = door::checkout_of(f, &sid).await;
    svc.edit_as(&Agent { sid, root }, p).await.map_err(wire)
}
