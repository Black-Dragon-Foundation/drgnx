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

/// The settings key a document's language is saved under (`Level::Document`).
pub const LANGUAGE_KEY: &str = "language";

/// The name of the per-user stream that holds USER's scratch documents.
pub fn scratch_stream(user: WriterId) -> String {
    let hex: String = user.0.iter().map(|b| format!("{b:02x}")).collect();
    format!("scratch:{hex}")
}

/// How many scratch documents this process made: part of each one's id, so two never share a journal.
static SCRATCH_MADE: AtomicU64 = AtomicU64::new(0);

/// A language's id (`rust`, `markdown`, `text`).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct LanguageId(pub String);

impl LanguageId {
    /// Detected from the file name's extension; `text` for no known one.
    pub fn detect(path: &Path) -> LanguageId {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let id = match ext.as_str() {
            "rs" => "rust",
            "md" | "markdown" => "markdown",
            "toml" => "toml",
            "json" => "json",
            "luau" | "lua" => "luau",
            "py" => "python",
            "sh" => "shell",
            "c" | "h" => "c",
            "zig" => "zig",
            _ => "text",
        };
        LanguageId(id.to_string())
    }
}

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
    pub fn insert(&mut self, mut doc: Document) {
        self.space.absorb(&doc.space);
        doc.space = self.space.clone();
        self.docs.insert(doc.id, doc);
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
    pub read_only: bool,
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
    /// The writers that have edited this document (the numbers are the space's).
    writers: BTreeSet<WriterId>,
    next_req: u64,
}

/// A save, ready to run: the file's path, the bytes to write and a handle to the document's journal. It holds no document,
/// so it runs on any thread. Everything that costs time is in [`SaveJob::run`]; the owner only takes the job.
#[derive(Debug)]
pub struct SaveJob {
    doc: DocId,
    path: PathBuf,
    bytes: Vec<u8>,
    upto: Option<EventId>,
    /// Each writer's next event number when the job took its text.
    seqs: Vec<(WriterId, u64)>,
    journal: Option<Arc<Journal>>,
}

impl SaveJob {
    /// On the worker: hashes the bytes, queues the `Saving` record (the intent, with the hash) and waits until it is on disk,
    /// writes the file (atomically: the old file stays whole until the new one is complete; the file's mode is kept), then
    /// queues the `Saved` record, the save point at the event the text reached. Without a journal only the file is written.
    pub fn run(self, b: &saman::Blocking) -> villa::Result<SaveReceipt> {
        if let Some(j) = &self.journal {
            let hash = skra::content_hash(&self.bytes);
            j.saving(self.doc, self.upto, hash, self.seqs.clone())?
                .sync(b)?;
        }
        eitri::replace_file(b, &self.path, &self.bytes).map_err(|e| {
            villa::Error::io("The file could not be written.").with_detail(format!("{e:?}"))
        })?;
        if let Some(j) = &self.journal {
            j.mark_saved(b, self.doc, self.upto, self.seqs)?;
        }
        Ok(SaveReceipt { doc: self.doc })
    }

    /// [`Self::run`], then asks the hub through `port` how far it has taken this document's journal and retires the
    /// segments the hub has and the file no longer needs (`Journal::retire`, which syncs the journal first). All of it is on
    /// this thread, the job's worker, never the owner. A hub that does not answer gives no position and nothing is retired,
    /// and the save is the same. A disk error in the retire is returned (the file and its save point are already written).
    pub fn run_on(self, b: &saman::Blocking, port: &dyn StreamPort) -> villa::Result<SaveReceipt> {
        let (doc, journal) = (self.doc, self.journal.clone());
        let receipt = self.run(b)?;
        if let Some(j) = journal
            && let Some(taken) = port.taken(doc)
        {
            j.retire(b, taken)?;
        }
        Ok(receipt)
    }
}

/// What a finished [`SaveJob`] gives: the proof that the file and its save point are written.
/// [`Document::saved`] takes it. It has no public constructor.
#[derive(Debug)]
pub struct SaveReceipt {
    doc: DocId,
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
        Ok(Document {
            id: skra::doc_id_of(path),
            stream: None,
            stream_name: None,
            binding: Some(path.to_path_buf()),
            language: LanguageId::detect(path),
            read_only,
            buffer,
            journal: None,
            journal_root: None,
            last_journaled: None,
            version: Version::default(),
            space: SeqSpace::new(),
            writers: BTreeSet::new(),
            next_req: 0,
        })
    }

    /// A document with no file and no text.
    pub fn untitled(id: DocId) -> Document {
        Document {
            id,
            stream: None,
            stream_name: None,
            binding: None,
            language: LanguageId("text".to_string()),
            read_only: false,
            buffer: Buffer::from_bytes(b""),
            journal: None,
            journal_root: None,
            last_journaled: None,
            version: Version::default(),
            space: SeqSpace::new(),
            writers: BTreeSet::new(),
            next_req: 0,
        }
    }

    /// What a save writes, taken now: the document's file and text. `Refused` on a read-only document, `Invalid` on one
    /// with no file. The job is `Send`: run it on any thread (`SaveJob::run`), then hand its receipt to [`Self::saved`].
    pub fn save_job(&self) -> villa::Result<SaveJob> {
        if self.read_only {
            return Err(villa::Error::refused("This document is read-only."));
        }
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
        Ok(SaveJob {
            doc,
            path,
            bytes,
            upto,
            seqs,
            journal,
        })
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
        Ok(())
    }

    /// The save for a caller that may wait on the disk (a test, a command line): the job, run here, then its receipt.
    pub fn save(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let receipt = self.save_job()?.run(b)?;
        self.saved(receipt)
    }

    /// [`Self::save`], and the job asks `port` how far the hub has taken the journal ([`SaveJob::run_on`]).
    pub fn save_on(&mut self, b: &saman::Blocking, port: &dyn StreamPort) -> villa::Result<()> {
        let receipt = self.save_job()?.run_on(b, port)?;
        self.saved(receipt)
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
        let unsaved = Journal::read_unsaved(b, root, id, &|hash| match binding {
            Some(p) => Ok(skra::content_hash(&eitri::fs::read(b, p)?) == *hash),
            None => Ok(false),
        })?;
        for ev in &unsaved.events {
            d.apply_event(ev)?;
        }
        for (w, n) in &unsaved.seqs {
            d.space.raise(*w, *n);
            d.writers.insert(*w);
        }
        d.last_journaled = unsaved.events.last().map(|e| e.id);
        // opened now, not at the first edit: a save job takes the handle (`save_job` cannot open it), and the replayed
        // events still need their save point
        d.journal(b)?;
        if let Some(upto) = unsaved.resolved
            && let Some(j) = &d.journal
        {
            // a save reached the file and the crash came before its save point: write the point now
            j.mark_saved(b, id, upto, d.seqs_list())?;
        }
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

    /// The version of the document's last event.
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
        if self.journal.is_none()
            && let Some(root) = &self.journal_root
        {
            // the numbers start above every journal under the root, also of the documents this process has not opened
            self.space.seed(b, root)?;
            self.journal = Some(Arc::new(Journal::open(b, root, self.id)?));
        }
        Ok(self.journal.as_deref())
    }

    /// Applies `e` by writer `by`: to the buffer and, as events, to the journal. A replacement is two events (the
    /// delete, then the insert). Never calls the hub. `Refused` on a read-only document.
    pub fn edit(&mut self, b: &saman::Blocking, by: WriterId, e: Edit) -> villa::Result<()> {
        if self.read_only {
            return Err(villa::Error::refused("This document is read-only."));
        }
        if e.del > 0 {
            self.edit_one(
                b,
                by,
                Edit {
                    at: e.at,
                    del: e.del,
                    ins: String::new(),
                },
            )?;
        }
        if !e.ins.is_empty() {
            self.edit_one(
                b,
                by,
                Edit {
                    at: e.at,
                    del: 0,
                    ins: e.ins,
                },
            )?;
        }
        Ok(())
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
        self.check_range(&e)?;
        // the journal opens first: that seeds the numbers from every journal under the root
        self.journal(b)?;
        let journal = self.journal.clone();
        // the writer's one counter, held from the draw to the new value: two documents never draw the same number
        let space = self.space.clone();
        let mut numbers = space.lock();
        let seq = numbers.next(by);
        let id = EventId { writer: by, seq };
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
        let ev = Event {
            id,
            parents: self.version.clone(),
            task: None,
            time_ms: now_ms(),
            op,
        };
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
        numbers.raise(by, seq + 1);
        drop(numbers);
        self.writers.insert(by);
        self.version = Version(vec![id]);
        self.last_journaled = Some(id);
        Ok(())
    }

    /// Applies events from the bus: others' changes (positions are against this document's text now, as the hub
    /// sends them). Events of other documents are skipped. Each one is journaled first, as an `Applied` record (the hub
    /// skips those: it has the event), so a replay has every position against the text it was made on.
    pub fn apply_remote(&mut self, b: &saman::Blocking, evs: &[Event]) -> villa::Result<()> {
        for ev in evs {
            let Some(edit) = self.edit_of(ev) else {
                continue;
            };
            self.check_range(&edit)?;
            if let Some(j) = self.journal(b)? {
                j.append_applied(b, ev)?;
            }
            self.apply_event(ev)?;
            self.last_journaled = Some(ev.id);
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
        self.version = Version(vec![ev.id]);
        Ok(())
    }

    /// Asks the hub to undo `by`'s latest change; returns at once. The inverse events come back through
    /// `apply_remote`. Without a stream (the document has not joined one yet) nothing is sent.
    pub fn undo(&mut self, by: WriterId, port: &dyn StreamPort) -> ReqId {
        let req = ReqId(self.next_req);
        self.next_req += 1;
        if let Some(stream) = self.stream {
            port.undo(stream, by, UndoScope::Last, req);
        }
        req
    }
}
