//! The store of streams: one `streams.db` (the index, seals, causes, writers, effects) and one folder of segment files for
//! each stream. Every state change goes through [`crate::transition`], in one SQL transaction; after the commit the store
//! publishes one change on the bus.
//!
//! A stream's *logical list* is what reads see: for a fork, the parent's events in the causal past of the fork's base
//! (the *prefix*, never copied to disk), then the fork's own events; a stream that was compacted has its snapshot, then its
//! own events. Reads take `&mut self` because a stream's log and engines load when first asked for.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hulda::Secret;
use skra::{
    BadWhy, DocId, Event, EventId, JournalPos, Op, Record, Segment, Snapshot, StreamId, TaskId,
    Version, WriterId,
};
use straumr::{Bus, StoreId};
use urdr::{Mode, StoreSpec};

use crate::anchor_rows::OnDisk;
use crate::coarse::{COARSE_ABOVE_DEFAULT, MergeBudget};
use crate::engine::DocEngine;
use crate::log::{Log, Written, dir_bytes};
use crate::seal::Signer;
use crate::stream_state::{
    Effect, STORE, StreamEvent, TakeWrite, id_str, query_ids, read_base, read_stream, transition,
};
use crate::types::RepoBranch;
use crate::types::{
    Cause, CloseWhy, EDITOR_MACHINE, Stream, StreamState, TakeFrom, Taken, WorktreeState,
    WriterKind, WriterSpec, WtEvent,
};
use crate::{db, writers};

/// Events in a segment before the log rolls to the next.
const SEGMENT_EVENTS: u32 = 65_536;

/// What the store of this process held in memory of its streams at the end of its last job.
static HELD: AtomicU64 = AtomicU64::new(0);

/// The bytes of the events and engines of the streams that the store holds in memory (the memory's owner
/// `edit streams`).
#[must_use]
pub fn held_bytes() -> u64 {
    HELD.load(Ordering::Relaxed)
}

/// An effect row of the outbox, as a reader sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectRow {
    pub kind: String,
    pub payload: String,
}

/// Events split by whether the stream can take them now ([`Store::split_ready`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Split {
    /// The events whose parents the stream has (or an earlier ready event makes).
    pub ready: Vec<Event>,
    /// The events that wait, each with its first missing parent.
    pub held: Vec<(Event, EventId)>,
}

/// A batch written to its segment and not yet committed.
pub struct Staged {
    pub(crate) s: StreamId,
    pub(crate) evs: Vec<Arc<Event>>,
    pub(crate) written: Option<Written>,
    pub(crate) tw: TakeWrite,
    pub(crate) duplicates: u32,
}

/// What a stream's reads start from: a fork's prefix of its parent's events, and the snapshot they sit on.
pub(crate) struct Prefix {
    pub snapshot: Option<Snapshot>,
    pub events: Vec<Arc<Event>>,
    pub ids: HashSet<EventId>,
}

/// The documents' paths, kept up to date from the stream's path events (one more event of the list at a time).
pub(crate) struct PathIndex {
    pub consumed: usize,
    pub paths: BTreeMap<PathBuf, DocId>,
    pub bytes: HashMap<DocId, bool>,
}

impl PathIndex {
    /// The index at a snapshot (or at the start of time).
    pub(crate) fn new(snap: Option<&Snapshot>) -> PathIndex {
        let mut idx = PathIndex {
            consumed: 0,
            paths: BTreeMap::new(),
            bytes: HashMap::new(),
        };
        for (doc, path, bytes, _) in snap.iter().flat_map(|s| s.docs.iter()) {
            idx.paths.insert(path.clone(), *doc);
            idx.bytes.insert(*doc, *bytes);
        }
        idx
    }

    /// Takes one more event of the list.
    pub(crate) fn apply(&mut self, ev: &Event) {
        match &ev.op {
            Op::Create { doc, path, bytes } => {
                self.paths.insert(path.clone(), *doc);
                self.bytes.insert(*doc, *bytes);
            }
            Op::Rename { from, to } => {
                if let Some(d) = self.paths.remove(from) {
                    self.paths.insert(to.clone(), d);
                }
            }
            Op::Remove { doc } => self.paths.retain(|_, d| d != doc),
            _ => {}
        }
        self.consumed += 1;
    }
}

/// Where a test makes the store stop as a crash would, with the disk left as it is at that point (see
/// [`Store::inject_crash`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crash {
    /// A compaction or redaction has written its new segment files under temporary names; nothing is committed.
    AfterNewFiles,
    /// The transaction of a compaction or redaction is committed; no file has been renamed or removed yet.
    AfterCommit,
    /// The first rename of the new files is done; the rest and the removal of the old files are not.
    MidApply,
    /// A write has put its first event in the active segment and has not synced or committed.
    InWrite,
    /// The intake has committed the disk writer's events and not the editor's ([`Store::crash_point`]).
    AfterDiskTake,
    /// The intake has committed the editor's events of a part of a journal ([`Store::crash_point`]).
    AfterEditorTake,
    /// The intake has committed the row of a `Base`, and no event that stands on it ([`Store::crash_point`]).
    AfterBase,
}

/// The store of streams.
pub struct Store {
    pub(crate) root: PathBuf,
    /// The file and its upkeep, from urdr: the writing connection that it lends (`owned.conn()`), the sync thread that
    /// checkpoints the WAL (this store never does inside a commit), the read lane and the pressure ([`Store::run_job`]).
    /// The store is the file's only writer.
    pub(crate) owned: urdr::Owned,
    pub(crate) bus: Bus,
    pub(crate) signer: Signer,
    pub(crate) instance: String,
    /// Whom this hub's writers act for.
    acts: writers::ActsFor,
    pub(crate) hub: WriterId,
    pub(crate) seg_max: u32,
    pub(crate) logs: HashMap<StreamId, Log>,
    pub(crate) prefixes: HashMap<StreamId, Arc<Prefix>>,
    pub(crate) engines: HashMap<(StreamId, DocId), DocEngine>,
    pub(crate) pathidx: HashMap<StreamId, PathIndex>,
    /// The hash of the bytes that the hub put in a worktree at a file that a walk leaves out. In memory only: a hash on
    /// the disk would be a lasting mark of a private file.
    pub(crate) kept: HashMap<(StreamId, std::path::PathBuf), [u8; 32]>,
    pub(crate) settings: Option<Arc<skipan::SettingsSnapshot>>,
    pub(crate) budget: MergeBudget,
    /// The `(actor, req)` of the command that [`Store::request`] found new: the next change is done under it.
    pub(crate) armed: Option<(String, String)>,
    /// A crash a test asked for ([`Store::inject_crash`]): it happens once, at its point.
    crash: Option<Crash>,
    /// The notices [`Store::tell_once`] has put since the store opened.
    told: HashSet<String>,
    /// The streams whose row the last job could not read: the log has each once, until its row reads again.
    unread: HashSet<StreamId>,
}

/// The document an op is about, for the ops that name one.
pub fn doc_of(op: &Op) -> Option<DocId> {
    match op {
        Op::Insert { doc, .. }
        | Op::Delete { doc, .. }
        | Op::Create { doc, .. }
        | Op::Remove { doc }
        | Op::Conflict { doc, .. } => Some(*doc),
        _ => None,
    }
}

/// The writers of `evs`.
fn writers_in(evs: &[Event]) -> BTreeSet<WriterId> {
    evs.iter().map(|e| e.id.writer).collect()
}

/// The numbers that compactions folded away, for each writer: `(first, last, exact)`, both ends included. A range that is
/// not exact is a floor of a store from before schema step 6, which may cover numbers that were never in the stream.
#[derive(Debug, Default)]
pub(crate) struct Folded(HashMap<WriterId, Vec<(u64, u64, bool)>>);

impl Folded {
    fn covering(&self, id: &EventId) -> impl Iterator<Item = bool> + '_ {
        let seq = id.seq;
        self.0
            .get(&id.writer)
            .into_iter()
            .flatten()
            .filter(move |(first, last, _)| *first <= seq && seq <= *last)
            .map(|(_, _, exact)| *exact)
    }

    /// Each folded event's id.
    pub(crate) fn ids(&self) -> impl Iterator<Item = EventId> + '_ {
        self.0.iter().flat_map(|(w, runs)| {
            runs.iter().flat_map(|(first, last, _)| {
                (*first..=*last).map(|seq| EventId { writer: *w, seq })
            })
        })
    }

    /// Whether the event of `id` was folded away, as far as the ranges know.
    pub(crate) fn holds(&self, id: &EventId) -> bool {
        self.covering(id).next().is_some()
    }

    /// Whether only an old floor says that `id` was held.
    pub(crate) fn unsure(&self, id: &EventId) -> bool {
        self.holds(id) && !self.covering(id).any(|exact| exact)
    }
}

/// Whether STORED and SENT, which have one id, are one event: equal, or STORED is SENT with some or all of its text
/// removed (a journal still holds the text that the store removed).
pub(crate) fn same_event(stored: &Event, sent: &Event) -> bool {
    if stored == sent {
        return true;
    }
    let redacted = |held: &str, text: &str| {
        held.chars().count() == text.chars().count()
            && held
                .chars()
                .zip(text.chars())
                .all(|(h, t)| h == t || h == skra::REDACTED)
    };
    let op = match (&stored.op, &sent.op) {
        (
            Op::Insert { doc, pos, text },
            Op::Insert {
                doc: d,
                pos: p,
                text: t,
            },
        ) => doc == d && pos == p && redacted(text, t),
        (
            Op::Delete {
                doc,
                pos,
                len,
                text,
            },
            Op::Delete {
                doc: d,
                pos: p,
                len: l,
                text: t,
            },
        ) => doc == d && pos == p && len == l && redacted(text, t),
        _ => false,
    };
    op && stored.parents == sent.parents
        && stored.task == sent.task
        && stored.time_ms == sent.time_ms
}

pub(crate) fn writer_hex(w: WriterId) -> String {
    w.0.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the op is one the text engines take.
pub(crate) fn is_text(op: &Op) -> bool {
    matches!(op, Op::Insert { .. } | Op::Delete { .. })
}

/// Whether the op is part of a stream's version (annotations are not).
fn is_structural(op: &Op) -> bool {
    !matches!(
        op,
        Op::Conflict { .. } | Op::Resolve { .. } | Op::Redact { .. }
    )
}

/// Which events of `all` are in the causal past of the version `v` (the events of `v` included). A text event of a document
/// has the document's `Create` in its past: the document exists for whoever saw one of its edits.
pub(crate) fn past_of(all: &[Arc<Event>], v: &Version) -> Vec<bool> {
    let mut past = vec![false; all.len()];
    if v.0.is_empty() {
        return past;
    }
    let index: HashMap<EventId, usize> = all.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
    let creates: HashMap<DocId, usize> = all
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e.op {
            Op::Create { doc, .. } => Some((doc, i)),
            _ => None,
        })
        .collect();
    let mut stack: Vec<usize> = v.0.iter().filter_map(|a| index.get(a).copied()).collect();
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut past[i], true) {
            continue;
        }
        stack.extend(
            all[i]
                .parents
                .0
                .iter()
                .filter_map(|p| index.get(p).copied()),
        );
        if is_text(&all[i].op)
            && let Some(doc) = doc_of(&all[i].op)
            && let Some(c) = creates.get(&doc)
        {
            stack.push(*c);
        }
    }
    past
}

fn hub_spec() -> WriterSpec {
    WriterSpec {
        kind: WriterKind::Hub,
        name: "hub".into(),
        machine: "hub".into(),
    }
}

/// The maximal events of `evs` (those no other of them names as a parent), sorted.
pub(crate) fn maximal<'a>(evs: impl IntoIterator<Item = &'a Event>) -> Version {
    let mut ids: BTreeSet<EventId> = BTreeSet::new();
    let mut parents: HashSet<EventId> = HashSet::new();
    for e in evs {
        if !is_structural(&e.op) {
            continue;
        }
        ids.insert(e.id);
        parents.extend(e.parents.0.iter().copied());
    }
    Version(ids.into_iter().filter(|i| !parents.contains(i)).collect())
}

fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Store {
    /// Makes the next compaction, redaction or write stop at `at`, as a crash would: the call returns an error and the
    /// disk is left as it is at that point, and the store is then dropped and opened again. It works once. `None` clears it.
    /// For tests of the crash model (spec 4.7.1).
    pub fn inject_crash(&mut self, at: Option<Crash>) {
        self.crash = at;
    }

    /// Whether the crash asked for is `at`: it then is spent.
    pub(crate) fn crash_at(&mut self, at: Crash) -> bool {
        if self.crash == Some(at) {
            self.crash = None;
            true
        } else {
            false
        }
    }

    /// The error a crash that a test asked for returns at `at`.
    pub(crate) fn crashed(at: Crash) -> villa::Error {
        villa::Error::io(format!("injected crash at {at:?}"))
    }

    /// Opens the store in `root` (made when missing): `streams.db` and a folder of segments for each stream, and no other
    /// file of the hub. A restart cuts what no commit holds, and ends the at-most-once
    /// effects that were never acknowledged.
    pub fn open(
        b: &saman::Blocking,
        root: &Path,
        key: Secret<[u8; 32]>,
        bus: Bus,
    ) -> villa::Result<Store> {
        Store::open_on(b, root, key, bus, &urdr::disk::Disks::default())
    }

    /// [`Store::open`] of a store that must be there: a missing or empty `streams.db` is refused, and nothing is made
    /// ([`StoreSpec::must_exist`]).
    pub fn open_existing(
        b: &saman::Blocking,
        root: &Path,
        key: Secret<[u8; 32]>,
        bus: Bus,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Store> {
        Store::open_as(b, root, key, bus, disks, true)
    }

    /// [`Store::open`] with the file on DISKS (the hub's): the file's pressure is the disk's one state.
    pub fn open_on(
        b: &saman::Blocking,
        root: &Path,
        key: Secret<[u8; 32]>,
        bus: Bus,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<Store> {
        eitri::fs::create_dir_all(b, root)?;
        Store::open_as(b, root, key, bus, disks, false)
    }

    fn open_as(
        b: &saman::Blocking,
        root: &Path,
        key: Secret<[u8; 32]>,
        bus: Bus,
        disks: &urdr::disk::Disks,
        must_exist: bool,
    ) -> villa::Result<Store> {
        let owned = urdr::open_owned(
            b,
            StoreSpec {
                path: root.join("streams.db"),
                mode: Mode::ReadWrite { file_mode: 0o600 },
                must_exist,
                schema: Some(&crate::SCHEMA_CHAIN),
            },
            disks,
        )
        .map_err(db)?;
        let signer = Signer::new(key.expose())?;
        let acts = writers::ActsFor::of_key(signer.public());
        let hub = writers::register(owned.conn(), &acts, &hub_spec())?;
        let instance = urdr::version::instance(owned.conn()).map_err(db)?;
        let before = urdr::version::current(owned.conn(), STORE).map_err(db)?;
        bus.register(StoreId::from(STORE), &instance, before);
        let mut st = Store {
            root: root.to_path_buf(),
            owned,
            bus,
            signer,
            instance,
            acts,
            hub,
            seg_max: SEGMENT_EVENTS,
            logs: HashMap::new(),
            prefixes: HashMap::new(),
            engines: HashMap::new(),
            pathidx: HashMap::new(),
            kept: HashMap::new(),
            settings: None,
            budget: MergeBudget::default(),
            armed: None,
            crash: None,
            told: HashSet::new(),
            unread: HashSet::new(),
        };
        st.restart()?;
        Ok(st)
    }

    /// Runs one job of the store's owner: F, then the file's upkeep. The commits of the job go to the file's pressure, and a
    /// WAL past the soft limit asks urdr's sync thread for a checkpoint (the checkpoint is never this thread's wait).
    /// An owner loop runs every job through here, so no job can leave the WAL without its checkpoint: the hub's only
    /// owner is `laekr::streams`. At the end of the job the streams that ended leave the memory ([`Store::let_go`]).
    pub fn run_job<R>(&mut self, f: impl FnOnce(&mut Store) -> R) -> R {
        let out = f(self);
        self.owned.committed();
        self.let_go();
        out
    }

    /// A stream that ended (or has no row) is in the memory only while the job that reads it runs: its log, its prefix,
    /// its engines and its path index go here, at the end of that job, and the next read loads them from the disk again.
    /// The store's thread runs one job at a time, so no reader can be in the middle of them.
    fn let_go(&mut self) {
        let loaded: HashSet<StreamId> = self
            .logs
            .keys()
            .chain(self.prefixes.keys())
            .chain(self.pathidx.keys())
            .copied()
            .chain(self.engines.keys().map(|k| k.0))
            .collect();
        let mut held = 0;
        for s in loaded {
            // bytes that no commit holds are in the log alone: it stays
            let staged = self.logs.get(&s).is_some_and(Log::staged);
            // a row that cannot be read keeps its stream: the next read of it says the error
            let ended = match read_stream(self.owned.conn(), s) {
                Ok(row) => {
                    self.unread.remove(&s);
                    row.is_none_or(|row| !matches!(row.state, StreamState::Open { .. }))
                }
                Err(e) => {
                    if self.unread.insert(s) {
                        annall::log_error(&villa::Error::invalid(format!(
                            "streams: the row of stream {} cannot be read, so its events stay in memory: {}",
                            s.0,
                            e.message()
                        )));
                    }
                    false
                }
            };
            if ended && !staged {
                self.logs.remove(&s);
                self.prefixes.remove(&s);
                self.pathidx.remove(&s);
                self.engines.retain(|k, _| k.0 != s);
                continue;
            }
            held += self.logs.get(&s).map_or(0, |l| l.bytes);
            // a fork's prefix shares its events with the parent's log; they are counted there while it is held
            if let Some(p) = self.prefixes.get(&s) {
                held += (p.events.len() * size_of::<Arc<Event>>()) as u64;
            }
        }
        held += self.engines.values().map(DocEngine::bytes).sum::<u64>();
        HELD.store(held, Ordering::Relaxed);
    }

    /// The streams whose events are in the memory now, ascending.
    #[must_use]
    pub fn loaded_streams(&self) -> Vec<StreamId> {
        let mut ids: Vec<StreamId> = self.logs.keys().copied().collect();
        ids.sort_unstable_by_key(|s| s.0);
        ids
    }

    /// The file's pressure as the commits and the checkpoints have moved it (`urdr::Owned::reading`).
    pub fn pressure(&self) -> urdr::pressure::Reading {
        self.owned.reading()
    }

    /// How many checkpoints urdr's sync thread has run for this file.
    pub fn checkpoints(&self) -> u64 {
        self.owned.checkpoints()
    }

    /// The read lane of the file: reads that never wait for this store's writes.
    pub fn lane(&self) -> urdr::ReadLane {
        self.owned.lane()
    }

    /// The log of the file is cut (`urdr::Owned::cut_log`): after a deletion no old page has the text.
    pub fn cut_log(&mut self) -> urdr::Cut {
        self.owned.cut_log()
    }

    /// The file ends: its writing connection, then the sync and reader threads with theirs (`urdr::Owned::end`).
    /// Blocking.
    pub fn end(self, b: &saman::Blocking) {
        self.owned.end(b);
    }

    /// The start: an at-most-once effect that was never acknowledged is lost, and the user is told, in one commit.
    fn restart(&mut self) -> villa::Result<()> {
        let tx = self.owned.conn_mut().transaction().map_err(db)?;
        let start = urdr::outbox::on_start(&tx, STORE).map_err(db)?;
        if start.lost.is_empty() {
            tx.commit().map_err(db)?;
            return self.detach_writers();
        }
        let mut lost = Vec::new();
        let mut first: Option<StreamId> = None;
        for l in &start.lost {
            let n = serde_json::from_str::<serde_json::Value>(&l.effect.payload)
                .ok()
                .and_then(|v| v.get("stream").and_then(serde_json::Value::as_u64));
            if let Some(n) = n {
                first.get_or_insert(StreamId(n));
                lost.push((
                    format!("push-lost:{}", l.effect.id),
                    format!(
                        "The push of stream {n} was not acknowledged before the restart; check the mirror."
                    ),
                ));
            }
        }
        let Some(s) = first else {
            tx.commit().map_err(db)?;
            return self.detach_writers();
        };
        transition(&tx, s, &StreamEvent::Restart { lost }, "hub", "")?;
        let version = urdr::version::current(&tx, STORE).map_err(db)?;
        tx.commit().map_err(db)?;
        self.publish(version, &[s], BTreeSet::new());
        self.detach_writers()
    }

    /// Every writer attached to a worktree was a session of the hub that ended: each worktree is detached in one commit,
    /// and the sessions attach again. A store with nothing attached commits nothing, so a second start changes nothing.
    fn detach_writers(&mut self) -> villa::Result<()> {
        for (s, w) in self.worktrees()? {
            if matches!(&w, WorktreeState::Materialised { writers, .. } if !writers.is_empty()) {
                self.worktree_event(s, &WtEvent::Restart)?;
            }
        }
        Ok(())
    }

    /// The change a commit caused, on the bus. Nothing is published before the commit.
    pub(crate) fn publish(&self, version: u64, streams: &[StreamId], docs: BTreeSet<DocId>) {
        crate::publish::transition(&self.bus, &self.instance, version, streams, &docs);
    }

    /// One transition, in one transaction, and its change on the bus. The new state, the effects and the version.
    pub(crate) fn run(
        &mut self,
        s: StreamId,
        ev: &StreamEvent,
        streams: &[StreamId],
        docs: BTreeSet<DocId>,
    ) -> villa::Result<(StreamState, Vec<Effect>, u64)> {
        // a command that came with a request key is done under it (`Store::request` armed it); any other is the hub's
        let (actor, req) = self
            .armed
            .take()
            .unwrap_or_else(|| ("hub".to_owned(), String::new()));
        let tx = self.owned.conn_mut().transaction().map_err(db)?;
        let (state, effects) = transition(&tx, s, ev, &actor, &req)?;
        let version = urdr::version::current(&tx, STORE).map_err(db)?;
        tx.commit().map_err(db)?;
        self.publish(version, streams, docs);
        Ok((state, effects, version))
    }

    // ---- the registry ----

    /// The writer of this spec for the person of this hub (made when new): the same spec is always the same id here, and
    /// another one at another person's hub.
    pub fn writer(&mut self, spec: WriterSpec) -> villa::Result<WriterId> {
        writers::register(self.owned.conn(), &self.acts, &spec)
    }

    /// The spec of a registered writer.
    pub fn writer_of(&self, id: WriterId) -> Option<WriterSpec> {
        writers::lookup(self.owned.conn(), id).ok().flatten()
    }

    /// The writers of kind `kind` whose spec names `machine`.
    pub fn writers_of(&self, kind: WriterKind, machine: &str) -> villa::Result<Vec<WriterId>> {
        writers::all_of(self.owned.conn(), kind, machine)
    }

    /// The hub's own writer (conflicts, replacements and redactions are its events).
    pub fn hub_writer(&self) -> WriterId {
        self.hub
    }

    // ---- settings ----

    /// The settings the next merge reads (`merge.coarse-above`); a newer snapshot comes with each settings change.
    pub fn set_settings(&mut self, s: Arc<skipan::SettingsSnapshot>) {
        self.settings = Some(s);
    }

    /// The memory a merge may use.
    pub fn set_budget(&mut self, b: MergeBudget) {
        self.budget = b;
    }

    /// Events in a segment before the log rolls (a test makes it small).
    pub fn set_segment_events(&mut self, n: u32) {
        self.seg_max = n.max(1);
        for l in self.logs.values_mut() {
            l.seg_max = self.seg_max;
        }
    }

    /// `merge.coarse-above` for stream `s`: the stream's setting, else the default.
    pub(crate) fn coarse_above(&self, s: StreamId) -> u64 {
        if let Some(own) = self
            .own_setting(s, "merge.coarse-above")
            .and_then(|v| v.as_u64())
        {
            return own;
        }
        let Some(snap) = &self.settings else {
            return COARSE_ABOVE_DEFAULT;
        };
        let scope = skipan::Scope {
            stream: Some(s.0.to_string()),
            ..skipan::Scope::default()
        };
        snap.get_in::<i64>("merge.coarse-above", &scope)
            .ok()
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(COARSE_ABOVE_DEFAULT)
    }

    // ---- the store as a whole ----

    /// The store's version: one more for each commit.
    pub fn version(&self) -> villa::Result<u64> {
        urdr::version::current(self.owned.conn(), STORE).map_err(db)
    }

    /// The store's instance (made with the file).
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// The effects no one has acknowledged, oldest first.
    pub fn effects(&self) -> villa::Result<Vec<EffectRow>> {
        Ok(urdr::outbox::pending(self.owned.conn(), STORE)
            .map_err(db)?
            .into_iter()
            .map(|e| EffectRow {
                kind: e.kind,
                payload: e.payload,
            })
            .collect())
    }

    /// A stream's row.
    pub fn stream(&self, s: StreamId) -> villa::Result<Stream> {
        read_stream(self.owned.conn(), s)?
            .ok_or_else(|| villa::Error::not_found(format!("there is no stream {}", s.0)))
    }

    /// The repository's branch that stream `s` is of: its trunk's. None for a trunk of an earlier version.
    pub fn repo_branch_of(&self, s: StreamId) -> villa::Result<Option<RepoBranch>> {
        let mut at = self.stream(s)?;
        while let Some(parent) = at.parent {
            at = self.stream(parent)?;
        }
        Ok(match (at.repo, at.branch) {
            (Some(repo), Some(name)) => Some(RepoBranch { repo, name }),
            _ => None,
        })
    }

    fn query_ids(&self, sql: &str, p: impl urdr::sql::Params) -> villa::Result<Vec<u64>> {
        query_ids(self.owned.conn(), sql, p)
    }

    /// Every stream's id.
    pub(crate) fn all_streams(&self) -> villa::Result<Vec<StreamId>> {
        Ok(self
            .query_ids("select id from streams order by id", [])?
            .into_iter()
            .map(StreamId)
            .collect())
    }

    /// Every stream, by id.
    pub fn streams(&self) -> villa::Result<Vec<Stream>> {
        self.all_streams()?
            .into_iter()
            .map(|s| self.stream(s))
            .collect()
    }

    /// Whether `s` is a trunk of an earlier version, or a fork of one: its texts are of no known repository, so nothing
    /// writes them to a disk.
    pub fn of_an_old_trunk(&self, s: StreamId) -> villa::Result<bool> {
        let at = self.stream(s)?;
        let trunk = match at.parent {
            Some(p) => self.stream(p)?,
            None => at,
        };
        Ok(trunk.branch.is_some() && trunk.repo.is_none())
    }

    /// The trunk of a repository's branch: made once. A trunk of an earlier version has no repository and is nobody's.
    pub fn trunk(&mut self, branch: &RepoBranch) -> villa::Result<StreamId> {
        let found = self.query_ids(
            "select id from streams where repo = ?1 and branch = ?2",
            (branch.repo.as_os_str().as_bytes(), &branch.name),
        )?;
        if let Some(id) = found.first() {
            return Ok(StreamId(*id));
        }
        let id = self.next_stream_id()?;
        self.run(
            id,
            &StreamEvent::Trunk {
                branch: branch.clone(),
            },
            &[id],
            BTreeSet::new(),
        )?;
        Ok(id)
    }

    pub(crate) fn next_stream_id(&self) -> villa::Result<StreamId> {
        let max: i64 = self
            .owned
            .conn()
            .query_row("select coalesce(max(id), 0) from streams", [], |r| r.get(0))
            .map_err(db)?;
        Ok(StreamId(max as u64 + 1))
    }

    /// A task's fork of `parent`: a pointer to the parent's version, with no copy of its events.
    pub fn fork(
        &mut self,
        b: &saman::Blocking,
        parent: StreamId,
        task: TaskId,
    ) -> villa::Result<StreamId> {
        let base = self.stream_version(b, parent)?;
        let id = self.next_stream_id()?;
        self.run(
            id,
            &StreamEvent::Fork { parent, task, base },
            &[id, parent],
            BTreeSet::new(),
        )?;
        Ok(id)
    }

    /// The stream an edit goes to: the task's open fork (made from the branch's trunk when it has none), or, with no task,
    /// the branch's trunk.
    pub fn stream_for(
        &mut self,
        b: &saman::Blocking,
        task: Option<TaskId>,
        branch: &RepoBranch,
    ) -> villa::Result<StreamId> {
        let Some(task) = task else {
            return self.trunk(branch);
        };
        let trunk = self.trunk(branch)?;
        for id in self.query_ids(
            "select id from streams where task = ?1 and parent = ?2 order by id desc",
            [task.0 as i64, trunk.0 as i64],
        )? {
            if matches!(self.stream(StreamId(id))?.state, StreamState::Open { .. }) {
                return Ok(StreamId(id));
            }
        }
        self.fork(b, trunk, task)
    }

    /// Ends a stream's edits: it stays for review and retention.
    pub fn close(&mut self, s: StreamId, why: CloseWhy) -> villa::Result<()> {
        self.run(s, &StreamEvent::Close(why), &[s], BTreeSet::new())?;
        Ok(())
    }

    // ---- the logical list ----

    fn committed_of(&self, s: StreamId) -> villa::Result<(u32, u64)> {
        let (n, l): (i64, i64) = self
            .owned
            .conn()
            .query_row(
                "select seg_num, seg_len from streams where id = ?1",
                [s.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| villa::Error::not_found(format!("there is no stream {}", s.0)))?;
        Ok((n as u32, l as u64))
    }

    pub(crate) fn stream_dir(&self, s: StreamId) -> PathBuf {
        self.root.join(format!("{:016x}", s.0))
    }

    /// Loads stream `s`'s log, and its prefix when it is a fork.
    pub(crate) fn ensure_view(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<()> {
        if !self.logs.contains_key(&s) {
            let committed = self.committed_of(s)?;
            let log = Log::load(b, &self.stream_dir(s), committed, self.seg_max, &|events| {
                self.seals_hold(s, events)
            })?;
            self.logs.insert(s, log);
        }
        if !self.prefixes.contains_key(&s) {
            let prefix = self.build_prefix(b, s)?;
            self.prefixes.insert(s, Arc::new(prefix));
        }
        Ok(())
    }

    fn build_prefix(&mut self, b2: &saman::Blocking, s: StreamId) -> villa::Result<Prefix> {
        let empty = Prefix {
            snapshot: None,
            events: Vec::new(),
            ids: HashSet::new(),
        };
        let row = self.stream(s)?;
        let own_snapshot = self.logs.get(&s).is_some_and(|l| l.snapshot.is_some());
        let Some(parent) = row.parent.filter(|_| !own_snapshot) else {
            return Ok(empty);
        };
        let base = read_base(self.owned.conn(), s)?;
        self.ensure_view(b2, parent)?;
        let (Some(pl), Some(pp)) = (self.logs.get(&parent), self.prefixes.get(&parent)) else {
            return Err(villa::Error::internal("a parent stream is not loaded"));
        };
        let all: Vec<&Arc<Event>> = pp.events.iter().chain(pl.events.iter()).collect();
        let index: HashMap<EventId, usize> =
            all.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        let mut mark = vec![false; all.len()];
        let mut stack: Vec<usize> = base
            .0
            .iter()
            .filter_map(|b| index.get(b).copied())
            .collect();
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut mark[i], true) {
                continue;
            }
            stack.extend(
                all[i]
                    .parents
                    .0
                    .iter()
                    .filter_map(|p| index.get(p).copied()),
            );
        }
        let events: Vec<Arc<Event>> = all
            .iter()
            .enumerate()
            .filter(|(i, _)| mark[*i])
            .map(|(_, e)| (*e).clone())
            .collect();
        let snapshot = if base.0.is_empty() {
            None
        } else {
            pl.snapshot.clone().or_else(|| pp.snapshot.clone())
        };
        let ids = events.iter().map(|e| e.id).collect();
        Ok(Prefix {
            snapshot,
            events,
            ids,
        })
    }

    /// The prefix and the own events of a loaded stream.
    pub(crate) fn parts(&self, s: StreamId) -> villa::Result<(&Prefix, &Log)> {
        match (self.prefixes.get(&s), self.logs.get(&s)) {
            (Some(p), Some(l)) => Ok((p, l)),
            _ => Err(villa::Error::internal("a stream is not loaded")),
        }
    }

    /// The snapshot the stream's logical list sits on.
    pub(crate) fn snapshot_of(&self, s: StreamId) -> villa::Result<Option<Snapshot>> {
        let (p, l) = self.parts(s)?;
        Ok(l.snapshot.clone().or_else(|| p.snapshot.clone()))
    }

    /// The whole logical list of a loaded stream, as pointers.
    pub(crate) fn list(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
    ) -> villa::Result<Vec<Arc<Event>>> {
        self.ensure_view(b, s)?;
        let (p, l) = self.parts(s)?;
        Ok(p.events.iter().chain(l.events.iter()).cloned().collect())
    }

    /// The numbers that compactions folded away from stream `s` and from the streams it was forked from, for the writers
    /// of `of` (every writer with none).
    pub(crate) fn folded(
        &self,
        s: StreamId,
        of: Option<&BTreeSet<WriterId>>,
    ) -> villa::Result<Folded> {
        let mut out = Folded::default();
        let mut st = self
            .owned
            .conn()
            .prepare(
                "select writer, first, last, exact from seq_folded where stream = ?1 and (?2 is null or writer = ?2)",
            )
            .map_err(db)?;
        let asked: Vec<Option<&WriterId>> = match of {
            Some(of) => of.iter().map(Some).collect(),
            None => vec![None],
        };
        let mut at = Some(s);
        while let Some(s) = at {
            for w in &asked {
                let rows = st
                    .query_map((s.0 as i64, w.map(|w| w.0.to_vec())), |r| {
                        Ok((
                            r.get::<_, Vec<u8>>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, bool>(3)?,
                        ))
                    })
                    .map_err(db)?;
                for row in rows {
                    let (w, first, last, exact) = row.map_err(db)?;
                    let w = <[u8; 16]>::try_from(w.as_slice()).map_err(|_| {
                        villa::Error::invalid("a folded row in streams.db does not read")
                    })?;
                    out.0
                        .entry(WriterId(w))
                        .or_default()
                        .push((first as u64, last as u64, exact));
                }
            }
            at = self.stream(s)?.parent;
        }
        Ok(out)
    }

    /// The maximal events of the stream's logical list: its version.
    pub fn stream_version(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<Version> {
        self.ensure_view(b, s)?;
        let (p, l) = self.parts(s)?;
        Ok(maximal(
            p.events.iter().chain(l.events.iter()).map(|e| &**e),
        ))
    }

    /// The next free number of `w`, in all streams: an event's id is one in the whole store. A number is used up when a
    /// take that has it commits.
    pub fn next_seq(&self, w: WriterId) -> villa::Result<u64> {
        let next: i64 = self
            .owned
            .conn()
            .query_row(
                "select coalesce(max(next), 0) from writer_top where writer = ?1",
                [&w.0[..]],
                |r| r.get(0),
            )
            .map_err(db)?;
        Ok(next as u64)
    }

    // ---- takes ----

    /// Writes `evs` to stream `s`'s segment and syncs it. Nothing counts until [`Store::commit`]. An event the stream has
    /// already is a duplicate and is left out. Another event under a number that the stream holds is an error: nothing of
    /// the batch is taken, and a journal keeps its place.
    pub fn stage(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        evs: &[Event],
        cause: &Cause,
        from: TakeFrom,
    ) -> villa::Result<Staged> {
        self.stage_inner(b, s, evs, cause, from, true)
    }

    /// [`Store::stage`]; an annotation of the hub (a redaction) is also written to a stream that is not open.
    pub(crate) fn stage_inner(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        evs: &[Event],
        cause: &Cause,
        from: TakeFrom,
        need_open: bool,
    ) -> villa::Result<Staged> {
        let row = self.stream(s)?;
        if need_open && !matches!(row.state, StreamState::Open { .. }) {
            return Err(villa::Error::conflict(format!(
                "stream {} is merged or closed: it takes no edit",
                s.0
            )));
        }
        self.ensure_view(b, s)?;
        // a journal writes as an editor only, so that nothing writes as somebody else through it
        let editors = match &from {
            TakeFrom::Journal { root, doc, .. } | TakeFrom::JournalChecked { root, doc, .. } => {
                self.editors_of(s, evs, root, *doc)?
            }
            _ => Vec::new(),
        };
        // before anything is written: a number that holds another event is never left out without a word
        if let Some(id) = self.clashes(b, s, evs)?.first().map(|i| evs[*i].id) {
            let text = format!(
                "stream {}: writer {} has another event with number {}, or may have had one that an older compaction folded",
                s.0,
                writer_hex(id.writer),
                id.seq
            );
            if let TakeFrom::Journal { root, doc, .. }
            | TakeFrom::JournalChecked { root, doc, .. } = &from
            {
                self.tell_once(
                    s,
                    format!("clash:{}:{}:{}", root.display(), doc.0, id_str(&id)),
                    &format!(
                        "An edit of document {} was not taken from the editor's journal: {text}. The text is still in the \
                         journal of {}.",
                        doc.0,
                        root.display()
                    ),
                )?;
            }
            return Err(villa::Error::conflict(format!(
                "{text}: nothing of this batch is taken"
            )));
        }
        let folded = self.folded(s, Some(&writers_in(evs)))?;
        let (prefix, log) = self.parts(s)?;
        let has =
            |id: &EventId| log.known.contains(id) || prefix.ids.contains(id) || folded.holds(id);
        let mut batch: HashSet<EventId> = HashSet::new();
        let mut new: Vec<Arc<Event>> = Vec::with_capacity(evs.len());
        let mut duplicates = 0u32;
        for ev in evs {
            if has(&ev.id) || batch.contains(&ev.id) {
                duplicates += 1;
                continue;
            }
            if let Some(p) = ev.parents.0.iter().find(|p| !has(p) && !batch.contains(p)) {
                return Err(villa::Error::invalid(format!(
                    "an event names a parent that stream {} does not have: {}",
                    s.0,
                    id_str(p)
                )));
            }
            batch.insert(ev.id);
            new.push(Arc::new(ev.clone()));
        }
        let (journal, bad) = match from {
            TakeFrom::Journal { root, doc, upto } => (
                Some((root.to_string_lossy().into_owned(), doc, upto)),
                Vec::new(),
            ),
            TakeFrom::JournalChecked {
                root,
                doc,
                upto,
                bad,
            } => (Some((root.to_string_lossy().into_owned(), doc, upto)), bad),
            _ => (None, Vec::new()),
        };
        // one notice for the document, however many records: the user's text that did not land. The typing that the hub
        // keeps no text of on purpose is no loss
        let lost = bad
            .iter()
            .filter(|b| !matches!(b.why, BadWhy::Diverged | BadWhy::Private { .. }))
            .count();
        let mut notices: Vec<(String, String)> = Vec::new();
        if let Some((root, doc, _)) = &journal {
            if lost > 0 {
                notices.push((
                    format!("quarantine:{root}:{}", doc.0),
                    format!(
                        "{lost} record(s) of the journal of document {} could not be taken; the text they held did not land",
                        doc.0
                    ),
                ));
            }
            if bad.iter().any(|b| b.why == BadWhy::Diverged) {
                notices.push((
                    format!("diverged:{root}:{}", doc.0),
                    format!(
                        "A file changed outside the editor, so its text is not known (document {}): search and agents do \
                         not get it.",
                        doc.0
                    ),
                ));
            }
        }
        let committed = self.logs.get(&s).map_or((0, 0), Log::committed);
        let mut tops: BTreeMap<WriterId, u64> = BTreeMap::new();
        for ev in &new {
            let top = tops.entry(ev.id.writer).or_insert(0);
            *top = (*top).max(ev.id.seq + 1);
        }
        let fail_after_first = self.crash_at(Crash::InWrite);
        let (written, seal) = if new.is_empty() {
            (None, None)
        } else {
            let w = self
                .logs
                .get_mut(&s)
                .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
                .write(b, &new, fail_after_first)?;
            let refs: Vec<&Event> = new.iter().map(|e| &**e).collect();
            (Some(w), Some(self.signer.seal(&refs)?))
        };
        let tw = TakeWrite {
            disk: Vec::new(),
            seal,
            cause: cause.clone(),
            journal,
            docs: written.as_ref().map_or_else(Vec::new, |w| w.docs.clone()),
            committed: written.as_ref().map_or(committed, |w| (w.seg, w.end)),
            tops: tops.into_iter().collect(),
            editors,
            notices,
            quarantined: bad,
        };
        Ok(Staged {
            s,
            evs: new,
            written,
            tw,
            duplicates,
        })
    }

    /// Makes a staged batch count: one transaction, then one change on the bus.
    pub fn commit(&mut self, staged: Staged) -> villa::Result<Taken> {
        self.commit_as(staged, false)
    }

    /// [`Store::commit`]; `annotate` commits an annotation of the hub, which a stream that is not open takes too.
    pub(crate) fn commit_as(&mut self, staged: Staged, annotate: bool) -> villa::Result<Taken> {
        let Staged {
            s,
            evs,
            written,
            tw,
            duplicates,
        } = staged;
        let mut docs: BTreeSet<DocId> = tw.docs.iter().map(|d| d.0).collect();
        // a skipped record is a change of its document, though no event of it was written
        if let (Some((_, doc, _)), false) = (&tw.journal, tw.quarantined.is_empty()) {
            docs.insert(*doc);
        }
        if written.is_none() && tw.journal.is_none() {
            return Ok(Taken {
                added: 0,
                duplicates,
                version: self.version()?,
            });
        }
        let ev = if annotate {
            StreamEvent::Annotate(tw)
        } else {
            StreamEvent::Take(tw)
        };
        let (_, _, version) = self.run(s, &ev, &[s], docs)?;
        if let (Some(w), Some(log)) = (&written, self.logs.get_mut(&s)) {
            log.commit(w, &evs);
        }
        Ok(Taken {
            added: u32::try_from(evs.len()).unwrap_or(u32::MAX),
            duplicates,
            version,
        })
    }

    /// The writers of `evs`, a batch of the editor's journal of `doc` in `root`, that the registry does not know: the take
    /// registers them. A writer that it knows as anything but an editor's refuses the whole journal, and the user is told.
    fn editors_of(
        &mut self,
        s: StreamId,
        evs: &[Event],
        root: &Path,
        doc: DocId,
    ) -> villa::Result<Vec<WriterId>> {
        let of: BTreeSet<WriterId> = evs.iter().map(|e| e.id.writer).collect();
        let mut new = Vec::new();
        for w in of {
            let Some(spec) = writers::lookup(self.owned.conn(), w)? else {
                new.push(w);
                continue;
            };
            if spec.kind == WriterKind::Person && spec.machine == EDITOR_MACHINE {
                continue;
            }
            let text = format!(
                "the journal of document {} in {} names writer {} ({}), which is no editor's",
                doc.0,
                root.display(),
                writer_hex(w),
                spec.kind.word()
            );
            self.tell_once(
                s,
                format!("writer:{}:{}:{}", root.display(), doc.0, writer_hex(w)),
                &format!("An edit was not taken: {text}. The journal keeps its text."),
            )?;
            return Err(villa::Error::refused(text));
        }
        Ok(new)
    }

    /// The positions in `evs` of the events whose id stands for another event too: one that stream `s` holds with another
    /// content, an earlier one of `evs`, or one that only a floor of an older compaction covers, which may or may not be
    /// this one. Of an event that a compaction has folded only its number is left: it counts as the same.
    pub fn clashes(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        evs: &[Event],
    ) -> villa::Result<Vec<usize>> {
        self.ensure_view(b, s)?;
        let folded = self.folded(s, Some(&writers_in(evs)))?;
        let (prefix, log) = self.parts(s)?;
        let has = |id: &EventId| log.known.contains(id) || prefix.ids.contains(id);
        let repeats: HashSet<EventId> = evs.iter().map(|e| e.id).filter(|id| has(id)).collect();
        // one pass over the stream, and only when something is sent again
        let held: HashMap<EventId, &Event> = if repeats.is_empty() {
            HashMap::new()
        } else {
            prefix
                .events
                .iter()
                .chain(log.events.iter())
                .filter(|e| repeats.contains(&e.id))
                .map(|e| (e.id, &**e))
                .collect()
        };
        let mut batch: HashMap<EventId, &Event> = HashMap::new();
        Ok(evs
            .iter()
            .enumerate()
            .filter(|(_, ev)| {
                held.get(&ev.id).is_some_and(|h| !same_event(h, ev))
                    || batch.insert(ev.id, ev).is_some_and(|first| first != *ev)
                    || (!has(&ev.id) && folded.unsure(&ev.id))
            })
            .map(|(i, _)| i)
            .collect())
    }

    /// [`Store::notice`], and the same `key` only once from the open of the store to its end: the cause stays (a journal
    /// is read again on every pass), and an acknowledged notice must not come back each time.
    fn tell_once(&mut self, s: StreamId, key: String, text: &str) -> villa::Result<()> {
        if self.told.contains(&key) {
            return Ok(());
        }
        self.notice(s, &key, text)?;
        self.told.insert(key);
        Ok(())
    }

    /// Stages and commits `evs` as one batch.
    pub fn take(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        evs: &[Event],
        cause: &Cause,
        from: TakeFrom,
    ) -> villa::Result<Taken> {
        let staged = self.stage(b, s, evs, cause, from)?;
        self.commit(staged)
    }

    /// [`Store::take`] of a change of the disk: the rows that say what is on disk now are of the same commit, so a hub
    /// that ends between them takes neither.
    pub fn take_on_disk(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        evs: &[Event],
        cause: &Cause,
        from: TakeFrom,
        disk: Vec<(DocId, OnDisk)>,
    ) -> villa::Result<Taken> {
        let mut staged = self.stage(b, s, evs, cause, from)?;
        staged.tw.disk = disk;
        self.commit(staged)
    }

    // ---- reads ----

    /// The events of stream `s` (of one document when `doc` is given) that are not in the causal past of `after`, in the
    /// stream's order.
    pub fn events(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        doc: Option<DocId>,
        after: &Version,
    ) -> villa::Result<Vec<Event>> {
        let all = self.list(b, s)?;
        let past = past_of(&all, after);
        Ok(all
            .iter()
            .enumerate()
            .filter(|(i, e)| !past[*i] && doc.is_none_or(|d| doc_of(&e.op) == Some(d)))
            .map(|(_, e)| (**e).clone())
            .collect())
    }

    /// The batch's cause that holds the event.
    pub fn cause_of(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        id: EventId,
    ) -> villa::Result<Option<Cause>> {
        self.ensure_view(b, s)?;
        let (_, log) = self.parts(s)?;
        let Some(at) = log.events.iter().position(|e| e.id == id) else {
            return Ok(None);
        };
        let mut st = self
            .owned
            .conn()
            .prepare("select count, cause_json from causes where stream = ?1 order by rowid")
            .map_err(db)?;
        let rows = st
            .query_map([s.0 as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let mut start = 0usize;
        for (count, json) in rows {
            let end = start + count as usize;
            if at < end {
                return serde_json::from_str(&json).map(Some).map_err(|e| {
                    villa::Error::invalid("a cause in streams.db does not read").with_source(e)
                });
            }
            start = end;
        }
        Ok(None)
    }

    /// How far the hub has read the editor journal of `doc` under `root`.
    pub fn journal_pos(&self, root: &Path, doc: DocId) -> villa::Result<Option<JournalPos>> {
        let mut st = self
            .owned
            .conn()
            .prepare("select segment, offset from journal_pos where root = ?1 and doc = ?2")
            .map_err(db)?;
        let mut rows = st
            .query((root.to_string_lossy().as_ref(), doc.0 as i64))
            .map_err(db)?;
        let Some(r) = rows.next().map_err(db)? else {
            return Ok(None);
        };
        Ok(Some(JournalPos {
            segment: r.get(0).map_err(db)?,
            offset: r.get::<_, i64>(1).map_err(db)? as u64,
        }))
    }

    /// The error of a crash that a test asked for at `at`, for a step of the store's caller (the intake).
    pub fn crash_point(&mut self, at: Crash) -> villa::Result<()> {
        if self.crash_at(at) {
            return Err(Store::crashed(at));
        }
        Ok(())
    }

    /// The records of the editor journal of `doc` under `root` that intake skipped, oldest first.
    pub fn quarantined(&self, root: &Path, doc: DocId) -> villa::Result<Vec<skra::BadRecord>> {
        let mut st = self
            .owned
            .conn()
            .prepare(
                "select segment, offset, why, event from quarantine where root = ?1 and doc = ?2 order by segment, offset",
            )
            .map_err(db)?;
        let rows = st
            .query_map((root.to_string_lossy().as_ref(), doc.0 as i64), |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<Vec<u8>>>(3)?,
                ))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        rows.into_iter()
            .map(|(segment, offset, why, event)| {
                Ok(skra::BadRecord {
                    segment,
                    offset: offset as u64,
                    why: crate::stream_state::parse_why(&why, event.as_deref()).ok_or_else(
                        || villa::Error::invalid("a quarantine row in streams.db does not read"),
                    )?,
                })
            })
            .collect()
    }

    /// Splits `evs` (in order) for stream `s` into the events it can take now and those that wait: an event with a parent
    /// that the stream does not have and an earlier ready event of `evs` does not make. A waiting event comes with its first
    /// missing parent. An event the stream has is ready (the take counts it as a duplicate).
    pub fn split_ready(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        evs: &[Event],
    ) -> villa::Result<Split> {
        self.ensure_view(b, s)?;
        let folded = self.folded(s, Some(&writers_in(evs)))?;
        let (prefix, log) = self.parts(s)?;
        let has =
            |id: &EventId| log.known.contains(id) || prefix.ids.contains(id) || folded.holds(id);
        let mut made: HashSet<EventId> = HashSet::new();
        let mut out = Split {
            ready: Vec::new(),
            held: Vec::new(),
        };
        for ev in evs {
            if has(&ev.id) || made.contains(&ev.id) {
                out.ready.push(ev.clone());
                continue;
            }
            match ev.parents.0.iter().find(|p| !has(p) && !made.contains(p)) {
                Some(p) => out.held.push((ev.clone(), *p)),
                None => {
                    made.insert(ev.id);
                    out.ready.push(ev.clone());
                }
            }
        }
        Ok(out)
    }

    /// The bytes of a stream's log files.
    pub fn disk_bytes(&self, b: &saman::Blocking, s: StreamId) -> villa::Result<u64> {
        dir_bytes(b, &self.stream_dir(s))
    }

    /// The bytes of every stream's log files: what the disk register reports as the log store.
    pub fn log_bytes(&self, b: &saman::Blocking) -> villa::Result<u64> {
        let mut n = 0;
        for s in self.all_streams()? {
            n += self.disk_bytes(b, s)?;
        }
        Ok(n)
    }

    /// Checks every seal of stream `s` against the segment files as they are on disk now: a flipped byte, a record that does
    /// not frame and events no seal names are `Invalid`.
    pub fn verify(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<()> {
        self.ensure_view(b, s)?;
        let files = self
            .logs
            .get(&s)
            .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
            .files(b)?;
        let mut events: Vec<Event> = Vec::new();
        for path in files {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let len = eitri::fs::metadata(b, &path)?.len();
            let mut records = Segment::reader(b, dir, &name.to_string_lossy(), 0);
            for item in records.by_ref() {
                if let (_, Record::Event(ev)) = item? {
                    events.push(ev);
                }
            }
            if records.next_offset() != len {
                return Err(villa::Error::invalid(format!(
                    "a record of {} does not frame: the file is damaged",
                    path.display()
                )));
            }
        }
        let mut st = self
            .owned
            .conn()
            .prepare("select first_writer, first_seq, count, hash, sig from seals where stream = ?1 order by rowid")
            .map_err(db)?;
        let seals = st
            .query_map([s.0 as i64], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                ))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let bad = || villa::Error::invalid("a seal row in streams.db is not well formed");
        let mut at = 0usize;
        for (w, seq, count, hash, sig) in seals {
            let count = count as usize;
            let batch: Vec<&Event> = events.iter().skip(at).take(count).collect();
            let seal = skra::Seal {
                first: EventId {
                    writer: WriterId(w.try_into().map_err(|_| bad())?),
                    seq: seq as u64,
                },
                count: count as u32,
                hash: hash.try_into().map_err(|_| bad())?,
                sig: sig.try_into().map_err(|_| bad())?,
            };
            self.signer.check(&seal, &batch)?;
            at += count;
        }
        if at != events.len() {
            return Err(villa::Error::invalid(
                "the log has events that no seal names",
            ));
        }
        Ok(())
    }

    /// Whether the seals committed for stream `s` are over exactly `events`, its own events in order: each seal checks
    /// against its batch and no event is left out. A compaction or redaction that a crash stopped is settled by it: the seals
    /// are committed in the transaction that makes its new files count.
    pub(crate) fn seals_hold(&self, s: StreamId, events: &[Arc<Event>]) -> villa::Result<bool> {
        let mut at = 0usize;
        for seal in self.seal_rows(s)? {
            let end = at + seal.count as usize;
            let Some(batch) = events.get(at..end) else {
                return Ok(false);
            };
            let batch: Vec<&Event> = batch.iter().map(|e| &**e).collect();
            if self.signer.check(&seal, &batch).is_err() {
                return Ok(false);
            }
            at = end;
        }
        Ok(at == events.len())
    }

    /// Drops every engine and read-side index: the next read builds them again from the log (after a rewrite).
    pub(crate) fn forget_reads(&mut self) {
        self.prefixes.clear();
        self.engines.clear();
        self.pathidx.clear();
    }

    pub(crate) fn now_ms(&self) -> u64 {
        now_ms()
    }
}
