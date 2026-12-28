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

/// Whether the unsaved steps take each other back.
fn nothing(unsaved: &Unsaved) -> bool {
    let mut history = History::default();
    each(unsaved, |step| match step {
        Ok(step) => history.record(step, None),
        Err(ev) => history.others(&Delta::of_op(&ev.op)),
    });
    unsaved.aside.is_empty() && history.node() == 0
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

/// The files that have text that is not saved, by the journals under `root`: for the marks of a start, before any of
/// them is open. A journal that another process writes is that process's, and is not named.
pub fn unsaved_files(b: &saman::Blocking, root: &Path) -> villa::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for id in Journal::documents(b, root)? {
        if Journal::held_elsewhere(b, root, id)? {
            continue;
        }
        let first = Journal::read_unsaved(b, root, id, &|_| Ok(false))?;
        let Some(path) = first.path.filter(|_| !first.events.is_empty()) else {
            continue;
        };
        // a save that reached the file with no save point after it: the file says so
        let unsaved = Journal::read_unsaved(b, root, id, &|hash| {
            Ok(eitri::fs::read(b, &path).is_ok_and(|now| skra::content_hash(&now) == *hash))
        })?;
        if !unsaved.events.is_empty() && !nothing(&unsaved) {
            out.push(path);
        }
    }
    Ok(out)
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
                    self.history.record(step, None);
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
        self.last_journaled = unsaved.events.last().or(unsaved.aside.last()).map(|e| e.id);
    }

    /// The state after a restart that found unsaved events.
    fn found(&mut self, unsaved: &Unsaved, outside: Option<Option<[u8; 32]>>) -> villa::Result<()> {
        let first = unsaved.aside.first().or(unsaved.events.first());
        self.state = DocState::Opening {
            path: self.binding.clone(),
        };
        self.transition(DocEvent::Restored {
            unsaved: first.map(|e| e.id),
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
    let unsaved = Journal::read_unsaved(b, root, id, &|hash| {
        Ok(binding.is_some() && Some(*hash) == loaded)
    })?;
    if let Some(upto) = unsaved.resolved {
        // a save reached the file and the crash came before its save point: the point is written now, before anything
        // else is, so the saved events are not set aside
        let seqs: Vec<(WriterId, u64)> = unsaved.seqs.iter().map(|(w, n)| (*w, *n)).collect();
        let j = Journal::open(b, root, id)?;
        j.mark_saved(b, id, upto, seqs)?;
        j.sync(b)?;
    }
    let over = |(buffer, hash): Text, ro: Option<ReadOnlyWhy>| {
        let mut d = Document::over(id, binding, buffer, ro, Some(hash));
        d.journal_root = Some(root.to_path_buf());
        d.knows(&unsaved);
        d
    };
    if unsaved.events.is_empty() && unsaved.aside.is_empty() {
        return Ok(over(now.ok_or_else(gone)?, ro));
    }
    let proved = loaded.is_some() && unsaved.base == loaded;
    let stands = if proved {
        now.take()
    } else {
        journal_text(&unsaved)?
    };
    let Some(stands) = stands else {
        // no text to replay them on: what is typed next stands on the file's text, and the journal's open writes that,
        // which sets the events before it aside for good
        let mut d = over(now.ok_or_else(gone)?, None);
        d.found(&unsaved, Some(loaded))?;
        d.open_journal(b)?;
        return Ok(d);
    };
    let base = stands.1;
    let mut d = over(stands, None);
    d.base = None;
    d.replay(&unsaved)?;
    if d.history.node() == 0 && unsaved.aside.is_empty() && !proved {
        // every step was taken back: the text is the file's, whatever that is now
        let mut d = over(now.ok_or_else(gone)?, ro);
        d.owed = d.last_journaled.map(|upto| (upto, base));
        return Ok(d);
    }
    if d.history.node() != 0 || !unsaved.aside.is_empty() {
        let conflict = !proved || !unsaved.aside.is_empty();
        d.found(&unsaved, conflict.then_some(loaded))?;
    }
    // opened now, not at the first edit: a save job takes the handle (`save_job` cannot open it), and the replayed steps
    // still need their save point
    d.open_journal(b)?;
    Ok(d)
}
