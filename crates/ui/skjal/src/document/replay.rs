//! The document after a restart: the text that the journal's unsaved steps stand on, with the steps on it.
//!
//! - The file has the text that the steps stand on: they are replayed on it.
//! - The file has another text, or is gone: the journal has the text itself (`skra::Record::Text`), so the user's text
//!   shows, and the document looks at the file as at any other time ([`Document::look`]): changes on other lines come in,
//!   and for the rest the user chooses.
//! - The steps take each other back: nothing is unsaved, and the file's text shows.
//! - A journal that does not say what text its events stand on: they are replayed on none, and stay in the journal. The
//!   file's text shows, then and at each later open: a journal that holds only set aside events gives no text of its own.

use std::path::{Path, PathBuf};

use skra::{Caret, DocId, Journal, Unsaved, Version, WriterId};
use vefr::Buffer;

use super::choice::Chosen;
use super::disk::{self, FileText, Found, OnDisk, Seen};
use super::{Document, Slot};
use crate::delta::Delta;
use crate::head::{head_of, with_git};
use crate::history::History;
use crate::state::{Conflict, DocEvent, DocState, ReadOnlyWhy, Unreadable};

/// A text and its hash.
type Text = (Buffer, [u8; 32]);

fn gone() -> villa::Error {
    villa::Error::not_found("This file is not there, and it has no text that is not saved.")
}

/// The text that the unsaved events stand on, as the journal has it: none when the journal does not say it.
fn journal_text(unsaved: &Unsaved) -> villa::Result<Option<Text>> {
    let Some(base) = unsaved.base else {
        return Ok(None);
    };
    Ok(unsaved.base_text()?.map(|text| (text, base)))
}

/// The text that the file had after the document took the first N of the texts that the journal says; with 0, the text that
/// the unsaved events stand on. None when the journal does not have it.
pub(super) fn taken_text(unsaved: &Unsaved, n: usize) -> villa::Result<Option<FileText>> {
    let (Some(taken), Some((mut buffer, base))) = (unsaved.disk.get(..n), journal_text(unsaved)?)
    else {
        return Ok(None);
    };
    for e in taken.iter().flat_map(|t| &t.edits) {
        let del = e.del.chars().count();
        if e.at + del > buffer.len_chars() {
            return Ok(None);
        }
        let edit = vefr::Edit {
            at: e.at,
            del,
            ins: e.ins.clone(),
        };
        let nobody = vefr::Stamp {
            writer: vefr::WriterKey([0; 16]),
            seq: 0,
        };
        buffer.apply(edit, nobody)?;
    }
    let hash = match (taken.last(), unsaved.over) {
        (Some(last), _) => last.file,
        (None, None) => base,
        // a journal that started again stands on the user's text, and not on the file's
        (None, Some(_)) => return Ok(None),
    };
    let is = skra::content_hash_of(buffer.rope().chunks()) == hash;
    Ok(is.then(|| FileText {
        text: buffer.rope().clone(),
        hash,
    }))
}

/// Whether the unsaved steps take each other back, also when the file got another text between them.
pub(super) fn nothing(unsaved: &Unsaved) -> bool {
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
    let mut edits = unsaved.events.iter().filter_map(skra::Event::edit);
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
pub(super) fn has(b: &saman::Blocking, path: &Path, hash: &[u8; 32]) -> bool {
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
        let Some(path) = binding else {
            let empty = Buffer::from_bytes(b"");
            let hash = skra::content_hash(b"");
            return restored(b, root, id, None, Some((empty, hash)), None, None);
        };
        let (buffer, git) = with_git(b, path, || Buffer::open_mapped(b, path));
        let buffer = buffer?;
        let hash = skra::content_hash_of(buffer.rope().chunks());
        buffer.rope().check()?;
        let found = Found::Text(FileText {
            text: buffer.rope().clone(),
            hash,
        });
        let now = OnDisk { found, git };
        restored(b, root, id, binding, Some((buffer, hash)), Some(&now), None)
    }

    /// [`Document::restore`] for the file `path` that the caller read: `now` is what it found. `NotFound` when the file has
    /// no text and nothing of it is unsaved either. A file with no unsaved text opens read only for the reason `ro`.
    pub fn restore_text(
        b: &saman::Blocking,
        root: &Path,
        path: &Path,
        now: &OnDisk,
        ro: Option<ReadOnlyWhy>,
    ) -> villa::Result<Document> {
        let text = match &now.found {
            Found::Text(t) => Some((Buffer::from_rope(t.text.clone()), t.hash)),
            Found::Gone | Found::Unreadable { .. } => None,
        };
        let id = skra::doc_id_of(path);
        let d = restored(b, root, id, Some(path), text, Some(now), ro)?;
        let own = Own(std::cell::RefCell::new(d));
        // one that cannot come back now stays in the list of the kept texts
        drop(gave_back(b, root, &own));
        Ok(own.0.into_inner())
    }

    /// The cursors that the last unsaved step left, for the view that shows the document first after a restart.
    pub fn restored_carets(&self) -> &[Caret] {
        &self.carets
    }

    /// The undo steps of what was saved of `binding`, from its history: `text` is the hash of the text that they end
    /// at, which the document has now. A history that cannot be read gives none, and the document opens all the same.
    fn older(&mut self, b: &saman::Blocking, root: &Path, binding: Option<&Path>, text: [u8; 32]) {
        let Some(read) = binding.and_then(|p| skra::history::read_for(b, root, p)) else {
            return;
        };
        let Ok((entries, gone)) = read else {
            return;
        };
        let head = self
            .head
            .as_ref()
            .and_then(|h| h.branch.clone().or_else(|| h.commit.clone()));
        let was_saved = self.saved_node.is_some();
        self.history = History::older(&entries, gone, text, head.as_deref());
        if was_saved {
            self.saved_node = Some(self.history.node());
        }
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

    /// The state after a restart that found unsaved events, or an unsaved text. With events that are in no text, the user
    /// chooses whatever the file has (`now`).
    fn found(&mut self, unsaved: &Unsaved, now: Option<&OnDisk>) -> villa::Result<()> {
        let first = unsaved.aside.first().or(unsaved.events.first());
        let outside = now.map(|now| match &now.found {
            Found::Text(t) => {
                self.seen = Some(Seen::of(now));
                Conflict::DiskChanged { hash: t.hash }
            }
            _ => Conflict::Gone,
        });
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

/// A document that nobody else has.
struct Own(std::cell::RefCell<Document>);

impl Slot for Own {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R> {
        f(&mut self.0.borrow_mut())
    }
}

/// The text that is kept under `root` until git has the branch of the document `own` again comes back into it.
fn gave_back(b: &saman::Blocking, root: &Path, own: &Own) -> villa::Result<()> {
    let Some((path, head)) = own.with(|d| Ok(d.waits_for()))? else {
        return Ok(());
    };
    let Some((id, kept)) = disk::waiting(b, root, &path, &head)? else {
        return Ok(());
    };
    let Some(giving) = own.with(|d| Ok(d.giving_back(kept)))? else {
        return Ok(());
    };
    if disk::give_back_in(b, own, WriterId::new_run(b)?, giving.run()?)? {
        own.with(|d| d.sync_journal(b))?;
        skra::KeptText::came_back(b, root, &id)?;
    }
    Ok(())
}
/// The document `d` of a start looks at what its file has.
fn looked(b: &saman::Blocking, d: Document, now: &OnDisk) -> villa::Result<Document> {
    let own = Own(std::cell::RefCell::new(d));
    // once more after a text that went out again: what the file has is then looked at on the new branch
    while let Some(merge) = own.with(|d| d.look(now))? {
        let hash = merge.file_hash();
        match merge.run() {
            Ok(merged) => {
                // a writer of its own: the numbers of this start's other documents are not known here
                let took = disk::take_in(b, &own, WriterId::new_run(b)?, merged)?;
                if took != disk::Took::LookAgain {
                    break;
                }
            }
            Err(e) if e.kind() == villa::Kind::Invalid => {
                let found = Found::Unreadable {
                    why: Unreadable::NotText,
                    hash: Some(hash),
                };
                let git = now.git.clone();
                own.with(|d| d.look(&OnDisk { found, git }))?;
                break;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(own.0.into_inner())
}

/// The document `id` over the file text `now` (none: the file has none) with what its journal holds. `at`: what the look at
/// the file found; none for an untitled document.
fn restored(
    b: &saman::Blocking,
    root: &Path,
    id: DocId,
    binding: Option<&Path>,
    mut now: Option<Text>,
    at: Option<&OnDisk>,
    ro: Option<ReadOnlyWhy>,
) -> villa::Result<Document> {
    let loaded = now.as_ref().map(|(_, hash)| *hash);
    let file = now.as_ref().map(|(buffer, _)| buffer.rope().clone());
    // a document of this journal that was closed a moment ago queued its last letters: they are read, not missed
    skra::flush_queued(b)?;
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
    let head = match at {
        Some(at) => at.git.as_ref().and_then(|g| g.head.clone()),
        None => binding.and_then(|p| head_of(b, p)),
    };
    let fresh = |(buffer, hash): Text, ro: Option<ReadOnlyWhy>| {
        let mut d = Document::over(id, binding, buffer, ro, Some(hash));
        d.journal_root = Some(root.to_path_buf());
        d.head.clone_from(&head);
        d.knows(&unsaved);
        d
    };
    if clean {
        let mut d = fresh(now.ok_or_else(gone)?, ro);
        if let Some(hash) = loaded {
            d.older(b, root, binding, hash);
        }
        if !d.read_only() {
            // a folder that cannot be looked at now is looked at when the journal opens
            d.probe = Journal::probe(b, root, id).unwrap_or_default();
        }
        return Ok(d);
    }
    // what the file had when the document last read or wrote it, when that is not the text that the steps stand on
    let taken = unsaved.disk.last().map(|t| t.file);
    let proved = loaded.is_some() && unsaved.base == loaded && taken.is_none();
    // only events that are set aside: the journal holds no text of the user to show in place of the file's
    let nothing_on_it = unsaved.events.is_empty() && unsaved.over.is_none() && taken.is_none();
    let stands = if proved {
        now.take()
    } else if nothing_on_it && now.is_some() {
        None
    } else {
        journal_text(&unsaved)?
    };
    let Some(stands) = stands else {
        // nothing to replay, or no text to replay it on: what is typed next stands on the file's text, and the journal's open writes that,
        // which sets the events before it aside for good
        let mut d = fresh(now.ok_or_else(gone)?, None);
        d.found(&unsaved, at)?;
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
        d.file = None;
        d.saved_node = None;
    }
    if taken.is_some() {
        d.disk = taken;
        d.file = taken_text(&unsaved, unsaved.disk.len())?.map(|f| f.text);
        d.saved_node = None;
        d.chosen = Chosen::of_journal(&unsaved)?;
        // a crash between the two writes of git: the look below takes its lines out again when `HEAD` moved
        if let Some(seen) = unsaved.disk.last().and_then(|t| t.git)
            && let Some(file) = taken_text(&unsaved, unsaved.disk.len() - 1)?
        {
            d.before = Some(disk::Before::of_journal(file, unsaved.head.clone(), seen));
        }
    }
    if loaded.is_some() && d.disk == loaded {
        d.file = file;
    }
    d.older(b, root, binding, base);
    let start = d.history.node();
    d.replay(&unsaved)?;
    // every step was taken back, also when the file got another text meanwhile
    let back = d.history.node() == start && taken.is_none()
        || taken.is_some_and(|file| skra::content_hash_of(d.buffer.rope().chunks()) == file);
    if back && unsaved.aside.is_empty() && !proved && unsaved.over.is_none() {
        // the text is the file's, whatever that is now
        let mut d = fresh(now.ok_or_else(gone)?, ro);
        d.owed = d.last_journaled.map(|upto| (upto, taken.unwrap_or(base)));
        return Ok(d);
    }
    let some = !back || !unsaved.aside.is_empty() || unsaved.over.is_some();
    if some {
        d.found(&unsaved, at.filter(|_| !unsaved.aside.is_empty()))?;
    } else {
        d.head = head;
    }
    // opened now, not at the first edit: a save job takes the handle (`save_job` cannot open it), and the replayed steps
    // still need their save point
    d.open_journal(b)?;
    match at {
        Some(now) if some && unsaved.aside.is_empty() => looked(b, d, now),
        _ => Ok(d),
    }
}
