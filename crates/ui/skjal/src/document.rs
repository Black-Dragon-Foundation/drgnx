//! A document: the text (a `vefr::Buffer`), the editor's journal of its edits, and the stream it belongs to once the hub
//! answers. It is live state held by the editor's document set; its restart story is the journal. It is not a store.
//!
//! An edit goes to the buffer and the journal, never to the hub (a journal append only queues the frame; the syncer
//! thread writes it). What others change comes back as remote events from the bus.
//!
//! What one key press (or one call) changes is one **step** ([`NewStep`]): one record of the journal, one undo step or a
//! part of one. An undo is a step too, made here with no hub: what it takes back is the document's history's
//! (`history.rs`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use skra::history::MASK;
use skra::{Caret, DocId, Event, EventId, Head, Journal, JournalPos, Keep, Made, Probe};
use skra::{Settled, Step, StepEdit, StepKind, StreamId, Trouble, Version, WriterId};
use vefr::{Buffer, Edit, Rope, Stamp, WriterKey};

use crate::delta::Delta;
use crate::history::{Grow, History, Way, Whose};
use crate::port::StreamPort;
use crate::seq::SeqSpace;
use crate::state::{Conflict, DocEvent, DocState, ReadOnlyWhy};

mod choice;
mod disk;
mod forget;
mod moves;
mod replay;

pub use choice::KEEP_MINE;
pub use disk::{
    CameLines, FileText, Found, Given, Giving, Keeping, Merge, Merged, OnDisk, StagedDisk, Took,
    give_back_in, keep_mine_in, take_in, waiting,
};
pub use forget::{hand_over_closed, hand_over_in, unsaved_typing};
pub use replay::{Kept, Unread, WhyUnread, forget_saved, unsaved_files};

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

/// The columns of a tab of a document that no setting changed.
const TAB: u32 = 4;

/// The editor's document set: the one owner of the open documents.
#[derive(Default)]
pub struct Docs {
    docs: BTreeMap<DocId, Document>,
    space: SeqSpace,
    /// The width of a tab of each document of the set; none: the width of a new document.
    tab: Option<u32>,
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
        if let Some(tab) = self.tab {
            doc.tab = tab;
        }
        let before = self.docs.remove(&doc.id);
        if let Some(before) = &before {
            doc.follow(before);
        }
        self.docs.insert(doc.id, doc);
        before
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

    /// Each document of the set, and each one that comes in later, has tabs of TAB columns.
    pub fn set_tab(&mut self, tab: u32) {
        self.tab = Some(tab);
        for doc in self.docs.values_mut() {
            doc.tab = tab;
        }
    }

    /// Each document has tabs of as many columns as TAB_OF says of its file; whether one changed.
    pub fn retab(&mut self, tab_of: impl Fn(Option<&Path>) -> u32) -> bool {
        let mut changed = false;
        for doc in self.docs.values_mut() {
            let tab = tab_of(doc.binding.as_deref());
            changed |= std::mem::replace(&mut doc.tab, tab) != tab;
        }
        changed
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
    /// The columns of a tab.
    tab: u32,
    /// What the project's `.editorconfig` says of this file's indent ([`Document::declare`]).
    declared: crate::Declared,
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
    /// The text the journal's next events stand on, and its hash, when the journal does not say it yet: written as `Base`
    /// and `Text` records before the next step.
    base: Option<([u8; 32], Rope)>,
    /// What the file held as this document last saw another text in it: a refused save, or a look ([`Document::look`]).
    /// `KeepMine` takes it as `disk`.
    seen: Option<disk::Seen>,
    /// The text with the hash `disk`: what a merge starts from. None when only the hash is known.
    file: Option<Rope>,
    /// The text that a save is writing.
    saving: Option<Rope>,
    /// What the file's text was before the last change of it came in.
    before: Option<disk::Before>,
    /// The user's last "Keep mine" since the last save, for an undo of it.
    chosen: Option<choice::Chosen>,
    /// The lines that came in from the disk beside unsaved text, until the user has been there.
    came: Vec<disk::Came>,
    /// The writers that have edited this document (the numbers are the space's).
    writers: BTreeSet<WriterId>,
    /// The events the document has, by number: what the hub sends back is not applied again.
    had: Had,
    /// The hash of the text that the file had when this document last read or wrote it: what a save expects the file to
    /// hold. None: no file yet, or one that is only shown.
    disk: Option<[u8; 32]>,
    /// The event that the last save point reached.
    point: Option<EventId>,
    /// The journal's steps since the last save point that take each other back, over the text with this hash, when the
    /// document shows another text by now: they get a save point before the next `Base`, or it would set them aside.
    owed: Option<(EventId, [u8; 32])>,
    history: History,
    /// The history's number of the text that the file has, and of the text that a save is writing.
    saved_node: Option<u64>,
    /// When the step of the last undo or redo was made, when that was before this start.
    undone_old: Option<u64>,
    saving_node: Option<u64>,
    /// The cursors that a restart found ([`Document::restored_carets`]).
    carets: Vec<Caret>,
    /// A step was made that no journal has: the journal starts again with the whole text before the next one.
    unkept: bool,
    /// Why the journal could not be opened the last time.
    trouble: Option<Trouble>,
    /// What the read of the file found in the journal's folder: with it the journal opens with no wait.
    probe: Option<Probe>,
    /// The git head that the text of the file was read or saved at.
    head: Option<Head>,
    /// Where in the file the text begins: not at its start for a part of a large file.
    begins: Begins,
}

/// The place in its file where the text of a document begins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Begins {
    pub line: usize,
    pub byte: u64,
}

/// The numbers of each writer's events that a document has, as runs of numbers: a writer's events of one document have
/// gaps, and an event may come before an earlier one.
#[derive(Clone, Debug, Default)]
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
    /// How many times the journal had started again when the job took its text.
    starts: u32,
}

impl SaveJob {
    /// On the worker: hashes the bytes, queues the `Saving` record (the intent, with the hash) and waits until it is on disk,
    /// writes the file with the safe write (`eitri::safe`: atomic, the mode is kept, and refused when the file holds another
    /// text than the document read), then queues the `Saved` record, the save point at the event the text reached.
    /// What the journal keeps after that is the document's to say ([`Document::after_save`]).
    ///
    /// A save never depends on the journal: the file is written also when the journal cannot be, and what the journal did
    /// not take is in the receipt ([`SaveReceipt::unkept`]).
    pub fn run(self, b: &saman::Blocking) -> Result<SaveReceipt, SaveFailed> {
        let hash = skra::content_hash(&self.bytes);
        let head = crate::head::head_of(b, &self.path);
        let mut said = false;
        if let Some(j) = &self.journal {
            j.at_head(head.clone());
            said = j
                .saving(self.doc, self.upto, hash, self.seqs.clone())
                .and_then(|seg| seg.sync(b))
                .is_ok();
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
            // a text that reached the path with an error may not be on the disk yet: it gets no save point
            Err(refused) => {
                return Err(SaveFailed {
                    found: Some(refused.found),
                    gone: self.expected.is_some() && is_gone(&refused.why),
                    written: refused.written,
                    why: words_of(&refused.why),
                    error: Box::new(refused.into()),
                });
            }
        };
        // the file has the text: nothing after this fails the save
        let unkept = self.journal.map_or(Ok(()), |j| {
            let what = (self.doc, self.upto, hash);
            j.save_reached(b, what, self.seqs, (self.starts, said))
        });
        Ok(SaveReceipt {
            doc: self.doc,
            upto: self.upto,
            hash,
            head,
            kept,
            unkept: unkept.err(),
        })
    }
}

/// Whether WHY says that the file is not there, or its folder.
fn is_gone(why: &eitri::safe::Why) -> bool {
    use eitri::safe::Why;
    matches!(why, Why::Gone | Why::Io(std::io::ErrorKind::NotFound))
}
/// The usual reasons of a write that failed, WHY, in words that go on a sentence; none for another one.
fn words_of(why: &eitri::safe::Why) -> Option<&'static str> {
    use eitri::safe::Why;
    use std::io::ErrorKind as E;
    match why {
        Why::Io(E::StorageFull | E::QuotaExceeded) => Some("the disk is full"),
        Why::Io(E::PermissionDenied) => Some("you do not have the permission to write it"),
        Why::Io(E::ReadOnlyFilesystem) => Some("the disk is read only"),
        Why::OpenForWriting => Some("another program has it open to write"),
        _ => None,
    }
}

/// A save that did not come to its end.
#[derive(Debug)]
pub struct SaveFailed {
    pub error: Box<villa::Error>,
    /// The reason in a few words, when it is a usual one.
    pub why: Option<&'static str>,
    /// The text at the path as the safe write left it (none inside: no file); none when the write was not tried.
    pub found: Option<Option<[u8; 32]>>,
    /// The document's file was there before, and it is not there now.
    pub gone: bool,
    /// The new text is at the path, and the write did not end.
    pub written: bool,
}

impl From<villa::Error> for SaveFailed {
    fn from(error: villa::Error) -> SaveFailed {
        SaveFailed {
            error: Box::new(error),
            why: None,
            found: None,
            gone: false,
            written: false,
        }
    }
}

impl std::fmt::Display for SaveFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

/// What a finished [`SaveJob`] gives: the proof that the file is written.
/// [`Document::saved`] takes it. It has no public constructor.
#[derive(Debug)]
pub struct SaveReceipt {
    doc: DocId,
    upto: Option<EventId>,
    /// The hash of the text that is in the file now.
    hash: [u8; 32],
    head: Option<Head>,
    /// The files that hold a text which the save set aside ([`eitri::safe::Done::kept`]).
    kept: Vec<PathBuf>,
    unkept: Option<villa::Error>,
}

impl SaveReceipt {
    /// The files that hold a text which the save set aside: what the user is told of.
    pub fn kept(&self) -> &[PathBuf] {
        &self.kept
    }

    /// Why the journal has no save point of this save, or keeps segments that it no longer needs: for a log. The file is
    /// written.
    pub fn unkept(&self) -> Option<&villa::Error> {
        self.unkept.as_ref()
    }
}

/// What is left to do in the journal of a document whose file has all of its text ([`Document::after_save`]): it holds no
/// document, so it runs on any thread.
pub struct AfterSave {
    journal: Arc<Journal>,
    settled: Settled,
}

impl AfterSave {
    /// Which text it is of: the last event of the document, and the hash of the file. A word on the file that was asked
    /// for another text is none for this one.
    pub fn text(&self) -> (Option<EventId>, [u8; 32]) {
        (self.settled.upto, self.settled.hash)
    }

    /// Keeps of the text what `keep` says and drops the segments that nobody needs: of a normal file, those that the hub
    /// has `taken` (none: no hub reads them). False when nothing was done, also because an edit came since.
    pub fn run(
        self,
        b: &saman::Blocking,
        keep: Keep,
        taken: Option<JournalPos>,
    ) -> villa::Result<bool> {
        let all = JournalPos {
            segment: u32::MAX,
            offset: 0,
        };
        self.journal
            .settle(b, self.settled, keep, taken.unwrap_or(all))
    }
}

/// What opens a document's journal ([`Document::journal_plan`]): it holds no document, so it runs with no lock held.
pub struct JournalPlan {
    root: PathBuf,
    id: DocId,
    space: SeqSpace,
    /// The journal, when it is open and only does not say yet what the next events stand on.
    journal: Option<Arc<Journal>>,
    owed: Option<(EventId, [u8; 32])>,
    base: Option<([u8; 32], Rope)>,
    path: Option<PathBuf>,
    head: Option<Head>,
    probe: Option<Probe>,
    /// The journal does not have every step: it starts again with the whole text.
    again: Option<skra::Start>,
}

impl JournalPlan {
    /// Opens the journal and writes what the next events stand on. The numbers start above every journal under the root,
    /// also of the documents this process has not opened. A document that was read with [`Document::restore_text`] opens it
    /// with no wait: the disk's part is the journal's thread's.
    pub fn open(self, b: &saman::Blocking) -> villa::Result<Arc<Journal>> {
        let journal = match self.journal {
            Some(j) => j,
            None => {
                self.space.seed(b, &self.root)?;
                if let (Some(probe), Some((hash, text)), None) =
                    (self.probe, &self.base, &self.again)
                {
                    let text = text.clone();
                    let begin = skra::Begin {
                        path: self.path,
                        hash: *hash,
                        text: Box::new(move || text.to_vec()),
                        head: self.head,
                    };
                    let told = self.space.told();
                    let j = Journal::open_later(&self.root, self.id, probe, begin, told)?;
                    return Ok(Arc::new(j));
                }
                let j = Journal::open(b, &self.root, self.id)?;
                if let Some(told) = self.space.told() {
                    j.on_trouble(told);
                }
                Arc::new(j)
            }
        };
        journal.at_head(self.head);
        if let Some(start) = self.again {
            journal.start_again(b, start)?;
            return Ok(journal);
        }
        if let Some((upto, hash)) = self.owed {
            journal.settled(b, self.id, Some(upto), hash, self.space.snapshot())?;
        }
        if let Some((hash, text)) = self.base {
            let text = Box::new(move || text.to_vec());
            journal.base_text(b, self.id, hash, self.path.as_deref(), text)?;
        }
        Ok(journal)
    }
}

/// What makes a step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    /// A paste, a new line, a command, a program's edit: an undo step of its own.
    Make,
    /// Typing or a delete, which goes on with the step before it when it is of the same run.
    Grow(Grow),
    /// It takes back the step with this id.
    Undo(EventId),
    /// It brings back what an undo of this id took.
    Redo(EventId),
}

/// A step to make: its changes, each at its place in the text before the step, in any order. Two that touch become one;
/// two that overlap are `Invalid`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewStep {
    pub by: WriterId,
    /// The person at this editor makes it (`skra::Step::user`).
    pub user: bool,
    pub edits: Vec<Edit>,
    /// The cursors of the view that makes it, before and after.
    pub before: Vec<Caret>,
    pub after: Vec<Caret>,
    pub how: How,
    /// What the step is, for a list of what the user did.
    pub made: Made,
    /// The id that the steps of one command over several documents share.
    pub group: Option<[u8; 16]>,
    /// The text that goes, and the text that comes, is a secret (`skra::StepEdit::secret`).
    pub secret: (bool, bool),
}

impl NewStep {
    /// The edits of a program by `by`: no cursor is known.
    pub fn by(by: WriterId, edits: Vec<Edit>) -> NewStep {
        NewStep {
            by,
            user: false,
            edits,
            before: Vec::new(),
            after: Vec::new(),
            how: How::Make,
            made: Made::Other,
            group: None,
            secret: (false, false),
        }
    }
}

/// What an undo or a redo did.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Undone {
    /// There was no step to take back.
    Nothing,
    /// Another writer has removed what the step did: the text stays, and the step is dropped.
    Gone,
    /// The text changed; the cursors go here.
    Done(Vec<Caret>),
    /// The undo steps end here, and this is why.
    End(crate::history::End),
}

/// A step checked and built ([`Document::stage`]), not yet in the journal or the buffer.
#[derive(Debug)]
pub struct Staged {
    step: Step,
    grow: Option<Grow>,
    /// The journal has it, or it is on its way there.
    kept: bool,
}

impl Staged {
    /// The step, to queue in the journal.
    pub fn step(&self) -> &Step {
        &self.step
    }

    /// Queues the step in `journal` before the document takes it. The user's typing goes on also when the journal does not
    /// take it: the document then keeps that in mind ([`Document::trouble`]).
    pub fn queue(&mut self, b: &saman::Blocking, journal: Option<&Journal>) {
        self.kept = journal.is_some_and(|j| j.append_step(b, &self.step).is_ok());
    }
}

/// An owner's door to one document that it keeps behind its own lock: `with` runs F on the document with the lock held,
/// for F only, and gives what F gives.
pub trait Slot {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R>;

    /// The commit of a staged step. An owner whose state moves with the document (the views over it) does both in one
    /// hold of its lock, and overrides this.
    fn commit(&self, staged: Staged) -> villa::Result<()> {
        self.with(|d| d.commit(staged))
    }

    /// The commit of a text of the file, as [`Slot::commit`].
    fn commit_disk(&self, staged: StagedDisk) -> villa::Result<()> {
        self.with(|d| d.commit_disk(staged))
    }
}

/// The edit `e` by `by` in the document `slot` holds, piece by piece: each is checked and built, queued in the journal
/// and then taken by the document, in that order (the journal first). The journal's open and its append wait on the
/// disk, so they run with no lock held; the document is locked for each short step. Staging draws the writer's next
/// number and the commit takes it, so a piece runs in the number space's turn (`SeqSpace::enter`), from the draw to the
/// commit: no two pieces of the set draw one number, whoever calls and whatever the caller's own order.
pub fn edit_in<S: Slot>(b: &saman::Blocking, slot: &S, by: WriterId, e: Edit) -> villa::Result<()> {
    step_in(b, slot, NewStep::by(by, vec![e]))
}

/// [`edit_in`] for a whole step.
pub fn step_in<S: Slot>(b: &saman::Blocking, slot: &S, new: NewStep) -> villa::Result<()> {
    let space = slot.with(|d| {
        d.state.editable()?;
        Ok(d.space.clone())
    })?;
    keep_in(b, slot)?;
    let _turn = space.enter(b);
    let staged = slot.with(|d| Ok(d.stage(new)?.map(|s| (s, d.journal_of_step()))))?;
    let Some((mut staged, journal)) = staged else {
        return Ok(());
    };
    staged.queue(b, journal.as_deref());
    slot.commit(staged)
}

/// The journal of the document `slot` holds is ready for its next step, or is started again when it failed
/// ([`Document::journal_plan`]): before each step, and before a save. A journal that cannot be written leaves the text in
/// memory, and [`Document::trouble`] says so; one that another process writes is `Conflict`.
pub fn keep_in<S: Slot>(b: &saman::Blocking, slot: &S) -> villa::Result<()> {
    // the journal's open reads the root's journals in the space's turn itself: it runs before the step's turn
    let Some(plan) = slot.with(|d| Ok(d.journal_plan()))? else {
        return Ok(());
    };
    let opened = plan.open(b);
    slot.with(|d| d.take_journal(opened))
}

/// The next undo (or, with `redo`, the next redo) of `by` in the document `slot` holds, with the view's cursors `before`
/// now. An undo of the user's "Keep mine" asks the user again (`choice.rs`). The caller keeps other steps of the document out
/// until this returns (the store's one writer).
pub fn undo_in<S: Slot>(
    b: &saman::Blocking,
    slot: &S,
    by: WriterId,
    user: bool,
    redo: bool,
    before: Vec<Caret>,
) -> villa::Result<Undone> {
    let choice = user && !redo && slot.with(|d| Ok(d.at_choice()))?;
    if !choice {
        return undo_step_in(b, slot, by, (user, redo), before);
    }
    keep_in(b, slot)?;
    let mut undone = Undone::Done(before.clone());
    if let Some(back) = slot.with(|d| Ok(d.unchoosing()))? {
        let has_step = back.has_step;
        let kept = back.keep(b)?;
        slot.with(|d| {
            d.unchose(kept);
            Ok(())
        })?;
        if has_step {
            undone = undo_step_in(b, slot, by, (user, redo), before)?;
        }
        slot.with(Document::ask_again)?;
    }
    Ok(undone)
}

fn undo_step_in<S: Slot>(
    b: &saman::Blocking,
    slot: &S,
    by: WriterId,
    (user, redo): (bool, bool),
    before: Vec<Caret>,
) -> villa::Result<Undone> {
    let (undone, step) = slot.with(|d| d.undo_step(by, user, redo, before))?;
    if let Some(step) = step {
        step_in(b, slot, step)?;
    }
    Ok(undone)
}

/// A document that its caller holds alone.
struct Held<'a>(std::cell::RefCell<&'a mut Document>);

impl Slot for Held<'_> {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R> {
        f(&mut self.0.borrow_mut())
    }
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
        Document::open_bytes(path, bytes, Some(ReadOnlyWhy::Mapped))
    }

    /// The document of the file `path` whose text is `bytes`, read into memory by the caller; `ro` says why it takes no
    /// edit, if so (then it has no journal and no hash of its text).
    pub fn open_bytes(path: &Path, bytes: &[u8], ro: Option<ReadOnlyWhy>) -> Document {
        let base = ro.is_none().then(|| skra::content_hash(bytes));
        Document::of_file(path, Buffer::from_bytes(bytes), ro, base)
    }

    /// [`Document::open_bytes`] for a text that the caller has already.
    pub fn open_text(path: &Path, file: &FileText, ro: Option<ReadOnlyWhy>) -> Document {
        let base = ro.is_none().then_some(file.hash);
        Document::of_file(path, Buffer::from_rope(file.text.clone()), ro, base)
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

    /// [`Document::view_head`] of the lines from AT on, for a view that opens far from the start. AT must be the start of a
    /// line; the caller knows that it is, as the file did not change since the line was counted.
    pub fn view_part(
        b: &saman::Blocking,
        path: &Path,
        real: &Path,
        at: Begins,
        rows: u32,
    ) -> villa::Result<Document> {
        let from = usize::try_from(at.byte)
            .map_err(|_| villa::Error::invalid("The file is not so long."))?;
        let buffer = Buffer::open_mapped_part(b, real, from, rows)?;
        buffer.rope().check()?;
        let mut doc = Document::of_file(path, buffer, Some(ReadOnlyWhy::Mapped), None);
        doc.begins = at;
        Ok(doc)
    }

    /// The columns of a tab of this text: what its project declares, else [`Docs::set_tab`]'s.
    pub fn tab(&self) -> u32 {
        self.declared.tab_width.unwrap_or(self.tab)
    }

    /// The file's project says D of its indent.
    pub fn declare(&mut self, d: crate::Declared) {
        self.declared = d;
    }

    /// What the file's project says of its indent.
    pub fn declared(&self) -> crate::Declared {
        self.declared
    }

    /// Where in its file the text begins.
    pub fn begins(&self) -> Begins {
        self.begins
    }

    /// The last event of the text in its journal.
    pub fn last_event(&self) -> Option<EventId> {
        self.last_journaled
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
        Document::over(skra::doc_id_of(path), Some(path), buffer, read_only, base)
    }

    /// The document ID over the text BUFFER, whose hash is BASE, of the file BINDING.
    fn over(
        id: DocId,
        binding: Option<&Path>,
        buffer: Buffer,
        read_only: Option<ReadOnlyWhy>,
        base: Option<[u8; 32]>,
    ) -> Document {
        let disk = base.filter(|_| binding.is_some());
        Document {
            id,
            seen: None,
            file: disk.map(|_| buffer.rope().clone()),
            saving: None,
            before: None,
            chosen: None,
            came: Vec::new(),
            stream: None,
            stream_name: None,
            binding: binding.map(Path::to_path_buf),
            // whoever opens a file knows which language it is (the packs' manifests); it sets it
            language: LanguageId("text".to_string()),
            tab: TAB,
            declared: crate::Declared::default(),
            state: DocState::loaded(read_only),
            base: base.map(|hash| (hash, buffer.rope().clone())),
            disk,
            buffer,
            journal: None,
            journal_root: None,
            last_journaled: None,
            point: None,
            owed: None,
            version: Version::default(),
            space: SeqSpace::new(),
            writers: BTreeSet::new(),
            had: Had::default(),
            history: History::default(),
            saved_node: Some(0),
            undone_old: None,
            saving_node: None,
            carets: Vec::new(),
            unkept: false,
            trouble: None,
            probe: None,
            head: None,
            begins: Begins::default(),
        }
    }

    /// A document with no file and no text.
    pub fn untitled(id: DocId) -> Document {
        let empty = Buffer::from_bytes(b"");
        Document::over(id, None, empty, None, Some(skra::content_hash(b"")))
    }

    /// What a save writes, taken now: the document's file and text. `Refused` on a read-only document, `Invalid` on one
    /// with no file. The job is `Send`: run it on any thread (`SaveJob::run`), then hand its receipt to [`Self::saved`].
    pub fn save_job(&mut self) -> villa::Result<SaveJob> {
        // the state decides first: a read-only, closed or already saving document is refused here, and one whose file
        // changed under it
        let next = self
            .state
            .next(&DocEvent::SaveStarted {
                upto: self.last_journaled,
            })
            .map_err(|e| match &self.state {
                DocState::Conflicted { why, .. } if why.is_outside() => {
                    villa::Error::refused(why.words())
                }
                _ => e,
            })?;
        let Some(path) = self.binding.clone() else {
            return Err(villa::Error::invalid(
                "This document has no file to save to.",
            ));
        };
        let rope = self.buffer.rope();
        let bytes = rope.bytes_in(0..rope.len())?;
        self.saving = Some(rope.clone());
        // the owner only takes what the job needs: the bytes, the event they reach and the writers' numbers. The hash, the
        // journal records, the disk waits and the file write are all the job's, on its worker (spec 4.7.1).
        let (doc, upto, seqs) = (self.id, self.last_journaled, self.seqs_list());
        // a document that was never edited has no journal open, and nothing of it to save a point in
        let journal = self.journal.clone();
        let starts = journal.as_ref().map_or(0, |j| j.starts());
        self.state = next;
        self.saving_node = Some(self.history.node());
        self.history.seal_all();
        Ok(SaveJob {
            doc,
            path,
            bytes,
            expected: self.disk,
            upto,
            seqs,
            journal,
            starts,
        })
    }

    /// The save did not come to its end: the document is `Conflicted` with the failure's kind (its unsaved events stay
    /// in the journal), and it holds what the save saw at the path.
    pub fn save_failed(&mut self, failed: &SaveFailed) -> villa::Result<()> {
        self.saving_node = None;
        let wrote = self.saving.take();
        self.transition(DocEvent::SaveFailed {
            kind: failed.error.kind(),
            why: failed
                .why
                .map_or_else(|| failed.error.message().to_owned(), str::to_owned),
        })?;
        // what a look saw while the save ran says more
        if failed.gone
            && matches!(&self.state, DocState::Conflicted { why, .. } if !why.is_outside())
        {
            let why = Conflict::Gone;
            self.transition(DocEvent::Outside { why })?;
        }
        match failed.found {
            // the new text is at the path: the file holds it
            Some(found) if failed.written => {
                self.disk = found;
                self.file = wrote.filter(|_| found.is_some());
            }
            Some(hash) => {
                self.seen = Some(disk::Seen {
                    hash,
                    text: None,
                    git: None,
                    whole: false,
                });
            }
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
        self.transition(DocEvent::Saved { hash: receipt.hash })?;
        self.disk = Some(receipt.hash);
        self.file = self.saving.take();
        self.head = receipt.head;
        self.history.saved(receipt.hash);
        if !matches!(self.state, DocState::Conflicted { .. }) {
            self.seen = None;
        }
        self.before = None;
        self.chosen = None;
        self.came.clear();
        self.point = receipt.upto;
        self.saved_node = self.saving_node.take();
        self.settle(false)
    }

    /// The hash of the text that the file had when the document last read or wrote it: a file with this hash is no change
    /// from outside.
    pub fn disk(&self) -> Option<[u8; 32]> {
        self.disk
    }

    /// A text that the user brought back to the file's, by undo or redo (BACK: the last step is one), is not unsaved. After
    /// lines came in from the disk no number of the history says it: the text itself does.
    fn settle(&mut self, back: bool) -> villa::Result<()> {
        let node = self.history.node();
        let same = |d: &Document| {
            d.saved_node == Some(node) || back && d.saved_node.is_none() && d.has_file_text()
        };
        if matches!(self.state, DocState::Dirty { .. }) && same(self) {
            self.saved_node = Some(node);
            self.transition(DocEvent::BackToSaved {
                v: self.last_journaled,
            })?;
        }
        Ok(())
    }

    /// This document takes the place of `before`, the same file's (its text was read again): it goes on in the journal
    /// that is open, and the steps in it that took each other back get their save point.
    fn follow(&mut self, before: &Document) {
        if self.journal.is_some() || self.journal_root.is_none() {
            return;
        }
        self.journal = before.journal.clone();
        let clean = matches!(before.state, DocState::Clean { .. });
        self.owed = before.owed.or_else(|| {
            let last = before.last_journaled.filter(|l| Some(*l) != before.point)?;
            Some((last, before.disk.filter(|_| clean)?))
        });
        self.last_journaled = before.last_journaled;
        self.point = before.point;
        self.had = before.had.clone();
        self.writers.extend(before.writers.iter().copied());
    }

    /// What the journal does once the file has all of the document's text, which it has now: none while something is not
    /// saved, with no journal, and when the journal did it already. The owner runs it when it knows what may be kept of
    /// the file ([`AfterSave::run`]).
    pub fn after_save(&self) -> Option<AfterSave> {
        self.saved_text().filter(|a| !a.journal.is_settled())
    }

    /// [`Document::after_save`], also when the journal did what it does for a normal file: the file can be a private one
    /// since.
    pub fn saved_text(&self) -> Option<AfterSave> {
        let journal = self.journal_of_step()?;
        let hash = self.disk?;
        if !matches!(self.state, DocState::Clean { .. }) {
            return None;
        }
        let text = self.buffer.rope().clone();
        Some(AfterSave {
            journal,
            settled: Settled {
                doc: self.id,
                path: self.binding.clone(),
                upto: self.last_journaled,
                seqs: self.seqs_list(),
                saved: self.last_journaled == self.point,
                hash,
                len: text.len(),
                text: Box::new(move || text.to_vec()),
            },
        })
    }

    /// Whether the document is as it was read, and has not opened its journal: only the disk has something in it.
    pub fn is_untouched(&self) -> bool {
        let read = matches!(
            self.state,
            DocState::Clean { .. } | DocState::ReadOnly { .. }
        );
        read && self.journal.is_none()
    }

    /// `probe` is what a look at the folder of the journal found just now, for a journal that is not open yet. None: the
    /// first step opens it with a wait, because something else may be at work there.
    pub fn probed(&mut self, probe: Option<Probe>) {
        if self.journal.is_none() {
            self.probe = probe;
        }
    }

    /// The save for a caller that may wait on the disk (a test, a command line): the job, run here, then its receipt.
    pub fn save(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        self.save_for(b, None)
    }

    /// [`Self::save`], and `port` says how far the hub has taken the journal.
    pub fn save_on(&mut self, b: &saman::Blocking, port: &dyn StreamPort) -> villa::Result<()> {
        self.save_for(b, port.taken(self.id))
    }

    fn save_for(&mut self, b: &saman::Blocking, taken: Option<JournalPos>) -> villa::Result<()> {
        match self.save_job()?.run(b) {
            Ok(receipt) => self.saved(receipt)?,
            Err(failed) => {
                self.save_failed(&failed)?;
                return Err(*failed.error);
            }
        }
        // the file has the text: a journal that keeps more than it needs fails no save
        drop(self.after_save().map(|a| a.run(b, Keep::Text, taken)));
        Ok(())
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

    /// Whether the document has something that the file has not: unsaved text, or undo steps that the journal still needs
    /// it for. An owner that lets go of the document's view keeps such a document.
    pub fn keeps(&self) -> bool {
        match self.state {
            DocState::Dirty { .. } | DocState::Saving { .. } | DocState::Conflicted { .. } => true,
            _ => self.journal.is_some() && self.last_journaled != self.point,
        }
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

    fn open_journal(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        match self.journal_plan() {
            Some(plan) => {
                let opened = plan.open(b);
                self.take_journal(opened)
            }
            None => Ok(()),
        }
    }

    /// What the plan's open gave: the journal, or why there is none, which [`Document::trouble`] says from now on. A
    /// journal that another process writes is refused (`Conflict`).
    fn take_journal(&mut self, opened: villa::Result<Arc<Journal>>) -> villa::Result<()> {
        match opened {
            Ok(journal) => self.adopt_journal(journal),
            Err(e) if e.kind() == villa::Kind::Conflict => return Err(e),
            Err(e) => self.trouble = Some(Trouble::of(&e)),
        }
        Ok(())
    }

    /// Why what is typed now is only in memory, and a crash would lose it; none while the journal has everything.
    pub fn trouble(&self) -> Option<Trouble> {
        let of_journal = || self.journal.as_ref().and_then(|j| j.trouble());
        self.trouble.clone().or_else(of_journal)
    }

    /// Applies `e` by writer `by`: to the buffer and, as one step, to the journal. Never calls the hub. `Refused` on a
    /// read-only document.
    pub fn edit(&mut self, b: &saman::Blocking, by: WriterId, e: Edit) -> villa::Result<()> {
        self.step(b, NewStep::by(by, vec![e]))
    }

    /// What the document's journal needs before the next step, when it is not open or does not say what that step stands
    /// on, and the document has a journal root: that waits on the disk, so an owner that keeps the document behind a lock
    /// runs it with no lock held ([`JournalPlan::open`]) and hands the journal back ([`Document::adopt_journal`]).
    pub fn journal_plan(&self) -> Option<JournalPlan> {
        let root = self.journal_root.as_ref()?;
        let failed = self.journal.as_ref().is_some_and(|j| j.has_failed());
        let again = failed || self.unkept;
        if self.journal.is_some() && self.base.is_none() && !again {
            return None;
        }
        Some(JournalPlan {
            root: root.clone(),
            id: self.id,
            space: self.space.clone(),
            // one that never came to be open is opened anew, with a wait: that tells why it cannot be
            journal: self.journal.clone().filter(|j| j.opened()),
            owed: self.owed,
            base: self.base.clone(),
            path: self.binding.clone(),
            head: self.head.clone(),
            probe: self.probe.filter(|_| self.owed.is_none()),
            again: again.then(|| {
                let text = self.buffer.rope().clone();
                skra::Start {
                    doc: self.id,
                    path: self.binding.clone(),
                    file: self.disk,
                    upto: self.last_journaled,
                    seqs: self.seqs_list(),
                    text: Box::new(move || text.to_vec()),
                    was: self.trouble(),
                }
            }),
        })
    }

    /// The journal [`Document::journal_plan`] gave opened, for the document to use: it says what the next events stand on.
    fn adopt_journal(&mut self, journal: Arc<Journal>) {
        if self.journal.as_ref().is_none_or(|j| !j.opened()) {
            self.journal = Some(journal);
        }
        self.base = None;
        self.probe = None;
        self.unkept = false;
        self.trouble = None;
        if let Some((upto, _)) = self.owed.take() {
            self.point = Some(upto);
        }
    }

    /// The journal, when it can take the next step: it has every step before it, and what it stands on.
    fn journal_of_step(&self) -> Option<Arc<Journal>> {
        let ready = !self.unkept && self.base.is_none();
        self.journal.clone().filter(|_| ready)
    }

    /// The start of a step for an owner that keeps the document behind a lock: `new` is checked and built with the writer's
    /// next numbers, which the document does not take yet; none when it changes nothing. The caller queues it in the journal
    /// ([`Staged::queue`]) with no lock held, then [`Document::commit`]s. One caller at a time stages and commits
    /// for one writer: the numbers are drawn here and taken there.
    pub fn stage(&self, new: NewStep) -> villa::Result<Option<Staged>> {
        self.state.editable()?;
        // the last place before the text changes: an earlier text has [`MASK`] where a secret was not kept
        let earlier = matches!(new.made, Made::GoneBack | Made::TakenOut);
        if earlier && new.edits.iter().any(|e| e.ins.contains(MASK)) {
            return Err(villa::Error::invalid(
                "a secret of that text was not kept, so it cannot be brought back",
            ));
        }
        let edits = self.step_edits(new.edits, new.secret)?;
        if edits.is_empty() {
            return Ok(None);
        }
        let (kind, grow) = match new.how {
            How::Make => (StepKind::Typed { continues: false }, None),
            How::Grow(grow) => {
                let whose = Whose::of(new.by, new.user);
                let continues = self.history.continues(whose, grow, &new.before, &edits);
                (StepKind::Typed { continues }, Some(grow))
            }
            How::Undo(of) => (StepKind::Undo { of }, None),
            How::Redo(of) => (StepKind::Redo { of }, None),
        };
        // the change at the main cursor, which is the first one; with none there, the first change of the text
        let main = new.before.first().map(|c| c.head);
        let here = |e: &&StepEdit| {
            main.is_some_and(|c| (e.at..=e.at + e.del.chars().count()).contains(&c))
        };
        let at = edits.iter().find(here).or(edits.last()).map_or(0, |e| e.at);
        let step = Step {
            doc: self.id,
            first: EventId {
                writer: new.by,
                seq: self.space.next(new.by),
            },
            parents: self.version.clone(),
            time_ms: now_ms(),
            kind,
            user: new.user,
            made: new.made,
            group: new.group,
            line: self.buffer.line_of_char(at) as u64,
            edits,
            before: new.before,
            after: new.after,
        };
        Ok(Some(Staged {
            step,
            grow,
            kept: false,
        }))
    }

    /// EDITS as a step has them: from the last place to the first, with the text that goes, and those that touch as one.
    fn step_edits(
        &self,
        mut edits: Vec<Edit>,
        secret: (bool, bool),
    ) -> villa::Result<Vec<StepEdit>> {
        edits.retain(|e| e.del > 0 || !e.ins.is_empty());
        for e in &edits {
            self.check_range(e)?;
        }
        edits.sort_by_key(|e| e.at);
        let mut whole: Vec<Edit> = Vec::with_capacity(edits.len());
        for e in edits {
            match whole.last_mut() {
                Some(last) if last.at + last.del > e.at => {
                    return Err(villa::Error::invalid("two edits of one step overlap"));
                }
                Some(last) if last.at + last.del == e.at => {
                    last.del += e.del;
                    last.ins.push_str(&e.ins);
                }
                _ => whole.push(e),
            }
        }
        Ok(whole
            .into_iter()
            .rev()
            .map(|e| StepEdit {
                at: e.at,
                del: self.buffer.slice(e.at..e.at + e.del),
                secret: (secret.0 && e.del > 0, secret.1 && !e.ins.is_empty()),
                ins: e.ins,
            })
            .collect())
    }

    /// The end of a step: it goes into the buffer, the writer's number, the version, the undo steps, the save point's event
    /// and the state.
    pub fn commit(&mut self, staged: Staged) -> villa::Result<()> {
        let Staged { step, grow, kept } = staged;
        self.apply_step(&step)?;
        self.unkept |= !kept && self.journal_root.is_some();
        self.history.record(&step, grow, Some(&self.buffer));
        let last = step.last();
        self.version = Version(vec![last]);
        self.last_journaled = Some(last);
        self.transition(DocEvent::Edited { id: step.first })?;
        self.settle(!matches!(step.kind, StepKind::Typed { .. }))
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

    /// One local step: **the journal first, then the buffer** (spec 4.7.1). The step is checked, built and queued in the
    /// journal, and only then do the buffer, the writer's number, the version, the undo steps and the save point's event
    /// change. A journal that cannot be written does not stop the user: the step is in memory, and the journal starts
    /// again with the whole text as soon as it can ([`Document::trouble`]).
    pub fn step(&mut self, b: &saman::Blocking, new: NewStep) -> villa::Result<()> {
        self.state.editable()?;
        // the journal opens first, before the turn: the open seeds the numbers from every journal under the root, and the
        // seed takes the space's turn itself
        self.open_journal(b)?;
        // the space's turn, from the draw to the new value: two documents never draw the same number, and each journal
        // queues its events in number order. The numbers themselves are read and raised under short locks.
        let space = self.space.clone();
        let _turn = space.enter(b);
        let Some(mut staged) = self.stage(new)? else {
            return Ok(());
        };
        staged.queue(b, self.journal_of_step().as_deref());
        self.commit(staged)
    }

    /// Applies events from the bus: others' changes (positions are against this document's text now, as the hub
    /// sends them). Events of other documents, and events the document has, are skipped. Each one is journaled first, as
    /// an `Applied` record (the hub skips those: it has the event), so a replay has every position against the text it was
    /// made on.
    pub fn apply_remote(&mut self, b: &saman::Blocking, evs: &[Event]) -> villa::Result<()> {
        for ev in evs {
            if self.had.has(ev.id) {
                continue;
            }
            let Some(edit) = self.edit_of(ev) else {
                continue;
            };
            self.check_range(&edit)?;
            self.open_journal(b)?;
            let kept = self
                .journal_of_step()
                .is_some_and(|j| j.append_applied(b, ev).is_ok());
            self.unkept |= !kept && self.journal_root.is_some();
            self.apply_event(ev)?;
            self.history.others(&Delta::of_op(&ev.op));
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
        ev.edit()
            .filter(|_| ev.op.doc() == Some(self.id))
            .map(|(edit, _)| edit)
    }

    /// Puts a step into the buffer, the writer's number and the events the document has.
    fn apply_step(&mut self, step: &Step) -> villa::Result<()> {
        let writer = step.first.writer;
        let mut seq = step.first.seq;
        for e in &step.edits {
            self.buffer.apply(
                Edit {
                    at: e.at,
                    del: e.del.chars().count(),
                    ins: e.ins.clone(),
                },
                Stamp {
                    writer: WriterKey(writer.0),
                    seq,
                },
            )?;
            for _ in 0..usize::from(!e.del.is_empty()) + usize::from(!e.ins.is_empty()) {
                self.had.add(EventId { writer, seq });
                seq += 1;
            }
        }
        self.space.raise(writer, seq);
        self.writers.insert(writer);
        Ok(())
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
            // the user keeps the buffer over that text: the next save replaces it and no other one
            DocEvent::KeepMine => {
                if let Some(seen) = self.seen.take() {
                    self.disk = seen.hash;
                    self.file = seen.text.filter(|_| seen.hash.is_some());
                    self.head = seen.git.and_then(|g| g.head).or(self.head.take());
                    self.saved_node = None;
                    self.before = None;
                    self.chosen = None;
                }
            }
            DocEvent::DiskSame if !matches!(self.state, DocState::Conflicted { .. }) => {
                self.seen = None;
            }
            _ => {}
        }
        Ok(&self.state)
    }

    /// Whether the document refuses edits.
    pub fn read_only(&self) -> bool {
        matches!(self.state, DocState::ReadOnly { .. })
    }

    /// The next undo (or redo) of `by`: what it gives, and the step that does it, to make at once. `before`: the view's
    /// cursors now. A step whose text others removed is dropped here.
    fn undo_step(
        &mut self,
        by: WriterId,
        user: bool,
        redo: bool,
        before: Vec<Caret>,
    ) -> villa::Result<(Undone, Option<NewStep>)> {
        self.state.editable()?;
        let whose = Whose::of(by, user);
        self.undone_old = self.history.old_time(whose, redo);
        Ok(match self.history.way(whose, redo) {
            Way::Nothing => (Undone::Nothing, None),
            Way::End(end) => (Undone::End(end), None),
            Way::Gone => {
                self.history.drop_gone(whose, redo);
                (Undone::Gone, None)
            }
            Way::Do {
                of,
                change,
                carets,
                secret,
            } => {
                let edits = change
                    .edits()
                    .into_iter()
                    .map(|(at, del, ins)| Edit { at, del, ins })
                    .collect();
                let step = NewStep {
                    user,
                    before,
                    after: carets.clone(),
                    how: if redo { How::Redo(of) } else { How::Undo(of) },
                    secret,
                    ..NewStep::by(by, edits)
                };
                (Undone::Done(carets), Some(step))
            }
        })
    }

    /// When the step that the last undo or redo took back was made, when that was before this start.
    pub fn undone_old(&self) -> Option<u64> {
        self.undone_old
    }

    /// Whether [`Document::undo`] of `by` has a step to take back, or with `redo` one to bring back.
    pub fn has_step(&self, by: WriterId, user: bool, redo: bool) -> bool {
        !matches!(self.history.way(Whose::of(by, user), redo), Way::Nothing)
    }

    /// Takes back the last step of `by` (with `user`, of the person at this editor), or with `redo` brings back the last
    /// one that was taken back. It is a step like any other: no hub is asked, and a restart keeps it.
    pub fn undo(
        &mut self,
        b: &saman::Blocking,
        by: WriterId,
        user: bool,
        redo: bool,
        before: Vec<Caret>,
    ) -> villa::Result<Undone> {
        let held = Held(std::cell::RefCell::new(self));
        undo_in(b, &held, by, user, redo, before)
    }

    /// The next step of `by` is an undo step of its own: the cursors moved, or a command ran.
    pub fn seal(&mut self, by: WriterId, user: bool) {
        self.history.seal(Whose::of(by, user));
    }

    /// What the person at this editor deleted in this text and did not take back, the newest first: selections, whole lines
    /// and 20 characters or more, also those that a paste replaced. Secret texts are not in it. After a restart it has the
    /// deletions that were not saved.
    pub fn deletions(&self) -> impl Iterator<Item = crate::history::Deletion<'_>> {
        self.history.deletions()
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
    /// raise run in one turn of the space's `Serial` (`Document::step`). Mutation that this test catches: remove the turn
    /// (`let _turn = space.enter(b);`) from `step`, so the step runs outside the Serial; the two threads then draw the
    /// same number in a round, and the check for unique numbers with no gap fails.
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
