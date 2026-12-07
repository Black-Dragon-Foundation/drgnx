//! A document: the text (a `vefr::Buffer`), the editor's journal of its edits, and the stream it belongs to once the hub
//! answers. It is live state held by the editor's document set; its restart story is the journal. It is not a store.
//!
//! An edit goes to the buffer and the journal, never to the hub (a journal append only queues the frame; the syncer
//! thread writes it). What others change comes back as remote events from the bus.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use skra::{DocId, Event, EventId, Journal, Op, StreamId, Version, WriterId};
use vefr::{Buffer, Edit, Stamp, WriterKey};

use crate::port::{ReqId, StreamPort, UndoScope};

/// The settings key a document's language is saved under (`Level::Document`).
pub const LANGUAGE_KEY: &str = "language";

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
}

impl Docs {
    pub fn new() -> Docs {
        Docs::default()
    }

    /// Adds a document (one open under the same id is replaced).
    pub fn insert(&mut self, doc: Document) {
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
}

pub struct Document {
    pub id: DocId,
    pub stream: Option<StreamId>,
    pub binding: Option<PathBuf>,
    pub language: LanguageId,
    pub read_only: bool,
    buffer: Buffer,
    journal: Option<Journal>,
    journal_root: Option<PathBuf>,
    version: Version,
    seqs: BTreeMap<WriterId, u64>,
    next_req: u64,
}

/// The document id of a file: a hash of its path, so the same file has the same id (and the same journal) after a
/// restart. The hub's stream assigns its own ids when the document joins one.
fn id_of(path: &Path) -> DocId {
    use std::os::unix::ffi::OsStrExt;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.as_os_str().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    DocId(h)
}

fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Document {
    /// Opens the file at the absolute path `path`: mapped, so a huge file costs no copy. It has no stream yet. A
    /// read-only document refuses edits and has no journal.
    pub fn open_file(path: &Path, read_only: bool) -> villa::Result<Document> {
        let buffer = Buffer::open_mapped(path)?;
        Ok(Document {
            id: id_of(path),
            stream: None,
            binding: Some(path.to_path_buf()),
            language: LanguageId::detect(path),
            read_only,
            buffer,
            journal: None,
            journal_root: None,
            version: Version::default(),
            seqs: BTreeMap::new(),
            next_req: 0,
        })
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
    pub fn sync_journal(&self) -> villa::Result<()> {
        match &self.journal {
            Some(j) => j.sync(),
            None => Ok(()),
        }
    }

    /// Saves the document's language as its document-level setting `language`.
    pub fn set_language(
        &mut self,
        settings: &skipan::Settings,
        language: LanguageId,
    ) -> villa::Result<()> {
        settings.set_scoped(
            LANGUAGE_KEY,
            Value::String(language.0.clone()),
            skipan::Level::Document,
            &self.id.0.to_string(),
        )?;
        self.language = language;
        Ok(())
    }

    fn next_stamp(&mut self, by: WriterId) -> Stamp {
        let seq = self.seqs.entry(by).or_insert(0);
        let s = Stamp {
            writer: WriterKey(by.0),
            seq: *seq,
        };
        *seq += 1;
        s
    }

    fn journal(&mut self) -> villa::Result<Option<&Journal>> {
        if self.journal.is_none()
            && let Some(root) = &self.journal_root
        {
            self.journal = Some(Journal::open(root, self.id)?);
        }
        Ok(self.journal.as_ref())
    }

    /// Applies `e` by writer `by`: to the buffer and, as events, to the journal. A replacement is two events (the
    /// delete, then the insert). Never calls the hub. `Refused` on a read-only document.
    pub fn edit(&mut self, by: WriterId, e: Edit) -> villa::Result<()> {
        if self.read_only {
            return Err(villa::Error::refused("This document is read-only."));
        }
        if e.del > 0 {
            self.edit_one(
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

    fn edit_one(&mut self, by: WriterId, e: Edit) -> villa::Result<()> {
        let stamp = self.next_stamp(by);
        let applied = self.buffer.apply(e, stamp)?;
        let id = EventId {
            writer: by,
            seq: stamp.seq,
        };
        let op = if applied.edit.del > 0 {
            Op::Delete {
                doc: self.id,
                pos: applied.edit.at,
                len: applied.edit.del,
                text: applied.deleted,
            }
        } else {
            Op::Insert {
                doc: self.id,
                pos: applied.edit.at,
                text: applied.edit.ins,
            }
        };
        let ev = Event {
            id,
            parents: std::mem::replace(&mut self.version, Version(vec![id])),
            task: None,
            time_ms: now_ms(),
            op,
        };
        if let Some(j) = self.journal()? {
            j.append(&ev)?;
        }
        Ok(())
    }

    /// Applies events from the bus: others' changes (positions are against this document's text now, as the hub
    /// sends them). Events of other documents are skipped. They are not journaled: the hub has them.
    pub fn apply_remote(&mut self, evs: &[Event]) -> villa::Result<()> {
        for ev in evs {
            let edit = match &ev.op {
                Op::Insert { doc, pos, text } if *doc == self.id => Edit {
                    at: *pos,
                    del: 0,
                    ins: text.clone(),
                },
                Op::Delete { doc, pos, len, .. } if *doc == self.id => Edit {
                    at: *pos,
                    del: *len,
                    ins: String::new(),
                },
                _ => continue,
            };
            let next = self.seqs.entry(ev.id.writer).or_insert(0);
            *next = (*next).max(ev.id.seq + 1);
            self.buffer.apply(
                edit,
                Stamp {
                    writer: WriterKey(ev.id.writer.0),
                    seq: ev.id.seq,
                },
            )?;
            self.version = Version(vec![ev.id]);
        }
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
