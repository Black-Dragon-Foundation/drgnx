//! A document: the text (a `vefr::Buffer`), the editor's journal of its edits, and the stream it belongs to once the hub
//! answers. It is live state held by the editor's document set; its restart story is the journal. It is not a store.
//!
//! An edit goes to the buffer and the journal, never to the hub (a journal append only queues the frame; the syncer
//! thread writes it). What others change comes back as remote events from the bus.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use skra::{DocId, Event, EventId, Journal, Op, StreamId, Version, WriterId};
use vefr::{Buffer, Edit, Stamp, WriterKey};

use crate::port::{ReqId, StreamPort, UndoScope};
use crate::seq::SeqSpace;
use crate::state::{DocEvent, DocState, ReadOnlyWhy};

/// The settings key a document's language is saved under (`Level::Document`).
pub const LANGUAGE_KEY: &str = "language";

/// The name of the per-user stream that holds USER's scratch documents.
pub fn scratch_stream(user: WriterId) -> String {
    let hex: String = user.0.iter().map(|b| format!("{b:02x}")).collect();
    format!("scratch:{hex}")
}

/// How many scratch documents this process made: part of each one's id, so two never share a journal.
static SCRATCH_MADE: AtomicU64 = AtomicU64::new(0);

/// A language's id (`rust`, `markdown`, `text`): the name of its pack.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct LanguageId(pub String);

/// The editor's document set: the one owner of the open documents.
#[derive(Default)]
pub struct Docs {
    docs: BTreeMap<DocId, Document>,
    space: SeqSpace,
}

impl Docs {
    pub fn new() -> Docs {
        Docs::default()
    }

    /// The event numbers of the set: one counter for each writer, shared by every document of the set. A caller that
    /// learns a floor (the hub's next number for the user's writer) raises it here.
    pub fn seq_space(&self) -> SeqSpace {
        self.space.clone()
    }

    /// Adds a document (one open under the same id is replaced). From now on it draws its event numbers from the set's
    /// counters; the numbers it has already used raise them.
    pub fn insert(&mut self, mut doc: Document) -> Option<Document> {
        self.space.absorb(&doc.space);
        doc.space = self.space.clone();
        self.docs.insert(doc.id, doc)
    }

    pub fn get(&self, id: DocId) -> villa::Result<&Document> {
        self.docs
            .get(&id)
            .ok_or_else(|| villa::Error::not_found("This document is not open."))
    }

    pub fn get_mut(&mut self, id: DocId) -> villa::Result<&mut Document> {
        self.docs
            .get_mut(&id)
            .ok_or_else(|| villa::Error::not_found("This document is not open."))
    }

    /// Takes document ID out of the set (its tab is closed).
    pub fn remove(&mut self, id: DocId) -> Option<Document> {
        self.docs.remove(&id)
    }

    /// The open documents, in id order.
    pub fn iter(&self) -> impl Iterator<Item = &Document> {
        self.docs.values()
    }
}

/// A wait for one document's journal to reach the disk, held apart from the document ([`Document::journal_sync`]).
pub struct JournalSync(Arc<Journal>);

impl JournalSync {
    /// Waits until every event queued so far is on disk.
    pub fn sync(&self, b: &saman::Blocking) -> villa::Result<()> {
        self.0.sync(b)
    }
}

pub struct Document {
    pub id: DocId,
    pub stream: Option<StreamId>,
    /// The name of the stream the document belongs to before the hub assigns a [`StreamId`] (a scratch document's
    /// per-user stream, see [`scratch_stream`]).
    pub stream_name: Option<String>,
    pub binding: Option<PathBuf>,
    pub language: LanguageId,
    /// The one state; only [`Document::transition`] moves it (a constructor gives the first one).
    state: DocState,
    buffer: Buffer,
    /// Shared with a [`JournalSync`], so a wait for the disk is made off the document set's lock.
    journal: Option<Arc<Journal>>,
    journal_root: Option<PathBuf>,
    /// The last event this document wrote to its journal (or found there at a restore): what a save point names.
    last_journaled: Option<EventId>,
    version: Version,
    /// Each writer's next event number: one counter for the writer over every document of the set (spec 4.7.1). A document
    /// outside a [`Docs`] has a space of its own; [`Docs::insert`] gives it the set's.
    space: SeqSpace,
    /// The hash of the text the journal's next events stand on, when the journal does not say it yet: written as a
    /// `Base` record when the journal opens.
    base: Option<[u8; 32]>,
    /// The hash of the file's text as this document last read or wrote it: what a save expects the file to hold.
    disk: Option<[u8; 32]>,
    /// What the file held as this document last saw another text in it (none inside: no file): a refused save, or
    /// `DiskChanged`. `KeepMine` takes it as `disk`.
    seen: Option<Option<[u8; 32]>>,
    /// The writers that have edited this document (the numbers are the space's).
    writers: BTreeSet<WriterId>,
    /// The events the document has, by number: what the hub sends back is not applied again.
    had: Had,
    next_req: u64,
}

/// The numbers of each writer's events that a document has, as runs of numbers: a writer's events of one document have
/// gaps, and an event may come before an earlier one.
#[derive(Debug, Default)]
struct Had(BTreeMap<WriterId, BTreeMap<u64, u64>>);

impl Had {
    fn has(&self, id: EventId) -> bool {
        self.0
            .get(&id.writer)
            .and_then(|runs| runs.range(..=id.seq).next_back())
            .is_some_and(|(_, last)| id.seq <= *last)
    }

    /// Adds `id`, and joins the runs that now touch.
    fn add(&mut self, id: EventId) {
        if self.has(id) {
            return;
        }
        let runs = self.0.entry(id.writer).or_default();
        let last = runs.remove(&id.seq.saturating_add(1)).unwrap_or(id.seq);
        match runs.range_mut(..id.seq).next_back() {
            Some((_, end)) if end.checked_add(1) == Some(id.seq) => *end = last,
            _ => {
                runs.insert(id.seq, last);
            }
        }
    }
}

/// A save, ready to run: the file's path, the bytes to write and a handle to the document's journal. It holds no document,
/// so it runs on any thread. Everything that costs time is in [`SaveJob::run`]; the owner only takes the job.
#[derive(Debug)]
pub struct SaveJob {
    doc: DocId,
    path: PathBuf,
    bytes: Vec<u8>,
    /// What the file must hold ([`eitri::safe::Request::expected`]).
    expected: Option<[u8; 32]>,
    upto: Option<EventId>,
    /// Each writer's next event number when the job took its text.
    seqs: Vec<(WriterId, u64)>,
    journal: Option<Arc<Journal>>,
}

impl SaveJob {
    /// On the worker: hashes the bytes, queues the `Saving` record (the intent, with the hash) and waits until it is on disk,
    /// writes the file with the safe write (`eitri::safe`: atomic, the mode is kept, and refused when the file holds another
    /// text than the document read), then queues the `Saved` record, the save point at the event the text reached. Without
    /// a journal only the file is written.
    pub fn run(self, b: &saman::Blocking) -> Result<SaveReceipt, SaveFailed> {
        let hash = skra::content_hash(&self.bytes);
        if let Some(j) = &self.journal {
            j.saving(self.doc, self.upto, hash, self.seqs.clone())?
                .sync(b)?;
        }
        let request = eitri::safe::Request {
            path: &self.path,
            expected: self.expected,
            new: Some(&self.bytes),
            mode: None,
            op: "editor-save",
            root: None,
        };
        let kept = match eitri::safe::write(b, &request) {
            Ok(done) => done.into_parts().1,
            // the file held this text already (an earlier save wrote it and did not come to its end): nothing is lost
            Err(refused) if refused.is_saved_already(hash) => Vec::new(),
            Err(refused) => {
                return Err(SaveFailed {
                    found: Some(refused.found),
                    written: refused.written,
                    error: refused.into(),
                });
            }
        };
        if let Some(j) = &self.journal
            && let Err(e) = j.mark_saved(b, self.doc, self.upto, self.seqs)
        {
            return Err(SaveFailed::landed(e, hash, &kept));
        }
        Ok(SaveReceipt {
            doc: self.doc,
            hash,
            kept,
        })
    }

    /// [`Self::run`], then asks the hub through `port` how far it has taken this document's journal and retires the
    /// segments the hub has and the file no longer needs (`Journal::retire`, which syncs the journal first). All of it is on
    /// this thread, the job's worker, never the owner. A hub that does not answer gives no position and nothing is retired,
    /// and the save is the same. A disk error in the retire is returned (the file and its save point are already written).
    pub fn run_on(
        self,
        b: &saman::Blocking,
        port: &dyn StreamPort,
    ) -> Result<SaveReceipt, SaveFailed> {
        let (doc, journal) = (self.doc, self.journal.clone());
        let receipt = self.run(b)?;
        if let Some(j) = journal
            && let Some(taken) = port.taken(doc)
            && let Err(e) = j.retire(b, taken)
        {
            return Err(SaveFailed::landed(e, receipt.hash, &receipt.kept));
        }
        Ok(receipt)
    }
}

/// A save that did not come to its end.
#[derive(Debug)]
pub struct SaveFailed {
    pub error: villa::Error,
    /// The text at the path as the safe write left it (none inside: no file); none when the write was not tried.
    pub found: Option<Option<[u8; 32]>>,
    /// The new text is at the path, and the write did not end.
    pub written: bool,
}
impl SaveFailed {
    /// The text with the id HASH is in the file, and a later step failed with ERROR; the KEPT texts are told with it.
    fn landed(error: villa::Error, hash: [u8; 32], kept: &[PathBuf]) -> SaveFailed {
        SaveFailed {
            error: match eitri::safe::kept_note(kept) {
                Some(note) => villa::Error::io(format!("{error}; {note}")),
                None => error,
            },
            found: Some(Some(hash)),
            written: true,
        }
    }
}
impl From<villa::Error> for SaveFailed {
    fn from(error: villa::Error) -> SaveFailed {
        SaveFailed {
            error,
            found: None,
            written: false,
        }
    }
}

impl std::fmt::Display for SaveFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

/// What a finished [`SaveJob`] gives: the proof that the file and its save point are written.
/// [`Document::saved`] takes it. It has no public constructor.
#[derive(Debug)]
pub struct SaveReceipt {
    doc: DocId,
    /// The hash of the text that is in the file now.
    hash: [u8; 32],
    /// The files that hold a text which the save set aside ([`eitri::safe::Done::kept`]).
    kept: Vec<PathBuf>,
}

impl SaveReceipt {
    /// The files that hold a text which the save set aside: what the user is told of.
    pub fn kept(&self) -> &[PathBuf] {
        &self.kept
    }

    /// The words for the user about [`SaveReceipt::kept`]; none when no text was set aside.
    pub fn kept_note(&self) -> Option<String> {
        eitri::safe::kept_note(&self.kept)
    }
}

/// What opens a document's journal ([`Document::journal_plan`]): it holds no document, so it runs with no lock held.
#[derive(Debug)]
pub struct JournalPlan {
    root: PathBuf,
    id: DocId,
    space: SeqSpace,
    base: Option<[u8; 32]>,
    path: Option<PathBuf>,
}

impl JournalPlan {
    /// Opens the journal. The numbers start above every journal under the root, also of the documents this process has
    /// not opened.
    pub fn open(self, b: &saman::Blocking) -> villa::Result<Arc<Journal>> {
        self.space.seed(b, &self.root)?;
        let journal = Journal::open(b, &self.root, self.id)?;
        if let Some(hash) = self.base {
            journal.base(b, self.id, hash, self.path.as_deref())?;
        }
        Ok(Arc::new(journal))
    }
}

/// An edit piece checked and built ([`Document::stage`]), not yet in the journal or the buffer.
#[derive(Debug)]
pub struct Staged {
    by: WriterId,
    e: Edit,
    event: Event,
    seq: u64,
}

impl Staged {
    /// The event the piece makes, to queue in the journal.
    pub fn event(&self) -> &Event {
        &self.event
    }
}

/// An owner's door to one document that it keeps behind its own lock: `with` runs F on the document with the lock held,
/// for F only, and gives what F gives.
pub trait Slot {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R>;

    /// The commit of a staged piece. An owner whose state moves with the document (the views over it) does both in one
    /// hold of its lock, and overrides this.
    fn commit(&self, staged: Staged) -> villa::Result<()> {
        self.with(|d| d.commit(staged))
    }
}

/// The edit `e` by `by` in the document `slot` holds, piece by piece: each is checked and built, queued in the journal
/// and then taken by the document, in that order (the journal first). The journal's open and its append wait on the
/// disk, so they run with no lock held; the document is locked for each short step. Staging draws the writer's next
/// number and the commit takes it, so a piece runs in the number space's turn (`SeqSpace::enter`), from the draw to the
/// commit: no two pieces of the set draw one number, whoever calls and whatever the caller's own order.
pub fn edit_in<S: Slot>(b: &saman::Blocking, slot: &S, by: WriterId, e: Edit) -> villa::Result<()> {
    let space = slot.with(|d| Ok(d.space.clone()))?;
    for piece in slot.with(|d| d.pieces(e))? {
        // the journal's open reads the root's journals in the space's turn itself: it runs before this piece's turn
        if let Some(plan) = slot.with(|d| Ok(d.journal_plan()))? {
            let journal = plan.open(b)?;
            slot.with(|d| {
                d.adopt_journal(journal);
                Ok(())
            })?;
        }
        let _turn = space.enter(b);
        let (staged, journal) = slot.with(|d| Ok((d.stage(by, piece)?, d.journal_handle())))?;
        if let Some(j) = journal {
            j.append(b, staged.event())?;
        }
        slot.commit(staged)?;
    }
    Ok(())
}

fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Document {
    /// Opens the file at the absolute path `path`: mapped, so a huge file costs no copy. It has no stream yet. A
    /// read-only document refuses edits and has no journal.
    pub fn open_file(b: &saman::Blocking, path: &Path, read_only: bool) -> villa::Result<Document> {
        let buffer = Buffer::open_mapped(b, path)?;
        // the load has read every byte on this thread already (the summaries), so the base of the edits is taken here:
        // no typed event is ever in the journal before what it stands on
        let base = skra::content_hash_of(buffer.rope().chunks());
        buffer.rope().check()?;
        let ro = read_only.then_some(ReadOnlyWhy::Mapped);
        Ok(Document::of_file(path, buffer, ro, Some(base)))
    }

    /// A read-only document of the file `path` whose text is `bytes`, read into memory by the caller: no file stays
    /// open and no mapping is held, so a change on the disk cannot touch it. It has no journal and no hash of its text
    /// (no edit is ever made).
    pub fn view_bytes(path: &Path, bytes: &[u8]) -> Document {
        let buffer = Buffer::from_bytes(bytes);
        Document::of_file(path, buffer, Some(ReadOnlyWhy::Mapped), None)
    }

    /// The document of the file `path`, read only and mapped from `real` (`path` with its links followed): for a file
    /// that is too large to read into memory.
    pub fn view_file(
        b: &saman::Blocking,
        path: &Path,
        real: &Path,
        stop: &saman::Cancel,
    ) -> villa::Result<Document> {
        let buffer = Buffer::open_mapped_view(b, real, stop)?;
        buffer.rope().check()?;
        Ok(Document::of_file(
            path,
            buffer,
            Some(ReadOnlyWhy::Mapped),
            None,
        ))
    }

    /// The start of the file at `path` (mapped from `real`), read only, with `rows` lines indexed: what a huge file
    /// shows while [`Document::view_file`] still indexes it.
    pub fn view_head(
        b: &saman::Blocking,
        path: &Path,
        real: &Path,
        rows: u32,
    ) -> villa::Result<Document> {
        let buffer = Buffer::open_mapped_head(b, real, rows)?;
        buffer.rope().check()?;
        Ok(Document::of_file(
            path,
            buffer,
            Some(ReadOnlyWhy::Mapped),
            None,
        ))
    }

    /// A read-only document that is the file PATH with the text TEXT: nothing is read (a made-up state of a picture).
    pub fn made(path: &Path, text: &str) -> Document {
        Document::view_bytes(path, text.as_bytes())
    }

    /// The document of the file PATH whose text is BUFFER.
    fn of_file(
        path: &Path,
        buffer: Buffer,
        read_only: Option<ReadOnlyWhy>,
        base: Option<[u8; 32]>,
    ) -> Document {
        Document {
            base,
            disk: base,
            seen: None,
            id: skra::doc_id_of(path),
            stream: None,
            stream_name: None,
            binding: Some(path.to_path_buf()),
            // whoever opens a file knows which language it is (the packs' manifests); it sets it
            language: LanguageId("text".to_string()),
            state: DocState::loaded(read_only),
            buffer,
            journal: None,
            journal_root: None,
            last_journaled: None,
            version: Version::default(),
            space: SeqSpace::new(),
            writers: BTreeSet::new(),
            had: Had::default(),
            next_req: 0,
        }
    }

    /// A document with no file and no text.
    pub fn untitled(id: DocId) -> Document {
        Document {
            id,
            stream: None,
            stream_name: None,
            binding: None,
            language: LanguageId("text".to_string()),
            state: DocState::loaded(None),
            buffer: Buffer::from_bytes(b""),
            base: Some(skra::content_hash(b"")),
            disk: None,
            seen: None,
            journal: None,
            journal_root: None,
            last_journaled: None,
            version: Version::default(),
            space: SeqSpace::new(),
            writers: BTreeSet::new(),
            had: Had::default(),
            next_req: 0,
        }
    }

    /// What a save writes, taken now: the document's file and text. `Refused` on a read-only document, `Invalid` on one
    /// with no file. The job is `Send`: run it on any thread (`SaveJob::run`), then hand its receipt to [`Self::saved`].
    pub fn save_job(&mut self) -> villa::Result<SaveJob> {
        // the state decides first: a read-only, closed or already saving document is refused here
        let next = self.state.next(&DocEvent::SaveStarted {
            upto: self.last_journaled,
        })?;
        let Some(path) = self.binding.clone() else {
            return Err(villa::Error::invalid(
                "This document has no file to save to.",
            ));
        };
        let rope = self.buffer.rope();
        let bytes = rope.bytes_in(0..rope.len())?;
        // the owner only takes what the job needs: the bytes, the event they reach and the writers' numbers. The hash, the
        // journal records, the disk waits and the file write are all the job's, on its worker (spec 4.7.1).
        let (doc, upto, seqs) = (self.id, self.last_journaled, self.seqs_list());
        // a document that was never edited has no journal open, and nothing of it to save a point in
        let journal = self.journal.clone();
        self.state = next;
        Ok(SaveJob {
            doc,
            path,
            bytes,
            expected: self.disk,
            upto,
            seqs,
            journal,
        })
    }

    /// The save did not come to its end: the document is `Conflicted` with the failure's kind (its unsaved events stay
    /// in the journal), and it holds what the save saw at the path.
    pub fn save_failed(&mut self, failed: &SaveFailed) -> villa::Result<()> {
        let kind = failed.error.kind();
        self.transition(DocEvent::SaveFailed { kind })?;
        match failed.found {
            // the new text is at the path: the file holds it
            Some(found) if failed.written => self.disk = found,
            Some(found) => self.seen = Some(found),
            None => {}
        }
        Ok(())
    }

    /// Each writer's next event number, as a journal record holds them.
    fn seqs_list(&self) -> Vec<(WriterId, u64)> {
        self.space.snapshot()
    }

    /// The receipt of a finished job lands. The job has written the file and, in the same worker step, the journal's save
    /// point at the event its text reached (and retired the segments the hub has taken, when it was run with a port): the
    /// owner writes nothing and waits for nothing. Edits made since the job took its text come after the point and are
    /// replayed once. `Invalid` for another document's receipt.
    pub fn saved(&mut self, receipt: SaveReceipt) -> villa::Result<()> {
        if receipt.doc != self.id {
            return Err(villa::Error::invalid("This save is of another document."));
        }
        self.transition(DocEvent::Saved)?;
        self.disk = Some(receipt.hash);
        self.seen = None;
        Ok(())
    }

    /// The save for a caller that may wait on the disk (a test, a command line): the job, run here, then its receipt.
    pub fn save(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let job = self.save_job()?;
        match job.run(b) {
            Ok(receipt) => self.saved(receipt),
            Err(failed) => {
                self.save_failed(&failed)?;
                Err(failed.error)
            }
        }
    }

    /// [`Self::save`], and the job asks `port` how far the hub has taken the journal ([`SaveJob::run_on`]).
    pub fn save_on(&mut self, b: &saman::Blocking, port: &dyn StreamPort) -> villa::Result<()> {
        let job = self.save_job()?;
        match job.run_on(b, port) {
            Ok(receipt) => self.saved(receipt),
            Err(failed) => {
                self.save_failed(&failed)?;
                Err(failed.error)
            }
        }
    }

    /// A scratch document of USER: untitled, in the user's own stream (`scratch:<user>`), so it survives a restart and
    /// syncs like any other document. Its id is new each time.
    pub fn scratch(user: WriterId) -> Document {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let n = SCRATCH_MADE.fetch_add(1, Ordering::Relaxed);
        for b in user
            .0
            .iter()
            .copied()
            .chain(n.to_le_bytes())
            .chain(now_ms().to_le_bytes())
        {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut d = Document::untitled(DocId(h));
        d.stream_name = Some(scratch_stream(user));
        d
    }

    /// The document as it was before a restart: the file at BINDING (an empty text for an untitled document) with the
    /// events typed since its last save replayed on it, from its journal under ROOT. No hub is asked. The journal stays
    /// open for what is typed next.
    ///
    /// An event is replayed only on the text it was made on, by the hash in the journal. In each other case the document
    /// is `Conflicted` (a change outside) with the file's text, and the events are set aside in the journal, which keeps
    /// them; what is typed next stands on the file's text and comes back after the next restart.
    pub fn restore(
        b: &saman::Blocking,
        root: &Path,
        id: DocId,
        binding: Option<&Path>,
    ) -> villa::Result<Document> {
        let mut d = match binding {
            Some(p) => Document::open_file(b, p, false)?,
            None => Document::untitled(id),
        };
        d.id = id;
        d.journal_root = Some(root.to_path_buf());
        let loaded = d.base.take();
        let unsaved = Journal::read_unsaved(b, root, id, &|hash| {
            Ok(binding.is_some() && Some(*hash) == loaded)
        })?;
        let proved = unsaved.base == loaded;
        if proved && !unsaved.events.is_empty() {
            for ev in &unsaved.events {
                d.apply_event(ev)?;
            }
        } else {
            // nothing is replayed, so what is typed next stands on the file's text: the journal's open writes it as the
            // base, and that sets any event before it aside for good
            d.base = loaded;
        }
        let conflicted = !unsaved.aside.is_empty() || (!proved && !unsaved.events.is_empty());
        let first = unsaved
            .aside
            .first()
            .or(unsaved.events.first())
            .map(|e| e.id);
        for (w, n) in &unsaved.seqs {
            d.space.raise(*w, *n);
            d.writers.insert(*w);
        }
        // the text does not hold the events set aside, and the hub does: they are not to come back into it
        for ev in &unsaved.aside {
            d.had.add(ev.id);
        }
        if !proved {
            for ev in &unsaved.events {
                d.had.add(ev.id);
            }
        }
        d.last_journaled = unsaved.events.last().or(unsaved.aside.last()).map(|e| e.id);
        // the one restart story: unsaved events in the journal make the document dirty since the first of them
        d.state = DocState::Opening {
            path: binding.map(Path::to_path_buf),
        };
        d.transition(DocEvent::Restored {
            unsaved: first,
            outside: loaded.filter(|_| conflicted).map(Some),
        })?;
        // opened now, not at the first edit: a save job takes the handle (`save_job` cannot open it), and the replayed
        // events still need their save point
        if let Some(upto) = unsaved.resolved {
            // a save reached the file and the crash came before its save point: the point is written now, before the
            // journal's open writes a `Base`, which would set the saved events aside
            let j = Journal::open(b, root, id)?;
            j.mark_saved(b, id, upto, d.seqs_list())?;
            j.sync(b)?;
        }
        d.journal(b)?;
        Ok(d)
    }

    /// The writers that have edited the document since it was opened or restored.
    pub fn writers(&self) -> Vec<WriterId> {
        self.writers.iter().copied().collect()
    }

    /// The folder of the editor's journals, from the port (`StreamPort::journal_root`, known at start). The journal of
    /// this document opens under it at its first edit.
    pub fn with_journal_root(mut self, root: PathBuf) -> Document {
        self.journal_root = Some(root);
        self
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// The version of the document: its events that no other event of it stands on. The next typed event names them.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// Whether the journal is open (the document has been edited).
    pub fn has_journal(&self) -> bool {
        self.journal.is_some()
    }

    /// Waits until the journal is on disk (a save, a close). The editing path never calls it.
    pub fn sync_journal(&self, b: &saman::Blocking) -> villa::Result<()> {
        match &self.journal {
            Some(j) => j.sync(b),
            None => Ok(()),
        }
    }

    /// A handle that waits for this document's journal to be on disk, for a caller that must not hold the document
    /// while it waits (the editor's document store, whose lock is never held for IO). None before the first edit.
    pub fn journal_sync(&self) -> Option<JournalSync> {
        self.journal.clone().map(JournalSync)
    }

    /// Saves the document's language as its document-level setting `language`.
    pub fn set_language(
        &mut self,
        b: &saman::Blocking,
        settings: &skipan::Settings,
        language: LanguageId,
    ) -> villa::Result<()> {
        settings.set_scoped(
            b,
            LANGUAGE_KEY,
            Value::String(language.0.clone()),
            skipan::Level::Document,
            &self.id.0.to_string(),
        )?;
        self.language = language;
        Ok(())
    }

    fn journal(&mut self, b: &saman::Blocking) -> villa::Result<Option<&Journal>> {
        if let Some(plan) = self.journal_plan() {
            self.journal = Some(plan.open(b)?);
        }
        Ok(self.journal.as_deref())
    }

    /// Applies `e` by writer `by`: to the buffer and, as events, to the journal. A replacement is two events (the
    /// delete, then the insert). Never calls the hub. `Refused` on a read-only document.
    pub fn edit(&mut self, b: &saman::Blocking, by: WriterId, e: Edit) -> villa::Result<()> {
        for piece in self.pieces(e)? {
            self.edit_one(b, by, piece)?;
        }
        Ok(())
    }

    /// The edits `e` is made of, each one event: the delete, then the insert. `Refused` on a read-only document.
    pub fn pieces(&self, e: Edit) -> villa::Result<Vec<Edit>> {
        self.state.editable()?;
        let mut out = Vec::new();
        if e.del > 0 {
            out.push(Edit {
                at: e.at,
                del: e.del,
                ins: String::new(),
            });
        }
        if !e.ins.is_empty() {
            out.push(Edit {
                at: e.at,
                del: 0,
                ins: e.ins,
            });
        }
        Ok(out)
    }

    /// What opening the document's journal needs, when it is not open and the document has a journal root (its first
    /// edit): the open waits on the disk, so an owner that keeps the document behind a lock runs it with no lock held
    /// ([`JournalPlan::open`]) and hands the journal back ([`Document::adopt_journal`]).
    pub fn journal_plan(&self) -> Option<JournalPlan> {
        match (&self.journal, &self.journal_root) {
            (None, Some(root)) => Some(JournalPlan {
                root: root.clone(),
                id: self.id,
                space: self.space.clone(),
                base: self.base,
                path: self.binding.clone(),
            }),
            _ => None,
        }
    }

    /// The journal [`Document::journal_plan`] gave opened, for the document to use; one that is open already stays.
    pub fn adopt_journal(&mut self, journal: Arc<Journal>) {
        if self.journal.is_none() {
            self.journal = Some(journal);
        }
    }

    /// The document's journal, when it is open.
    pub fn journal_handle(&self) -> Option<Arc<Journal>> {
        self.journal.clone()
    }

    /// The first step of an edit for an owner that keeps the document behind a lock: the piece `e` (from
    /// [`Document::pieces`]) is checked and its event built with the writer's next number, which the document does not
    /// take yet. The caller queues the event in the journal ([`Document::journal_handle`]) with no lock held, then
    /// [`Document::commit`]s. One caller at a time stages and commits for one writer: the number is drawn here and
    /// taken there.
    pub fn stage(&self, by: WriterId, e: Edit) -> villa::Result<Staged> {
        self.state.editable()?;
        self.check_range(&e)?;
        let seq = self.space.next(by);
        let event = self.event_for(by, seq, &e);
        Ok(Staged { by, e, event, seq })
    }

    /// The last step of an edit: the staged piece goes into the buffer, the writer's number, the version and the save
    /// point's event.
    pub fn commit(&mut self, staged: Staged) -> villa::Result<()> {
        let Staged { by, e, event, seq } = staged;
        self.buffer.apply(
            e,
            Stamp {
                writer: WriterKey(by.0),
                seq,
            },
        )?;
        self.space.raise(by, seq + 1);
        self.took(by, event.id)
    }

    /// The event of the edit `e` (a delete or an insert, from [`Document::pieces`]) with number `seq` by `by`.
    fn event_for(&self, by: WriterId, seq: u64, e: &Edit) -> Event {
        let op = if e.del > 0 {
            Op::Delete {
                doc: self.id,
                pos: e.at,
                len: e.del,
                text: self.buffer.slice(e.at..e.at + e.del),
            }
        } else {
            Op::Insert {
                doc: self.id,
                pos: e.at,
                text: e.ins.clone(),
            }
        };
        Event {
            id: EventId { writer: by, seq },
            parents: self.version.clone(),
            task: None,
            time_ms: now_ms(),
            op,
        }
    }

    /// The document took the event `id` by `by` as its own latest.
    /// The state sees the edit (`Edited`) in the same step.
    fn took(&mut self, by: WriterId, id: EventId) -> villa::Result<()> {
        self.writers.insert(by);
        self.had.add(id);
        self.version = Version(vec![id]);
        self.last_journaled = Some(id);
        self.transition(DocEvent::Edited { id }).map(|_| ())
    }

    /// The edit `e` is inside the text: the buffer would take it.
    fn check_range(&self, e: &Edit) -> villa::Result<()> {
        let len = self.buffer.len_chars();
        if e.at.checked_add(e.del).is_none_or(|end| end > len) {
            return Err(villa::Error::invalid(format!(
                "the edit at {} for {} chars reaches past the end of the text ({len} chars)",
                e.at, e.del
            )));
        }
        Ok(())
    }

    /// One local edit: **the journal first, then the buffer** (spec 4.7.1). The edit is checked, its event is built and
    /// queued in the journal, and only then do the buffer, the writer's number, the version and the save point's event
    /// change. A journal that refuses the event leaves the document as it was.
    fn edit_one(&mut self, b: &saman::Blocking, by: WriterId, e: Edit) -> villa::Result<()> {
        self.state.editable()?;
        self.check_range(&e)?;
        // the journal opens first, before the turn: the open seeds the numbers from every journal under the root, and the
        // seed takes the space's turn itself
        self.journal(b)?;
        let journal = self.journal.clone();
        // the space's turn, from the draw to the new value: two documents never draw the same number, and each journal
        // queues its events in number order. The numbers themselves are read and raised under short locks.
        let space = self.space.clone();
        let turn = space.enter(b);
        let seq = space.next(by);
        let ev = self.event_for(by, seq, &e);
        if let Some(j) = &journal {
            j.append(b, &ev)?;
        }
        self.buffer.apply(
            e,
            Stamp {
                writer: WriterKey(by.0),
                seq,
            },
        )?;
        space.raise(by, seq + 1);
        drop(turn);
        self.took(by, ev.id)
    }

    /// Applies events from the bus: others' changes (positions are against this document's text now, as the hub
    /// sends them). Events of other documents, and events the document has, are skipped. Each one is journaled first, as an `Applied` record (the hub
    /// skips those: it has the event), so a replay has every position against the text it was made on.
    pub fn apply_remote(&mut self, b: &saman::Blocking, evs: &[Event]) -> villa::Result<()> {
        for ev in evs {
            if self.had.has(ev.id) {
                continue;
            }
            let Some(edit) = self.edit_of(ev) else {
                continue;
            };
            self.check_range(&edit)?;
            if let Some(j) = self.journal(b)? {
                j.append_applied(b, ev)?;
            }
            self.apply_event(ev)?;
            self.last_journaled = Some(ev.id);
            // a remote edit is an edit too; a read-only document takes the text and keeps its state
            if self.state.editable().is_ok() {
                self.transition(DocEvent::Edited { id: ev.id })?;
            }
        }
        Ok(())
    }

    /// The edit an event of this document makes; `None` for any other event.
    fn edit_of(&self, ev: &Event) -> Option<Edit> {
        match &ev.op {
            Op::Insert { doc, pos, text } if *doc == self.id => Some(Edit {
                at: *pos,
                del: 0,
                ins: text.clone(),
            }),
            Op::Delete { doc, pos, len, .. } if *doc == self.id => Some(Edit {
                at: *pos,
                del: *len,
                ins: String::new(),
            }),
            _ => None,
        }
    }

    /// Puts an event into the buffer, the writer's number and the version. It writes no journal record: a restart replays
    /// the journal through it.
    fn apply_event(&mut self, ev: &Event) -> villa::Result<()> {
        let Some(edit) = self.edit_of(ev) else {
            return Ok(());
        };
        self.buffer.apply(
            edit,
            Stamp {
                writer: WriterKey(ev.id.writer.0),
                seq: ev.id.seq,
            },
        )?;
        self.space.raise(ev.id.writer, ev.id.seq + 1);
        self.writers.insert(ev.id.writer);
        self.had.add(ev.id);
        // the frontier: a head the event names is behind it now, a head it does not name stays one
        let mut heads = std::mem::take(&mut self.version.0);
        heads.retain(|h| !ev.parents.0.contains(h));
        heads.push(ev.id);
        self.version = Version::of(heads);
        Ok(())
    }

    /// The document's state.
    pub fn state(&self) -> &DocState {
        &self.state
    }

    /// The one writer of the state: EV moves it, or is refused (`Kind::Refused`) and the state stays.
    pub fn transition(&mut self, ev: DocEvent) -> villa::Result<&DocState> {
        self.state = self.state.next(&ev)?;
        match ev {
            DocEvent::DiskChanged { hash } => self.seen = Some(hash),
            // the user keeps the buffer over that text: the next save replaces it and no other one
            DocEvent::KeepMine => {
                if let Some(seen) = self.seen.take() {
                    self.disk = seen;
                }
            }
            _ => {}
        }
        Ok(&self.state)
    }

    /// Whether the document refuses edits.
    pub fn read_only(&self) -> bool {
        matches!(self.state, DocState::ReadOnly { .. })
    }

    /// Asks the hub to undo `by`'s latest change; returns at once. The inverse events come back through
    /// `apply_remote`. Without a stream (the document has not joined one yet) nothing is sent, and the answer says why:
    /// `Unavailable`.
    pub fn undo(&mut self, by: WriterId, port: &dyn StreamPort) -> villa::Result<ReqId> {
        let Some(stream) = self.stream else {
            return Err(villa::Error::unavailable(
                "This document has not joined a stream yet, so there is nothing to undo.",
            ));
        };
        let req = ReqId(self.next_req);
        self.next_req += 1;
        port.undo(stream, by, UndoScope::Last, req);
        Ok(req)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: handshake (C): two real threads edit two documents of one space as one writer. The test starts each
    //! round with a message to each thread, so their edits run at the same time; every wait has a bound of seconds.

    use std::sync::mpsc;
    use std::time::Duration;

    use skra::JournalPos;

    use super::*;

    const ME: WriterId = WriterId([1; 16]);
    const ROUNDS: usize = 200;
    const BOUND: Duration = Duration::from_secs(10);

    /// A thread that makes one edit of `doc` for each message on `go` and tells `done`; after the last round it syncs the
    /// journal, tells `done` again and gives the document's id.
    fn editor(
        name: &str,
        mut doc: Document,
        go: mpsc::Receiver<()>,
        done: mpsc::Sender<()>,
    ) -> std::thread::JoinHandle<DocId> {
        saman::spawn_thread(name, move |b| {
            for _ in 0..ROUNDS {
                saman::recv_timeout(b, &go, BOUND).expect("the test starts each round");
                doc.edit(
                    b,
                    ME,
                    Edit {
                        at: 0,
                        del: 0,
                        ins: "x".into(),
                    },
                )
                .expect("the edit");
                done.send(()).expect("the test waits for the round");
            }
            doc.sync_journal(b).expect("the journal reaches the disk");
            done.send(()).expect("the test waits for the end");
            doc.id
        })
        .expect("a thread")
    }

    /// Two documents of one space, edited by one writer on two threads at the same time: every number is drawn once, the
    /// numbers have no gap, and each journal holds its events in number order. The draw, the journal's append and the
    /// raise run in one turn of the space's `Serial` (`Document::edit_one`). Mutation that this test catches: remove the
    /// turn (`let turn = space.enter(b);` and its `drop`) from `edit_one`, so the step runs outside the Serial; the two
    /// threads then draw the same number in a round, and the check for unique numbers with no gap fails.
    #[test]
    fn two_editors_of_one_space_draw_each_number_once_in_journal_order() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let root = sb.home().join("journals");
            let space = SeqSpace::new();
            let (done_tx, done_rx) = mpsc::channel();
            let mut gos = Vec::new();
            let mut handles = Vec::new();
            for (i, id) in [DocId(1), DocId(2)].into_iter().enumerate() {
                let mut doc = Document::untitled(id).with_journal_root(root.clone());
                doc.space = space.clone();
                let (go_tx, go_rx) = mpsc::channel();
                gos.push(go_tx);
                handles.push(editor(
                    &format!("seq-editor-{i}"),
                    doc,
                    go_rx,
                    done_tx.clone(),
                ));
            }
            drop(done_tx);
            for _ in 0..ROUNDS {
                for go in &gos {
                    go.send(()).expect("the editor waits for its round");
                }
                for _ in &gos {
                    saman::recv_timeout(b, &done_rx, BOUND)
                        .expect("each editor ends its round within the bound");
                }
            }
            for _ in &gos {
                saman::recv_timeout(b, &done_rx, BOUND)
                    .expect("each editor syncs its journal within the bound");
            }
            let mut all = Vec::new();
            for h in handles {
                let id = saman::join(b, h).expect("the editor ends");
                let events = Journal::read_from(b, &root, id, JournalPos::default())
                    .expect("the journal reads")
                    .0;
                assert_eq!(
                    events.len(),
                    ROUNDS,
                    "every edit of {id:?} is in its journal"
                );
                assert!(events.iter().all(|e| e.id.writer == ME));
                let seqs: Vec<u64> = events.iter().map(|e| e.id.seq).collect();
                assert!(
                    seqs.windows(2).all(|w| w[0] < w[1]),
                    "the journal of {id:?} holds its events in number order: {seqs:?}"
                );
                all.extend(seqs);
            }
            all.sort_unstable();
            let expected: Vec<u64> = (0u64..).take(2 * ROUNDS).collect();
            assert_eq!(
                all, expected,
                "the two editors drew every number once, with no gap"
            );
        })
        .unwrap();
    }
}
