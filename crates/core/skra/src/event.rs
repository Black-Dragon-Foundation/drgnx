//! Events and their encoding (format 1).
//!
//! A payload starts with the format version (a varint), a kind byte (`1` an event, `2` a snapshot, `3` a seal) and a
//! flags byte (bit 0: redacted). Integers are LEB128 varints; strings and paths are a varint byte length and the bytes;
//! text fields also carry their char count first, so a redacted text (its bytes zeroed in place) still decodes to the
//! same number of chars. The framing around a payload is in `frame.rs`.
//!
//! An event: `id.writer (16 bytes) | id.seq | task (0, or 1 and the id) | time_ms | parents | op`. Each parent is a tag
//! byte (`0`: same writer as the event, then its seq; `1`: another writer, its 16 bytes, then its seq). The op is a tag
//! byte and its fields:
//! `1 Insert doc pos text`, `2 Delete doc pos len text` (the deleted text, for undo), `3 Rename from to`,
//! `4 Create doc path bytes(u8)`, `5 Remove doc`, `6 Redact target`, `7 Conflict doc base sides lines`,
//! `8 Resolve conflict keep`.
//! A snapshot: `at | docs (doc path bytes text)*`. A seal: `first | count | hash (32 bytes) | sig (64 bytes)`.
//! A step of the editor's journal (`9`) is in `step.rs`; the text of a document (`10`) is `doc | file | bytes`. A text
//! that the disk brought (`12`) is `doc | 0, or 1 and a step | hash (32 bytes) | changes | clean (u8) | head | time_ms`. A
//! head is `0`, or `1`, the branch and the commit, each `0` or `1` and its name. A base, a save's intent and a whole text
//! end with a head and `time_ms` too.

use std::ops::Range;
use std::path::PathBuf;

use crate::step::{Step, StepEdit, decode_step, edits_of, encode_step, put_edits};

/// The format's version. A payload of another version is `Kind::Invalid`: there is never a second reader.
pub const FORMAT_VERSION: u16 = 1;

/// A writer: a person, an agent, a machine's outside tool or a git ref, by a 128-bit id the hub's registry assigns.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct WriterId(pub [u8; 16]);

impl WriterId {
    /// The writer of one editor run: 128 random bits of the system, made with no hub, so it is never that of an earlier
    /// run or of a second editor. The hub registers it with the first edit it takes from the run's journal.
    pub fn new_run(b: &saman::Blocking) -> villa::Result<WriterId> {
        let mut id = [0u8; 16];
        std::io::Read::read_exact(&mut eitri::fs::open(b, "/dev/urandom")?, &mut id)?;
        Ok(WriterId(id))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct StreamId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct DocId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct TaskId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct EventId {
    pub writer: WriterId,
    pub seq: u64,
}

/// A version: the frontier of events it contains (no event in it is an ancestor of another), sorted.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Version(pub Vec<EventId>);

impl Version {
    pub fn of(mut ids: Vec<EventId>) -> Version {
        ids.sort();
        ids.dedup();
        Version(ids)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Op {
    /// `text` inserted at char `pos`.
    Insert {
        doc: DocId,
        pos: usize,
        text: String,
    },
    /// `len` chars deleted at char `pos`; `text` is what they were (undo needs it; redaction zeroes it).
    Delete {
        doc: DocId,
        pos: usize,
        len: usize,
        text: String,
    },
    /// A new document at `path`. `bytes`: the file is not UTF-8 and is held as bytes, one char per byte (Latin-1).
    Create {
        doc: DocId,
        path: PathBuf,
        bytes: bool,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    Remove {
        doc: DocId,
    },
    /// Two sides changed lines `lines` of `doc` from `base`; the sides' events are kept as data until a `Resolve`.
    Conflict {
        doc: DocId,
        base: Version,
        sides: [Vec<EventId>; 2],
        lines: Range<u64>,
    },
    /// The user kept `keep` of a conflict's events.
    Resolve {
        conflict: EventId,
        keep: Vec<EventId>,
    },
    /// `target`'s content was removed from the log (its text bytes zeroed in place).
    Redact {
        target: EventId,
    },
}

impl Op {
    /// The document a text op changes.
    pub fn doc(&self) -> Option<DocId> {
        match self {
            Op::Insert { doc, .. } | Op::Delete { doc, .. } => Some(*doc),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Event {
    pub id: EventId,
    /// For a text op, the document's frontier the edit was made against; for a path op, the path frontier.
    pub parents: Version,
    /// `None`: an edit with no task goes to the trunk.
    pub task: Option<TaskId>,
    pub time_ms: u64,
    pub op: Op,
}

impl Event {
    /// The edit that a text event makes, with its stamp; none for any other event.
    pub fn edit(&self) -> Option<(vefr::Edit, vefr::Stamp)> {
        let edit = match &self.op {
            Op::Insert { pos, text, .. } => vefr::Edit {
                at: *pos,
                del: 0,
                ins: text.clone(),
            },
            Op::Delete { pos, len, .. } => vefr::Edit {
                at: *pos,
                del: *len,
                ins: String::new(),
            },
            _ => return None,
        };
        let stamp = vefr::Stamp {
            writer: vefr::WriterKey(self.id.writer.0),
            seq: self.id.seq,
        };
        Some((edit, stamp))
    }
}

/// The documents' text at a version: what compaction and checkpoints fold the events before it into.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Snapshot {
    pub at: Version,
    /// `(doc, path, bytes, text)`
    pub docs: Vec<(DocId, PathBuf, bool, String)>,
}

/// The hub's signature over `count` events from `first`: an Ed25519 signature of `hash`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Seal {
    pub first: EventId,
    pub count: u32,
    pub hash: [u8; 32],
    pub sig: [u8; 64],
}

/// What git has as `HEAD`: the branch, by its whole ref name (none when it is detached), and the commit (none before the
/// first one).
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Head {
    pub branch: Option<String>,
    pub commit: Option<String>,
}

/// What git did when a document with unsaved text took a text of its file that may be of the branch that git goes to: git
/// writes the files first, then its index, and `HEAD` last, so `HEAD` may still say the branch before. A restart after a
/// crash in that time needs it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GitAtWork {
    /// git held the lock of its index.
    pub works: bool,
    /// The length and the time (seconds and nanoseconds since 1970) of git's index, when the file was not newer than it:
    /// git may have written the file.
    pub index: Option<(u64, u64, u32)>,
}

/// A [`Disk`] as a journal holds it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiskRecord {
    pub disk: Disk,
    /// None: `HEAD` said the branch of the text, or the record is of an editor that did not say it.
    pub git: Option<GitAtWork>,
}

/// The file of a document has another text, which the document took: what it had before is not needed any more.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Disk {
    pub doc: DocId,
    /// The document's file.
    pub path: Option<PathBuf>,
    /// What the document's own text took of it, as a step of the writer for the disk, or of the user who chose to keep
    /// their own lines; none when it had it all already.
    pub step: Option<Step>,
    /// The hash of the text that the file has now.
    pub file: [u8; 32],
    /// What changed in the file: from the text that it had to this one, as the changes of a step. With `clean` it is empty,
    /// because it is the step's.
    pub edits: Vec<StepEdit>,
    /// Nothing was unsaved: the document's text is the file's, before and after.
    pub clean: bool,
    /// None: no git.
    pub head: Option<Head>,
    pub time_ms: u64,
}

/// The whole text of a document at one moment, with every unsaved event before it in it: what the journal starts again
/// with when it did not take some events (a full disk), so that nothing before it is needed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Whole {
    pub doc: DocId,
    /// The document's file; none for an untitled one.
    pub path: Option<PathBuf>,
    /// The hash of what the file had when the document last read or wrote it: with this content it did not change.
    pub file: Option<[u8; 32]>,
    /// The last event that the text has. A save of that text ends the need for it; a save of an earlier one does not.
    pub upto: Option<EventId>,
    /// Each writer's next event number: the events that the journal did not take used numbers too.
    pub seqs: Vec<(WriterId, u64)>,
    /// The hash of `text`.
    pub hash: [u8; 32],
    pub text: Vec<u8>,
    /// The git head of the file's text; none: no git.
    pub head: Option<Head>,
    pub time_ms: u64,
}

/// What a record holds.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Record {
    Event(Event),
    Snapshot(Snapshot),
    Seal(Seal),
    /// The editor's journal only: the file of `doc` holds the text up to the event `upto` (the last event the journal had
    /// when the save took its text; none: it had none). A restart replays the events after `upto` only, so an edit made
    /// while the save ran is replayed, and none twice.
    Saved {
        doc: DocId,
        upto: Option<EventId>,
        /// Each writer's next event number at the save: a restart never numbers an event twice.
        seqs: Vec<(WriterId, u64)>,
    },
    /// The editor's journal only: an event from the bus that the document applied to its text. It is in the journal so a
    /// replay has every position against the text it was made on. The hub skips it (it has the event).
    Applied(Event),
    /// The editor's journal only: a save of `doc` is about to replace the file with bytes of hash `hash` (the text up to
    /// `upto`). Written and synced before the file is replaced; a restart with no `Saved` after it asks the file.
    Saving {
        doc: DocId,
        upto: Option<EventId>,
        hash: [u8; 32],
        seqs: Vec<(WriterId, u64)>,
        /// The git head at the save; none: no git.
        head: Option<Head>,
        time_ms: u64,
    },
    /// The editor's journal only: the events after this record were made on a text of `doc` with the hash `hash`, and
    /// that text does not hold the unsaved events before it. Written by a document before its first event after it opens
    /// its file, and by a restart that replays nothing.
    Base {
        doc: DocId,
        hash: [u8; 32],
        /// The document's file; none for an untitled one. The hub needs it for a document it does not have.
        path: Option<std::path::PathBuf>,
        /// The git head that the file's text was read at; none: no git.
        head: Option<Head>,
        time_ms: u64,
    },
    /// The editor's journal only: what one key press did, whole ([`Step`]). A reader gets its events.
    Step(Step),
    /// The editor's journal only: the text of `doc` that the events after this record stand on (the bytes that the last
    /// `Base` or `Saved` before it names by its hash). A restart shows the user's text from it also when the file has
    /// another text by then, or is gone.
    Text {
        doc: DocId,
        /// The document's file, as in `Base`.
        path: Option<std::path::PathBuf>,
        text: Vec<u8>,
    },
    /// The editor's journal only: the text of the document now, unsaved, whole ([`Whole`]). The events after it stand on
    /// it, and no event before it is needed.
    Whole(Whole),
    /// The editor's journal only: the document took another text that the file has ([`Disk`]). It is no unsaved text, and
    /// it sets nothing aside.
    Disk(Box<DiskRecord>),
    /// The editor's journal only: the last record of a segment the writer has left. A reader moves on only at it.
    End,
}

pub const KIND_EVENT: u8 = 1;
pub const KIND_SNAPSHOT: u8 = 2;
pub const KIND_SEAL: u8 = 3;
pub const KIND_SAVED: u8 = 4;
pub const KIND_APPLIED: u8 = 5;
pub const KIND_SAVING: u8 = 6;
pub const KIND_END: u8 = 7;
pub const KIND_BASE: u8 = 8;
pub const KIND_STEP: u8 = 9;
pub const KIND_TEXT: u8 = 10;
pub const KIND_WHOLE: u8 = 11;
pub const KIND_DISK: u8 = 12;
pub const FLAG_REDACTED: u8 = 1;
/// What a redacted char decodes to.
pub const REDACTED: char = '\u{fffd}';

pub(crate) fn put_var(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_var(out, b.len() as u64);
    out.extend_from_slice(b);
}

pub(crate) fn put_text(out: &mut Vec<u8>, s: &str) {
    put_var(out, s.chars().count() as u64);
    put_bytes(out, s.as_bytes());
}

pub(crate) fn put_path(out: &mut Vec<u8>, p: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    put_bytes(out, p.as_os_str().as_bytes());
}

/// A document's file: 0 for none, or 1 and the path.
fn put_binding(out: &mut Vec<u8>, p: Option<&std::path::Path>) {
    out.push(u8::from(p.is_some()));
    if let Some(p) = p {
        put_path(out, p);
    }
}

/// 0, or 1 and the text.
fn put_name(out: &mut Vec<u8>, name: Option<&str>) {
    out.push(u8::from(name.is_some()));
    if let Some(name) = name {
        put_bytes(out, name.as_bytes());
    }
}

pub(crate) fn put_git(out: &mut Vec<u8>, head: Option<&Head>) {
    out.push(u8::from(head.is_some()));
    if let Some(head) = head {
        put_name(out, head.branch.as_deref());
        put_name(out, head.commit.as_deref());
    }
}

pub(crate) fn put_id(out: &mut Vec<u8>, id: &EventId) {
    out.extend_from_slice(&id.writer.0);
    put_var(out, id.seq);
}

fn put_ids(out: &mut Vec<u8>, ids: &[EventId]) {
    put_var(out, ids.len() as u64);
    for id in ids {
        put_id(out, id);
    }
}

fn put_upto(out: &mut Vec<u8>, upto: &Option<EventId>) {
    match upto {
        Some(id) => {
            out.push(1);
            put_id(out, id);
        }
        None => out.push(0),
    }
}

fn put_seqs(out: &mut Vec<u8>, seqs: &[(WriterId, u64)]) {
    put_var(out, seqs.len() as u64);
    for (w, n) in seqs {
        out.extend_from_slice(&w.0);
        put_var(out, *n);
    }
}

fn put_head(out: &mut Vec<u8>, kind: u8) {
    put_var(out, u64::from(FORMAT_VERSION));
    out.push(kind);
    out.push(0);
}

/// The hash (SHA-256) of a file's bytes, as a `Saving` or `Base` record holds it.
pub fn content_hash(bytes: &[u8]) -> [u8; 32] {
    content_hash_of([bytes])
}

/// [`content_hash`] of the bytes that `chunks` make in order, so a huge text is not copied to be hashed.
pub fn content_hash_of<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for c in chunks {
        h.update(c);
    }
    h.finalize().into()
}

/// The payload of one record (version, kind, flags, fields), appended to `out`.
pub fn encode(r: &Record, out: &mut Vec<u8>) {
    match r {
        Record::Event(ev) => encode_event(ev, out),
        Record::Snapshot(s) => {
            put_head(out, KIND_SNAPSHOT);
            put_ids(out, &s.at.0);
            put_var(out, s.docs.len() as u64);
            for (d, p, b, t) in &s.docs {
                put_var(out, d.0);
                put_path(out, p);
                out.push(u8::from(*b));
                put_text(out, t);
            }
        }
        Record::Seal(s) => {
            put_head(out, KIND_SEAL);
            put_id(out, &s.first);
            put_var(out, u64::from(s.count));
            out.extend_from_slice(&s.hash);
            out.extend_from_slice(&s.sig);
        }
        Record::Saved { doc, upto, seqs } => {
            put_head(out, KIND_SAVED);
            put_var(out, doc.0);
            put_upto(out, upto);
            put_seqs(out, seqs);
        }
        Record::Applied(ev) => {
            let at = out.len();
            encode_event(ev, out);
            // the fields of an event under its own kind (the head is the version byte, then the kind)
            out[at + 1] = KIND_APPLIED;
        }
        Record::Saving {
            doc,
            upto,
            hash,
            seqs,
            head,
            time_ms,
        } => {
            put_head(out, KIND_SAVING);
            put_var(out, doc.0);
            put_upto(out, upto);
            out.extend_from_slice(hash);
            put_seqs(out, seqs);
            put_git(out, head.as_ref());
            put_var(out, *time_ms);
        }
        Record::Base {
            doc,
            hash,
            path,
            head,
            time_ms,
        } => {
            put_head(out, KIND_BASE);
            put_var(out, doc.0);
            out.extend_from_slice(hash);
            put_binding(out, path.as_deref());
            put_git(out, head.as_ref());
            put_var(out, *time_ms);
        }
        Record::Step(s) => {
            put_head(out, KIND_STEP);
            encode_step(s, out);
        }
        Record::Text { doc, path, text } => {
            put_head(out, KIND_TEXT);
            put_var(out, doc.0);
            put_binding(out, path.as_deref());
            put_bytes(out, text);
        }
        Record::Whole(w) => {
            put_head(out, KIND_WHOLE);
            put_var(out, w.doc.0);
            put_binding(out, w.path.as_deref());
            out.push(u8::from(w.file.is_some()));
            out.extend_from_slice(w.file.as_ref().map_or(&[], |h| h.as_slice()));
            put_upto(out, &w.upto);
            put_seqs(out, &w.seqs);
            out.extend_from_slice(&w.hash);
            put_bytes(out, &w.text);
            put_git(out, w.head.as_ref());
            put_var(out, w.time_ms);
        }
        Record::Disk(record) => {
            let d = &record.disk;
            put_head(out, KIND_DISK);
            put_var(out, d.doc.0);
            put_binding(out, d.path.as_deref());
            out.push(u8::from(d.step.is_some()));
            if let Some(step) = &d.step {
                encode_step(step, out);
            }
            out.extend_from_slice(&d.file);
            put_edits(out, &d.edits);
            out.push(u8::from(d.clean));
            put_git(out, d.head.as_ref());
            put_var(out, d.time_ms);
            // last, and only when there is something to say: a record without it is read as before
            if let Some(git) = &record.git {
                out.push(u8::from(git.works));
                out.push(u8::from(git.index.is_some()));
                if let Some((len, secs, nanos)) = git.index {
                    put_var(out, len);
                    put_var(out, secs);
                    put_var(out, u64::from(nanos));
                }
            }
        }
        Record::End => put_head(out, KIND_END),
    }
}

/// The fields of an event before its op, which a step has too.
pub(crate) fn put_header(
    out: &mut Vec<u8>,
    id: &EventId,
    task: Option<TaskId>,
    time_ms: u64,
    parents: &Version,
) {
    put_id(out, id);
    match task {
        None => out.push(0),
        Some(t) => {
            out.push(1);
            put_var(out, t.0);
        }
    }
    put_var(out, time_ms);
    put_var(out, parents.0.len() as u64);
    for p in &parents.0 {
        if p.writer == id.writer {
            out.push(0);
        } else {
            out.push(1);
            out.extend_from_slice(&p.writer.0);
        }
        put_var(out, p.seq);
    }
}

fn encode_event(ev: &Event, out: &mut Vec<u8>) {
    put_head(out, KIND_EVENT);
    put_header(out, &ev.id, ev.task, ev.time_ms, &ev.parents);
    match &ev.op {
        Op::Insert { doc, pos, text } => {
            out.push(1);
            put_var(out, doc.0);
            put_var(out, *pos as u64);
            put_text(out, text);
        }
        Op::Delete {
            doc,
            pos,
            len,
            text,
        } => {
            out.push(2);
            put_var(out, doc.0);
            put_var(out, *pos as u64);
            put_var(out, *len as u64);
            put_text(out, text);
        }
        Op::Rename { from, to } => {
            out.push(3);
            put_path(out, from);
            put_path(out, to);
        }
        Op::Create { doc, path, bytes } => {
            out.push(4);
            put_var(out, doc.0);
            put_path(out, path);
            out.push(u8::from(*bytes));
        }
        Op::Remove { doc } => {
            out.push(5);
            put_var(out, doc.0);
        }
        Op::Redact { target } => {
            out.push(6);
            put_id(out, target);
        }
        Op::Conflict {
            doc,
            base,
            sides,
            lines,
        } => {
            out.push(7);
            put_var(out, doc.0);
            put_ids(out, &base.0);
            put_ids(out, &sides[0]);
            put_ids(out, &sides[1]);
            put_var(out, lines.start);
            put_var(out, lines.end);
        }
        Op::Resolve { conflict, keep } => {
            out.push(8);
            put_id(out, conflict);
            put_ids(out, keep);
        }
    }
}

pub(crate) struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, i: 0 }
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.i)?;
        self.i += 1;
        Some(v)
    }

    /// Take the next byte when it is BYTE.
    pub(crate) fn eat(&mut self, byte: u8) -> bool {
        let is = self.b.get(self.i) == Some(&byte);
        self.i += usize::from(is);
        is
    }

    pub(crate) fn var(&mut self) -> Option<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.u8()?;
            v |= u64::from(b & 0x7f).checked_shl(shift)?;
            if b & 0x80 == 0 {
                return Some(v);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }

    pub(crate) fn take(&mut self, n: usize) -> Option<&[u8]> {
        let end = self.i.checked_add(n)?;
        let s = self.b.get(self.i..end)?;
        self.i = end;
        Some(s)
    }

    fn writer(&mut self) -> Option<WriterId> {
        Some(WriterId(self.take(16)?.try_into().ok()?))
    }

    pub(crate) fn id(&mut self) -> Option<EventId> {
        let writer = self.writer()?;
        Some(EventId {
            writer,
            seq: self.var()?,
        })
    }

    fn upto(&mut self) -> Option<Option<EventId>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.id()?)),
            _ => None,
        }
    }

    fn seqs(&mut self) -> Option<Vec<(WriterId, u64)>> {
        let n = self.var()? as usize;
        let mut out = Vec::with_capacity(n.min(1 << 10));
        for _ in 0..n {
            out.push((self.writer()?, self.var()?));
        }
        Some(out)
    }

    fn ids(&mut self) -> Option<Vec<EventId>> {
        let n = self.var()? as usize;
        let mut v = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            v.push(self.id()?);
        }
        Some(v)
    }

    pub(crate) fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.var()? as usize;
        Some(self.take(n)?.to_vec())
    }

    pub(crate) fn text(&mut self, redacted: bool) -> Option<String> {
        let chars = self.var()? as usize;
        let b = self.bytes()?;
        if redacted {
            // the bytes are zeroed in place, so each char still has at least one byte
            if chars > b.len() {
                return None;
            }
            Some(std::iter::repeat_n(REDACTED, chars).collect())
        } else {
            let s = String::from_utf8(b).ok()?;
            (s.chars().count() == chars).then_some(s)
        }
    }

    pub(crate) fn path(&mut self) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(self.bytes()?)))
    }

    fn name(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(String::from_utf8(self.bytes()?).ok()?)),
            _ => None,
        }
    }

    /// The git head ([`put_git`]).
    pub(crate) fn git(&mut self) -> Option<Option<Head>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(Head {
                branch: self.name()?,
                commit: self.name()?,
            })),
            _ => None,
        }
    }

    /// A document's file ([`put_binding`]).
    fn binding(&mut self) -> Option<Option<PathBuf>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.path()?)),
            _ => None,
        }
    }

    /// The version, kind and flags; `Err` for a version this reader does not know.
    fn head(&mut self) -> Option<Result<(u8, u8), u64>> {
        let v = self.var()?;
        if v != u64::from(FORMAT_VERSION) {
            return Some(Err(v));
        }
        Some(Ok((self.u8()?, self.u8()?)))
    }

    /// The fields of an event before its op; leaves the reader at the op tag.
    pub(crate) fn event_header(&mut self) -> Option<(EventId, Option<TaskId>, u64, Version)> {
        let id = self.id()?;
        let task = match self.u8()? {
            0 => None,
            1 => Some(TaskId(self.var()?)),
            _ => return None,
        };
        let time = self.var()?;
        let n = self.var()? as usize;
        let mut parents = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let writer = match self.u8()? {
                0 => id.writer,
                1 => self.writer()?,
                _ => return None,
            };
            parents.push(EventId {
                writer,
                seq: self.var()?,
            });
        }
        Some((id, task, time, Version(parents)))
    }
}

fn bad(why: &str) -> villa::Error {
    villa::Error::invalid(format!("a stream record is not valid: {why}"))
}

/// Decodes one record's payload. Never panics: bytes that are no record are `Kind::Invalid`, and a payload of another
/// format version, which another version of the program reads, is `Kind::Unavailable`.
pub fn decode(payload: &[u8]) -> villa::Result<Record> {
    let mut r = Reader { b: payload, i: 0 };
    let (kind, flags) = match r.head() {
        None => return Err(bad("it is cut short")),
        Some(Err(v)) => {
            return Err(villa::Error::unavailable(format!(
                "a stream record has the format version {v}, and this reader knows {FORMAT_VERSION}"
            )));
        }
        Some(Ok(h)) => h,
    };
    decode_body(&mut r, kind, flags & FLAG_REDACTED != 0).ok_or_else(|| bad("a field is wrong"))
}

fn decode_body(r: &mut Reader<'_>, kind: u8, red: bool) -> Option<Record> {
    match kind {
        KIND_EVENT | KIND_APPLIED => {
            let (id, task, time_ms, parents) = r.event_header()?;
            let op = match r.u8()? {
                1 => Op::Insert {
                    doc: DocId(r.var()?),
                    pos: r.var()? as usize,
                    text: r.text(red)?,
                },
                2 => Op::Delete {
                    doc: DocId(r.var()?),
                    pos: r.var()? as usize,
                    len: r.var()? as usize,
                    text: r.text(red)?,
                },
                3 => Op::Rename {
                    from: r.path()?,
                    to: r.path()?,
                },
                4 => Op::Create {
                    doc: DocId(r.var()?),
                    path: r.path()?,
                    bytes: r.u8()? != 0,
                },
                5 => Op::Remove {
                    doc: DocId(r.var()?),
                },
                6 => Op::Redact { target: r.id()? },
                7 => Op::Conflict {
                    doc: DocId(r.var()?),
                    base: Version(r.ids()?),
                    sides: [r.ids()?, r.ids()?],
                    lines: {
                        let s = r.var()?;
                        s..r.var()?
                    },
                },
                8 => Op::Resolve {
                    conflict: r.id()?,
                    keep: r.ids()?,
                },
                _ => return None,
            };
            let ev = Event {
                id,
                parents,
                task,
                time_ms,
                op,
            };
            Some(if kind == KIND_APPLIED {
                Record::Applied(ev)
            } else {
                Record::Event(ev)
            })
        }
        KIND_SNAPSHOT => {
            let at = Version(r.ids()?);
            let n = r.var()? as usize;
            let mut docs = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                let d = DocId(r.var()?);
                let p = r.path()?;
                let b = r.u8()? != 0;
                docs.push((d, p, b, r.text(false)?));
            }
            Some(Record::Snapshot(Snapshot { at, docs }))
        }
        KIND_SEAL => Some(Record::Seal(Seal {
            first: r.id()?,
            count: u32::try_from(r.var()?).ok()?,
            hash: r.take(32)?.try_into().ok()?,
            sig: r.take(64)?.try_into().ok()?,
        })),
        KIND_SAVED => Some(Record::Saved {
            doc: DocId(r.var()?),
            upto: r.upto()?,
            seqs: r.seqs()?,
        }),
        KIND_SAVING => Some(Record::Saving {
            doc: DocId(r.var()?),
            upto: r.upto()?,
            hash: r.take(32)?.try_into().ok()?,
            seqs: r.seqs()?,
            head: r.git()?,
            time_ms: r.var()?,
        }),
        KIND_BASE => Some(Record::Base {
            doc: DocId(r.var()?),
            hash: r.take(32)?.try_into().ok()?,
            path: r.binding()?,
            head: r.git()?,
            time_ms: r.var()?,
        }),
        KIND_STEP => Some(Record::Step(decode_step(r)?)),
        KIND_TEXT => Some(Record::Text {
            doc: DocId(r.var()?),
            path: r.binding()?,
            text: r.bytes()?,
        }),
        KIND_WHOLE => Some(Record::Whole(Whole {
            doc: DocId(r.var()?),
            path: r.binding()?,
            file: match r.u8()? {
                0 => None,
                1 => Some(r.take(32)?.try_into().ok()?),
                _ => return None,
            },
            upto: r.upto()?,
            seqs: r.seqs()?,
            hash: r.take(32)?.try_into().ok()?,
            text: r.bytes()?,
            head: r.git()?,
            time_ms: r.var()?,
        })),
        KIND_DISK => {
            let disk = Disk {
                doc: DocId(r.var()?),
                path: r.binding()?,
                step: match r.u8()? {
                    0 => None,
                    1 => Some(decode_step(r)?),
                    _ => return None,
                },
                file: r.take(32)?.try_into().ok()?,
                edits: edits_of(r)?,
                clean: r.u8()? != 0,
                head: r.git()?,
                time_ms: r.var()?,
            };
            let git = if r.i < r.b.len() {
                let works = r.u8()? != 0;
                let index = match r.u8()? {
                    0 => None,
                    1 => Some((r.var()?, r.var()?, u32::try_from(r.var()?).ok()?)),
                    _ => return None,
                };
                Some(GitAtWork { works, index })
            } else {
                None
            };
            Some(Record::Disk(Box::new(DiskRecord { disk, git })))
        }
        KIND_END => Some(Record::End),
        _ => None,
    }
}

/// Zeroes the text bytes of the event payload in place and marks it redacted, so it decodes to the same number of
/// U+FFFD chars. `false` when the payload is no event with a text.
pub fn redact_payload(payload: &mut [u8]) -> bool {
    let Some(span) = text_span(payload) else {
        return false;
    };
    for b in &mut payload[span] {
        *b = 0;
    }
    // the flags byte follows the version varint and the kind byte
    let mut r = Reader { b: payload, i: 0 };
    if r.var().is_none() || r.u8().is_none() {
        return false;
    }
    let at = r.i;
    payload[at] |= FLAG_REDACTED;
    true
}

/// Where the text bytes of an event payload are (for redaction), if it has text.
pub fn text_span(payload: &[u8]) -> Option<Range<usize>> {
    let mut r = Reader { b: payload, i: 0 };
    let (kind, _) = r.head()?.ok()?;
    if kind != KIND_EVENT {
        return None;
    }
    r.event_header()?;
    match r.u8()? {
        1 => {
            r.var()?;
            r.var()?;
        }
        2 => {
            r.var()?;
            r.var()?;
            r.var()?;
        }
        _ => return None,
    }
    r.var()?;
    let n = r.var()? as usize;
    let end = r.i.checked_add(n)?;
    (end <= payload.len()).then_some(r.i..end)
}
