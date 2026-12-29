//! A text that the user deletes everywhere, in a document: its undo steps in memory, and its journal, whose saved changes
//! the history takes first (`skra::history`), so that one owner cleans them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use skra::{Aside, EventId, Journal, Settled, Start, WriterId};

use super::replay::{has, nothing};
use super::{Document, Slot, keep_in};
use crate::history::{UndoHits, UndoLook};
use crate::state::DocState;

/// What the journal of a document does.
enum HandOver {
    /// The file has all of the text.
    Saved(Arc<Journal>, Settled),
    /// The journal starts again with the text that is not saved.
    Unsaved(Arc<Journal>, Start),
}

impl Document {
    /// The undo steps, to look for a text in.
    pub fn undo_look(&self) -> UndoLook {
        UndoLook::new(&self.history, &self.buffer)
    }

    /// The undo steps that `hits` names go, and those below them. `older`: the older changes of the file had the text.
    pub fn forget_undo(&mut self, hits: &UndoHits, older: bool) {
        self.history.forget(hits, older);
        if older || !hits.is_empty() {
            // the texts that the file had before
            self.before = None;
            self.chosen = None;
        }
    }

    fn hand_over(&self) -> Option<HandOver> {
        let journal = self.journal_of_step()?;
        let text = self.buffer.rope().clone();
        let len = text.len();
        let text = Box::new(move || text.to_vec());
        if let (DocState::Clean { .. }, Some(hash)) = (&self.state, self.disk) {
            let settled = Settled {
                doc: self.id,
                path: self.binding.clone(),
                upto: self.last_journaled,
                seqs: self.seqs_list(),
                saved: self.last_journaled == self.point,
                hash,
                len,
                text,
            };
            return Some(HandOver::Saved(journal, settled));
        }
        let start = Start {
            doc: self.id,
            path: self.binding.clone(),
            file: self.disk,
            upto: self.last_journaled,
            seqs: self.seqs_list(),
            text,
            was: None,
        };
        Some(HandOver::Unsaved(journal, start))
    }
}

/// The history takes the saved changes that the journal of the document in `slot` has, and the journal keeps only the text
/// that is not saved. False when some of it could not be done now: the journal cannot be written, an edit came meanwhile,
/// or the journal has a text of the user that was set aside, and `aside` keeps it. It waits on the disk, with no lock
/// held.
pub fn hand_over_in<S: Slot>(b: &saman::Blocking, slot: &S, aside: Aside) -> villa::Result<bool> {
    if !slot.with(|d| Ok(d.has_journal()))? {
        let (root, path) = slot.with(|d| Ok((d.journal_root.clone(), d.binding.clone())))?;
        let (Some(root), Some(path)) = (root, path) else {
            return Ok(true);
        };
        let done = hand_over_closed(b, &root, &path, aside)?;
        // the look at the folder was before this: the first step looks again
        slot.with(|d| {
            d.probed(None);
            Ok(())
        })?;
        return Ok(done);
    }
    keep_in(b, slot)?;
    let space = slot.with(|d| Ok(d.space.clone()))?;
    let journal = {
        // no step comes between the text and the record of it
        let _turn = space.enter(b);
        match slot.with(|d| Ok(d.hand_over()))? {
            None => return Ok(false),
            Some(HandOver::Saved(journal, settled)) => Err((journal, settled)),
            Some(HandOver::Unsaved(journal, start)) => {
                journal.start_again(b, start)?;
                Ok(journal)
            }
        }
    };
    match journal {
        Ok(journal) => journal.hand_over_older(b, aside),
        Err((journal, settled)) => journal.hand_over(b, settled, aside),
    }
}

/// The events of the file `path` that no save wrote, as its journal under `root` has them: each writer with the number of
/// its first one. `since` is the first one that the document knows of. Its journals must be on the disk
/// (`mynd::DocStore::sync_journals`).
pub fn unsaved_typing(
    b: &saman::Blocking,
    root: &Path,
    path: &Path,
    since: Option<EventId>,
) -> villa::Result<Vec<(WriterId, u64)>> {
    let unsaved = Journal::read_unsaved(b, root, skra::doc_id_of(path), &|hash| {
        Ok(has(b, path, hash))
    })?;
    let mut first: BTreeMap<WriterId, u64> = BTreeMap::new();
    // the events before a whole text are in no record: then the last one of them says who typed
    let over = unsaved.over.as_ref().and_then(|o| o.upto);
    let events = unsaved.aside.iter().chain(&unsaved.events).map(|e| e.id);
    for id in events.chain(since).chain(over) {
        let at = first.entry(id.writer).or_insert(id.seq);
        *at = id.seq.min(*at);
    }
    Ok(first.into_iter().collect())
}

/// [`hand_over_in`] for the file `path`, which no document of this program has. False when it has text that is not saved,
/// or when someone has its journal open.
pub fn hand_over_closed(
    b: &saman::Blocking,
    root: &Path,
    path: &Path,
    aside: Aside,
) -> villa::Result<bool> {
    let id = skra::doc_id_of(path);
    if !eitri::fs::present(b, Journal::folder(root, id)) {
        return Ok(true);
    }
    let file_has = |hash: &[u8; 32]| Ok(has(b, path, hash));
    Journal::hand_over_left(b, (root, id), &file_has, &nothing, aside)
}
