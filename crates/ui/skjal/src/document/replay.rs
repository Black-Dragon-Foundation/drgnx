//! The document after a restart: the text that the journal's unsaved steps stand on, with the steps on it.
//!
//! - The file has the text that the steps stand on: they are replayed on it.
//! - The file has another text, or is gone: the journal has the text itself (`skra::Record::Text`), so the user's text
//!   shows, and the document is in conflict with the file.
//! - The steps take each other back: nothing is unsaved, and the file's text shows.
//! - A journal that does not say what text its events stand on: they are replayed on none, and stay in the journal.

use std::path::{Path, PathBuf};

use skra::{Caret, DocId, Journal, Unsaved, Version, WriterId};
use vefr::Buffer;

use super::Document;
use crate::delta::Delta;
use crate::history::History;
use crate::state::{DocEvent, DocState, ReadOnlyWhy};

/// A text and its hash.
type Text = (Buffer, [u8; 32]);

fn gone() -> villa::Error {
    villa::Error::not_found("This file is not there, and it has no text that is not saved.")
}

/// The text that the unsaved events stand on, as the journal has it: none when the journal does not say it.
fn journal_text(unsaved: &Unsaved) -> villa::Result<Option<Text>> {
    let (Some(text), Some(base)) = (&unsaved.text, unsaved.base) else {
        return Ok(None);
    };
    let mut buffer = Buffer::from_bytes(text);
    for ev in &unsaved.since {
        if let Some((edit, stamp)) = super::edit_of(ev) {
            buffer.apply(edit, stamp)?;
        }
    }
    let is_base = skra::content_hash_of(buffer.rope().chunks()) == base;
    Ok(is_base.then_some((buffer, base)))
}

/// Whether the unsaved steps take each other back, also when the file got another text between them.
fn nothing(unsaved: &Unsaved) -> bool {
    let mut history = History::default();
    each(unsaved, |step| match step {
        Ok(step) => take(&mut history, step, None),
        Err(ev) => history.others(&Delta::of_op(&ev.op)),
    });
    unsaved.aside.is_empty()
        && unsaved.over.is_none()
        && (history.node() == 0 || is_disk_text(unsaved))
}

/// Whether the unsaved steps make the last text that the document took from the file.
fn is_disk_text(unsaved: &Unsaved) -> bool {
    let (Some(disk), Ok(Some((mut buffer, _)))) = (unsaved.disk.last(), journal_text(unsaved))
    else {
        return false;
    };
    let mut edits = unsaved.events.iter().filter_map(super::edit_of);
    edits.all(|(edit, stamp)| buffer.apply(edit, stamp).is_ok())
        && skra::content_hash_of(buffer.rope().chunks()) == disk.file
}

/// A step of the journal goes into `history`: one that the disk made is nobody's to take back. `text`: the text after it.
fn take(history: &mut History, step: &skra::Step, text: Option<&Buffer>) {
    if step.made == skra::Made::Disk {
        history.others(&Delta::of_step(&step.edits));
    } else {
        history.record(step, None, text);
    }
}

/// Calls `f` with each unsaved step, and with each event that is of no step, in order.
fn each(unsaved: &Unsaved, mut f: impl FnMut(Result<&skra::Step, &skra::Event>)) {
    let mut i = 0;
    while let Some(ev) = unsaved.events.get(i) {
        match unsaved.steps.get(&ev.id) {
            Some(step) => {
                f(Ok(step));
                i += (step.count() as usize).max(1);
            }
            None => {
                f(Err(ev));
                i += 1;
            }
        }
    }
}

/// What the journals say at a start ([`unsaved_files`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// The files that have text that is not saved.
    pub files: Vec<PathBuf>,
    /// The files whose journal has some of their text although all of it is saved: [`forget_saved`] is for those that are
    /// private.
    pub saved: Vec<PathBuf>,
    /// The journals that cannot be read. They stay.
    pub unread: Vec<Unread>,
}

/// A journal that cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    /// The file that it names; none when no record of it that can be read does.
    pub path: Option<PathBuf>,
    /// The folder of the journal.
    pub folder: PathBuf,
    pub why: WhyUnread,
}

/// Why a journal cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhyUnread {
    /// A record in it is no record.
    Damaged,
    /// Another version of the program wrote it.
    OtherVersion,
    /// The read failed, in the system's words: it may work later.
    Failed(String),
}

impl WhyUnread {
    /// What the error E of a read of a journal says.
    pub fn of(e: &villa::Error) -> WhyUnread {
        match e.kind() {
            villa::Kind::Invalid => WhyUnread::Damaged,
            villa::Kind::Unavailable => WhyUnread::OtherVersion,
            _ => WhyUnread::Failed(e.message().to_owned()),
        }
    }
}

/// The files that have text that is not saved, by the journals under `root`: for the marks of a start, before any of
/// them is open. A journal that another process writes is that process's, and is not named. One that cannot be read
/// hides none of the others.
pub fn unsaved_files(b: &saman::Blocking, root: &Path) -> villa::Result<Kept> {
    let mut out = Kept::default();
    for id in Journal::documents(b, root)? {
        match unsaved_file(b, root, id) {
            Ok(Some((path, true))) => out.files.push(path),
            Ok(Some((path, false))) => out.saved.push(path),
            Ok(None) => {}
            Err(e) => out.unread.push(Unread {
                path: Journal::file_of(b, root, id),
                folder: Journal::folder(root, id),
                why: WhyUnread::of(&e),
            }),
        }
    }
    Ok(out)
}

/// Whether the file `path` has the text with the hash `hash`.
fn has(b: &saman::Blocking, path: &Path, hash: &[u8; 32]) -> bool {
    eitri::fs::read(b, path).is_ok_and(|now| skra::content_hash(&now) == *hash)
}

/// The file of the journal `id`, when the journal has some text of it, and whether that is text that is not saved.
fn unsaved_file(
    b: &saman::Blocking,
    root: &Path,
    id: DocId,
) -> villa::Result<Option<(PathBuf, bool)>> {
    if Journal::held_elsewhere(b, root, id)? {
        return Ok(None);
    }
    let first = Journal::read_unsaved(b, root, id, &|_| Ok(false))?;
    let some = !first.events.is_empty() || first.over.is_some();
    let Some(path) = first.path.filter(|_| first.has_text) else {
        return Ok(None);
    };
    if !some {
        return Ok(first.aside.is_empty().then_some((path, false)));
    }
    // a save that reached the file with no save point after it: the file says so
    let mut unsaved = Journal::read_unsaved(b, root, id, &|hash| Ok(has(b, &path, hash)))?;
    if unsaved.over.is_some() && unsaved.base.is_some_and(|base| has(b, &path, &base)) {
        unsaved.over = None;
    }
    let some = !unsaved.events.is_empty() || unsaved.over.is_some();
    let some = some && !nothing(&unsaved);
    Ok(Some((path, some)))
}

/// The journal of the file `path`, which nobody has open, keeps none of its text when all of it is saved. False when some
/// of it is not, or when the journal is open: then a later save asks again ([`Document::after_save`]).
pub fn forget_saved(b: &saman::Blocking, root: &Path, path: &Path) -> villa::Result<bool> {
    let id = skra::doc_id_of(path);
    Journal::forget_left(b, root, id, &|hash| Ok(has(b, path, hash)), &nothing)
}

impl Document {
    /// The document as it was before a restart: the file at BINDING (an empty text for an untitled document) with the
    /// steps made since its last save, from its journal under ROOT. No hub is asked. The rules are the module's.
    pub fn restore(
        b: &saman::Blocking,
        root: &Path,
        id: DocId,
        binding: Option<&Path>,
    ) -> villa::Result<Document> {
        let buffer = match binding {
            Some(p) => Buffer::open_mapped(b, p)?,
            None => Buffer::from_bytes(b""),
        };
        let hash = skra::content_hash_of(buffer.rope().chunks());
        buffer.rope().check()?;
        restored(b, root, id, binding, Some((buffer, hash)), None)
    }

    /// [`Document::restore`] for the file `path` that the caller read: `text` is its bytes, none when it is gone
    /// (`NotFound` when nothing of it is unsaved either). A file with no unsaved text opens read only for the reason `ro`.
    pub fn restore_text(
        b: &saman::Blocking,
        root: &Path,
        path: &Path,
        text: Option<&[u8]>,
        ro: Option<ReadOnlyWhy>,
    ) -> villa::Result<Document> {
        let now = text.map(|t| (Buffer::from_bytes(t), skra::content_hash(t)));
        restored(b, root, skra::doc_id_of(path), Some(path), now, ro)
    }

    /// The cursors that the last unsaved step left, for the view that shows the document first after a restart.
    pub fn restored_carets(&self) -> &[Caret] {
        &self.carets
    }

    /// The document takes the unsaved steps, in order. The journal has them already.
    fn replay(&mut self, unsaved: &Unsaved) -> villa::Result<()> {
        let mut done = Ok(());
        each(unsaved, |step| {
            if done.is_err() {
                return;
            }
            done = match step {
                Ok(step) => self.apply_step(step).map(|()| {
                    take(&mut self.history, step, Some(&self.buffer));
                    self.version = Version(vec![step.last()]);
                    self.carets.clone_from(&step.after);
                }),
                Err(ev) => self.apply_event(ev).map(|()| {
                    self.history.others(&Delta::of_op(&ev.op));
                    self.carets.clear();
                }),
            };
        });
        done
    }

    /// The numbers and the events of the journal are this document's: no number is drawn twice, and what the hub sends
    /// back is not taken again.
    fn knows(&mut self, unsaved: &Unsaved) {
        for (w, n) in &unsaved.seqs {
            self.space.raise(*w, *n);
            self.writers.insert(*w);
        }
        for ev in unsaved.aside.iter().chain(&unsaved.events) {
            self.had.add(ev.id);
        }
        let over = unsaved.over.and_then(|o| o.upto);
        let last = unsaved.events.last().map(|e| e.id).or(over);
        self.last_journaled = last.or(unsaved.aside.last().map(|e| e.id));
    }

    /// The state after a restart that found unsaved events, or an unsaved text.
    fn found(&mut self, unsaved: &Unsaved, outside: Option<Option<[u8; 32]>>) -> villa::Result<()> {
        let first = unsaved.aside.first().or(unsaved.events.first());
        // "Keep mine" is about this text of the file
        self.seen = outside;
        self.state = DocState::Opening {
            path: self.binding.clone(),
        };
        self.transition(DocEvent::Restored {
            unsaved: first.map(|e| e.id).or(self.last_journaled),
            outside,
        })
        .map(|_| ())
    }
}

/// The document `id` over the file text `now` (none: the file is gone) with what its journal holds.
fn restored(
    b: &saman::Blocking,
    root: &Path,
    id: DocId,
    binding: Option<&Path>,
    mut now: Option<Text>,
    ro: Option<ReadOnlyWhy>,
) -> villa::Result<Document> {
    let loaded = now.as_ref().map(|(_, hash)| *hash);
    let mut unsaved = Journal::read_unsaved(b, root, id, &|hash| {
        Ok(binding.is_some() && Some(*hash) == loaded)
    })?;
    if unsaved.over.is_some() && unsaved.base == loaded {
        // the text that the journal started again with is the file's
        unsaved.over = None;
    }
    if let Some(upto) = unsaved.resolved {
        // a save reached the file and the crash came before its save point: the point is written now, before anything
        // else is, so the saved events are not set aside. A journal that takes nothing now is asked again at the next open
        let seqs: Vec<(WriterId, u64)> = unsaved.seqs.iter().map(|(w, n)| (*w, *n)).collect();
        let point = Journal::open(b, root, id).and_then(|j| {
            j.mark_saved(b, id, upto, seqs)?;
            j.sync(b)
        });
        drop(point);
    }
    let clean = unsaved.events.is_empty() && unsaved.aside.is_empty() && unsaved.over.is_none();
    let head = binding.and_then(|p| crate::head::head_of(b, p));
    let fresh = |(buffer, hash): Text, ro: Option<ReadOnlyWhy>| {
        let mut d = Document::over(id, binding, buffer, ro, Some(hash));
        d.journal_root = Some(root.to_path_buf());
        d.head.clone_from(&head);
        d.knows(&unsaved);
        d
    };
    if clean {
        let mut d = fresh(now.ok_or_else(gone)?, ro);
        if !d.read_only() {
            // a folder that cannot be looked at now is looked at when the journal opens
            d.probe = Journal::probe(b, root, id).unwrap_or_default();
        }
        return Ok(d);
    }
    // what the file had when the document last read or wrote it, when that is not the text that the steps stand on
    let taken = unsaved.disk.last().map(|t| t.file);
    let proved = loaded.is_some() && unsaved.base == loaded && taken.is_none();
    let stands = if proved {
        now.take()
    } else {
        journal_text(&unsaved)?
    };
    let Some(stands) = stands else {
        // no text to replay them on: what is typed next stands on the file's text, and the journal's open writes that,
        // which sets the events before it aside for good
        let mut d = fresh(now.ok_or_else(gone)?, None);
        d.found(&unsaved, Some(loaded))?;
        d.open_journal(b)?;
        return Ok(d);
    };
    let base = stands.1;
    let mut d = fresh(stands, None);
    d.base = None;
    d.head.clone_from(&unsaved.head);
    if let Some(over) = unsaved.over {
        // the text itself is not saved: undo does not bring the file's back
        d.disk = over.file.filter(|_| binding.is_some());
        d.saved_node = None;
    }
    if taken.is_some() {
        d.disk = taken;
    }
    d.replay(&unsaved)?;
    // every step was taken back, also when the file got another text meanwhile
    let back = d.history.node() == 0
        || taken.is_some_and(|file| skra::content_hash_of(d.buffer.rope().chunks()) == file);
    if back && unsaved.aside.is_empty() && !proved && unsaved.over.is_none() {
        // the text is the file's, whatever that is now
        let mut d = fresh(now.ok_or_else(gone)?, ro);
        d.owed = d.last_journaled.map(|upto| (upto, taken.unwrap_or(base)));
        return Ok(d);
    }
    if d.history.node() != 0 || !unsaved.aside.is_empty() || unsaved.over.is_some() {
        let same = match unsaved.over {
            Some(over) => binding.is_none() || over.file == loaded,
            None => proved || taken.is_some() && taken == loaded,
        };
        let conflict = !same || !unsaved.aside.is_empty();
        d.found(&unsaved, conflict.then_some(loaded))?;
    }
    // opened now, not at the first edit: a save job takes the handle (`save_job` cannot open it), and the replayed steps
    // still need their save point
    d.open_journal(b)?;
    Ok(d)
}
