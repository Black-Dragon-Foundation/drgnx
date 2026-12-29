//! The document store: the one owner of the app's open documents, the views' cursors over them and the excerpt sets
//! (docs/develop/documents.md, "The document store"). It is `Send` and `Sync`: the UI thread and an extension's thread
//! both edit through it, and neither waits on the other's thread.
//!
//! - **One writer.** [`DocStore::edit`] (and the excerpts' edits, through the same body), `DocStore::step` for what the
//!   user types and [`DocStore::undo`] change a document and publish the change on the bus. One edit runs at a time (the
//!   writer's turn, a `saman::Serial`); the state's lock is held for each short step (the document takes a piece with the
//!   views over it, the publish), never for the journal's disk waits. Nothing else edits a document.
//! - **One version, on the bus.** Each edit is one more version of the store `docs`, published under the lock, so the
//!   versions are strictly ordered and the bus gets them in order. A publish never waits: a full ring joins or drops
//!   its oldest entries. The UI follows the bus (`Documents::follow`, which never waits) and gives each view model
//!   over a changed document the store's version; after a lag the bus cannot serve, it gives it to every view.
//! - **Short holds.** The lock is held for one edit or one read, never for a wait on the disk: a save takes its job
//!   under the lock ([`DocStore::save_job`]), writes the file off it (`SaveJob::run`), and lands the receipt under it
//!   ([`DocStore::saved`]); an edit made while the file is written is after the save point, and a restart replays it
//!   once. [`DocStore::sync_journals`] takes the journals' handles under the lock and waits off it.
//! - **Restart story.** The store is live state: a document's restart story is its journal (`Document::restore`). A
//!   new store is a new instance on the bus, so a follower of an earlier one resyncs once.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, Range};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use skjal::surface::Surface;
use skjal::{
    CloseWhy, DocEvent, DocState, Docs, Document, Excerpts, FileHash, OnDisk, SaveFailed, SaveJob,
    SaveReceipt, Sel, TextProjection, Took, View,
};
use skra::{DocId, KeptId, KeptText, WhyKept, WriterId};
use vefr::Edit;

/// The store's name on its bus.
pub const STORE: &str = "docs";

/// The store's state: the documents, the views and the excerpt sets (each by the number the store gave it), the
/// user's writer and the count of edits written.
#[derive(Default)]
pub(crate) struct State {
    pub docs: Docs,
    pub views: BTreeMap<u64, View>,
    pub sets: BTreeMap<u64, Excerpts>,
    /// The user's writer: whose selections `Surface::cursors` reads, and the IME's and the keys' edits.
    pub me: WriterId,
    /// The writer of what comes from the disk.
    pub disk: WriterId,
    /// Edits written through the one writer.
    pub writes: u64,
    next: u64,
}

impl State {
    /// View N.
    pub fn view(&self, n: u64) -> villa::Result<&View> {
        self.views
            .get(&n)
            .ok_or_else(|| villa::Error::not_found("That view is not open."))
    }

    /// Excerpt set N.
    pub fn set(&self, n: u64) -> villa::Result<&Excerpts> {
        self.sets
            .get(&n)
            .ok_or_else(|| villa::Error::not_found("That excerpt set is not open."))
    }

    /// Whether excerpt set X shows a part of a document in DOCS (every document when DOCS is `None`).
    pub fn shows(&self, x: &Excerpts, docs: Option<&BTreeSet<DocId>>) -> bool {
        (0..x.len()).any(|i| {
            x.range(i, &self.docs)
                .is_ok_and(|(d, _)| docs.is_none_or(|s| s.contains(&d)))
        })
    }

    /// Every view's cursors and every excerpt set over document DOC are moved to its text as it is now.
    fn rebase(&mut self, doc: DocId) -> villa::Result<()> {
        let buf = self.docs.get(doc)?.buffer();
        for v in self.views.values_mut().filter(|v| v.doc == doc) {
            v.rebase(buf)?;
        }
        let only = BTreeSet::from([doc]);
        let shown: Vec<u64> = self
            .sets
            .iter()
            .filter(|(_, x)| self.shows(x, Some(&only)))
            .map(|(n, _)| *n)
            .collect();
        for n in shown {
            if let Some(x) = self.sets.get_mut(&n) {
                x.rebase(&self.docs)?;
            }
        }
        Ok(())
    }

    /// The place of the line at the top of each view of document DOC that is not at the start of its text.
    fn tops(&self, doc: DocId) -> villa::Result<Vec<(u64, vefr::Anchor)>> {
        let buf = self.docs.get(doc)?.buffer();
        let last = buf.lines().saturating_sub(1);
        Ok(self
            .views
            .iter()
            .filter(|(_, v)| v.doc == doc && v.scroll.top_line > 0)
            .filter_map(|(n, v)| {
                let start = buf.line_chars(v.scroll.top_line.min(last))?.start;
                Some((*n, buf.anchor(start, vefr::Bias::Left)))
            })
            .collect())
    }

    /// The views have the lines of TOPS at their top, wherever they are now in document DOC.
    fn keep_tops(&mut self, doc: DocId, tops: &[(u64, vefr::Anchor)]) -> villa::Result<()> {
        let buf = self.docs.get(doc)?.buffer();
        for (n, top) in tops {
            let line = buf.line_of_char(buf.resolve(top)?);
            if let Some(v) = self.views.get_mut(n) {
                v.scroll.top_line = line;
            }
        }
        Ok(())
    }

    /// COMMIT changes the text of document DOC, and the views and sets over it move through the change, in one hold: a
    /// reader never sees the text changed and the cursors not. A view keeps the line at its top when lines above it
    /// change.
    fn take(
        &mut self,
        doc: DocId,
        commit: impl FnOnce(&mut Document) -> villa::Result<()>,
    ) -> villa::Result<()> {
        let tops = self.tops(doc)?;
        commit(self.docs.get_mut(doc)?)?;
        self.rebase(doc)?;
        self.keep_tops(doc, &tops)
    }

    /// [`State::take`] for a text that comes from the disk: a cursor of the user in lines that changed stays on its line and
    /// at its column, with nothing selected.
    fn take_disk(&mut self, doc: DocId, staged: skjal::StagedDisk) -> villa::Result<()> {
        let me = self.me;
        let buf = self.docs.get(doc)?.buffer();
        let mut stay: Vec<(u64, Vec<(usize, usize)>)> = Vec::new();
        for (n, v) in self.views.iter().filter(|(_, v)| v.doc == doc) {
            let heads: Vec<usize> = v.cursors.get(me, buf)?.iter().map(|s| s.head).collect();
            let moved = staged.moves(&heads).into_iter().enumerate();
            let moved: Vec<_> = moved.filter_map(|(i, at)| Some((i, at?))).collect();
            if !moved.is_empty() {
                stay.push((*n, moved));
            }
        }
        let tops = self.tops(doc)?;
        self.docs.get_mut(doc)?.commit_disk(staged)?;
        // before the rebase, which makes one of those that meet at the start of a block
        let buf = self.docs.get(doc)?.buffer();
        for (n, moved) in stay {
            if let Some(v) = self.views.get_mut(&n) {
                let mut sels = v.cursors.get(me, buf)?;
                for (i, at) in moved {
                    if let Some(s) = sels.get_mut(i) {
                        *s = Sel::caret(at);
                    }
                }
                v.cursors.set(me, buf, &sels);
            }
        }
        self.rebase(doc)?;
        self.keep_tops(doc, &tops)
    }
}

/// The store's door to one document for [`skjal::edit_in`] and its like: the state is locked for each short step, never
/// across the journal's disk waits.
struct Door<'a> {
    store: &'a DocStore,
    doc: DocId,
}

impl skjal::Slot for Door<'_> {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R> {
        let mut s = saman::lock(&self.store.shared.state);
        f(s.docs.get_mut(self.doc)?)
    }

    fn commit(&self, staged: skjal::Staged) -> villa::Result<()> {
        saman::lock(&self.store.shared.state).take(self.doc, |d| d.commit(staged))
    }

    fn commit_disk(&self, staged: skjal::StagedDisk) -> villa::Result<()> {
        saman::lock(&self.store.shared.state).take_disk(self.doc, staged)
    }
}

/// What a look at a document's file came to ([`DocStore::look`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiskLook {
    /// The document knows what the file has, and its state says whether the user must choose.
    Done,
    /// The document wrote its file after the read began: only another read says what is there.
    Old,
}

/// SELS as a step of the journal has them.
fn carets_of(sels: &[Sel]) -> Vec<skra::Caret> {
    sels.iter()
        .map(|s| skra::Caret {
            anchor: s.anchor,
            head: s.head,
        })
        .collect()
}

/// The selections that a step of the journal has as CARETS.
fn sels_of(carets: &[skra::Caret]) -> Vec<Sel> {
    carets
        .iter()
        .map(|c| Sel {
            anchor: c.anchor,
            head: c.head,
        })
        .collect()
}

/// What a key press does ([`DocStore::step`]).
pub(crate) struct Typed {
    /// The changes, each at its place in the text before the key press; no two overlap.
    pub edits: Vec<Edit>,
    /// The user's cursors after it.
    pub after: Vec<Sel>,
    pub how: skjal::How,
    /// What it is, for a list of what the user did.
    pub made: skra::Made,
}

impl Typed {
    pub(crate) fn made_as(self, made: skra::Made) -> Typed {
        Typed { made, ..self }
    }
}

struct Shared {
    state: Mutex<State>,
    /// The one writer's turn ([`DocStore::write`]): the journal is written with no lock of `state` held, so the order of
    /// the edits (and the event numbers they draw) is the turns', not the lock's.
    writer: saman::Serial,
    bus: straumr::Bus,
    owner: straumr::Volatile,
}

/// The document store; cloning shares it.
#[derive(Clone)]
pub struct DocStore {
    shared: Arc<Shared>,
}

impl Default for DocStore {
    fn default() -> DocStore {
        DocStore::new()
    }
}

/// This store's instance on its bus: new for each store made, so a follower of an earlier one resyncs.
fn instance() -> String {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let n = MADE.fetch_add(1, Ordering::Relaxed);
    format!("docs-{}-{n}", std::process::id())
}

impl DocStore {
    /// An empty store on a bus of its own.
    pub fn new() -> DocStore {
        DocStore::with_limits(straumr::Limits::default())
    }

    /// An empty store whose bus keeps LIMITS.
    pub fn with_limits(limits: straumr::Limits) -> DocStore {
        let bus = straumr::Bus::new(limits);
        let owner = straumr::Volatile::new(&bus, STORE, instance());
        DocStore {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                writer: saman::Serial::new(),
                bus,
                owner,
            }),
        }
    }

    /// A subscription from the store's place now: it gets every edit after this call. Taken under the lock, so no edit
    /// falls between the place and the state a caller reads next.
    pub(crate) fn follow(&self) -> straumr::Subscription {
        let _held = saman::lock(&self.shared.state);
        self.shared.bus.subscribe([self.shared.owner.cursor()])
    }

    /// The version of the last edit.
    pub fn version(&self) -> u64 {
        self.shared.owner.cursor().version
    }

    /// Add document D; its id. Not an edit: no version.
    pub fn open(&self, d: Document) -> DocId {
        let id = d.id;
        saman::lock(&self.shared.state).docs.insert(d);
        id
    }

    /// A new view of document DOC: its number.
    pub(crate) fn open_view(&self, doc: DocId) -> villa::Result<u64> {
        let mut s = saman::lock(&self.shared.state);
        s.docs.get(doc)?;
        s.next += 1;
        let n = s.next;
        s.views.insert(n, View::new(doc));
        Ok(n)
    }

    /// View N is gone.
    pub(crate) fn remove_view(&self, n: u64) {
        saman::lock(&self.shared.state).views.remove(&n);
    }

    /// Document DOC is gone, with every view of it. Not an edit: no version.
    pub(crate) fn remove_doc(&self, doc: DocId) -> Option<Document> {
        let mut s = saman::lock(&self.shared.state);
        s.views.retain(|_, v| v.doc != doc);
        s.docs.remove(doc)
    }

    /// The text of the document D is D now; the text before is given back.
    pub(crate) fn replace(&self, d: Document) -> Option<Document> {
        saman::lock(&self.shared.state).docs.insert(d)
    }

    /// A new excerpt set: its number.
    pub(crate) fn open_set(&self, x: Excerpts) -> u64 {
        let mut s = saman::lock(&self.shared.state);
        s.next += 1;
        let n = s.next;
        s.sets.insert(n, x);
        n
    }

    /// The one writer: edit ED by BY in document DOC; the edit's version.
    pub fn edit(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        by: WriterId,
        ed: Edit,
    ) -> villa::Result<u64> {
        self.write(b, doc, by, vec![ed])
    }

    /// The one writer's body: the edits EDS by BY in document DOC, in order (each at the text the one before left);
    /// every view's cursors and every excerpt set over it are moved through them. One version, published on the bus under
    /// the lock. An edit that fails stops the rest; the ones before it stand, and are published.
    pub(crate) fn write(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        by: WriterId,
        eds: Vec<Edit>,
    ) -> villa::Result<u64> {
        // each piece of an edit goes to the journal with no lock held, and is taken by the document with the views and
        // excerpt sets over it moved through it, in one short hold ([`Door::commit`])
        let _turn = self.shared.writer.enter(b);
        let door = Door { store: self, doc };
        let mut done = 0usize;
        let mut failed = None;
        for ed in eds {
            if let Err(err) = skjal::edit_in(b, &door, by, ed) {
                failed = Some(err);
                break;
            }
            done += 1;
        }
        if done == 0 {
            return match failed {
                Some(err) => Err(err),
                None => Ok(self.shared.owner.cursor().version),
            };
        }
        let version = self.landed(doc, by, None)?;
        match failed {
            Some(err) => Err(err),
            None => Ok(version),
        }
    }

    /// What the user types in view N, as one step and one version: MAKE gives it from the document and the user's
    /// selections there, in the writer's turn, so nothing changes the text between the two. MAKE may give nothing to do.
    /// The view's cursors go where the step says. Whether the text changed.
    pub(crate) fn step(
        &self,
        b: &saman::Blocking,
        n: u64,
        make: impl FnOnce(&Document, &[Sel]) -> Option<Typed>,
    ) -> villa::Result<bool> {
        let _turn = self.shared.writer.enter(b);
        let (doc, new, after) = {
            let s = self.state();
            let v = s.view(n)?;
            let d = s.docs.get(v.doc)?;
            d.state().editable()?;
            let mut sels = v.cursors.get(s.me, d.buffer())?;
            if sels.is_empty() {
                sels.push(Sel::caret(0));
            }
            let Some(typed) = make(d, &sels) else {
                return Ok(false);
            };
            // the cursors that the step brings together are one, in the undo step too
            let after: Vec<Sel> = skjal::join(&typed.after).into_iter().map(|j| j.1).collect();
            let step = skjal::NewStep {
                user: true,
                before: carets_of(&sels),
                after: carets_of(&after),
                how: typed.how,
                made: typed.made,
                ..skjal::NewStep::by(s.me, typed.edits)
            };
            (v.doc, step, after)
        };
        let by = new.by;
        skjal::step_in(b, &Door { store: self, doc }, new)?;
        self.landed(doc, by, Some((n, &after)))?;
        Ok(true)
    }

    /// The end of one write in document DOC by BY: the cursors of BY in a view go to CARETS (its number, and where they
    /// are), the folds there that hide one of them open, and the one version is published. In the writer's turn.
    fn landed(
        &self,
        doc: DocId,
        by: WriterId,
        carets: Option<(u64, &[Sel])>,
    ) -> villa::Result<u64> {
        let mut g = saman::lock(&self.shared.state);
        let s = &mut *g;
        s.writes += 1;
        if let Some((at, sels)) = carets {
            let buf = s.docs.get(doc)?.buffer();
            if let Some(v) = s.views.get_mut(&at).filter(|v| v.doc == doc) {
                v.cursors.set(by, buf, sels);
                let heads: Vec<usize> = sels.iter().map(|s| s.head).collect();
                v.folds.open_at(buf, &heads)?;
            }
            if by == s.me
                && let Some(main) = sels.first()
            {
                s.docs.get_mut(doc)?.went_to_char(main.head);
            }
        }
        self.shared.owner.transition(straumr::Delta::Docs {
            ids: BTreeSet::from([doc.0.to_string()]),
        });
        Ok(self.shared.owner.cursor().version)
    }

    /// The state, to read, under the lock: one read. Never call a writer of the store while holding it.
    pub(crate) fn state(&self) -> impl Deref<Target = State> + '_ {
        saman::lock(&self.shared.state)
    }

    /// F over the state, under the lock, for what is not a document edit (a view's cursors, the user's writer).
    pub(crate) fn update<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut saman::lock(&self.shared.state))
    }

    /// The user's writer.
    pub(crate) fn me(&self) -> WriterId {
        saman::lock(&self.shared.state).me
    }

    /// The one writer of a document's state: EV moves document DOC's state, and that is one more version of `docs`. A
    /// state that takes no such event is `Refused` and nothing changes (no version).
    pub fn transition(&self, doc: DocId, ev: DocEvent) -> villa::Result<u64> {
        self.change(doc, |d| d.transition(ev).map(|_| ()))
    }

    /// F changes document DOC (a state change, under the lock), and that is one version of `docs`, published in the same
    /// hold. When F fails, nothing is published.
    fn change<R>(
        &self,
        doc: DocId,
        f: impl FnOnce(&mut Document) -> villa::Result<R>,
    ) -> villa::Result<u64> {
        let mut g = saman::lock(&self.shared.state);
        f(g.docs.get_mut(doc)?)?;
        self.shared.owner.transition(straumr::Delta::Docs {
            ids: BTreeSet::from([doc.0.to_string()]),
        });
        Ok(self.shared.owner.cursor().version)
    }

    /// Document DOC's state now.
    pub fn doc_state(&self, doc: DocId) -> villa::Result<DocState> {
        saman::lock(&self.shared.state)
            .docs
            .get(doc)
            .map(|d| d.state().clone())
    }

    /// How many bytes the text of document DOC has.
    pub fn text_len(&self, doc: DocId) -> villa::Result<usize> {
        Ok(self.state().docs.get(doc)?.buffer().len_bytes())
    }

    /// Document DOC ends for WHY: its state is `Closed`.
    pub fn close(&self, doc: DocId, why: CloseWhy) -> villa::Result<u64> {
        self.transition(doc, DocEvent::Close(why))
    }

    /// [`skjal::Document::undone_old`] of the document of view N.
    pub fn undone_old(&self, n: u64) -> villa::Result<Option<u64>> {
        let s = self.state();
        let v = s.view(n)?;
        Ok(s.docs.get(v.doc)?.undone_old())
    }

    /// Takes back the user's last step in the document of view N, or with REDO brings back the last one that was taken
    /// back: one step, one version, and the view's cursors go where they were (they stay with their text when nobody knows
    /// that). No hub is asked. With nothing to take back, or when others removed what the step did, there is no version, and
    /// the text stays.
    pub fn undo(&self, b: &saman::Blocking, n: u64, redo: bool) -> villa::Result<skjal::Undone> {
        let _turn = self.shared.writer.enter(b);
        let (doc, me, before) = {
            let s = self.state();
            let v = s.view(n)?;
            let sels = v.cursors.get(s.me, s.docs.get(v.doc)?.buffer())?;
            (v.doc, s.me, carets_of(&sels))
        };
        let door = Door { store: self, doc };
        let undone = skjal::undo_in(b, &door, me, true, redo, before)?;
        if let skjal::Undone::Done(after) = &undone {
            let sels = sels_of(after);
            let at = (!sels.is_empty()).then_some((n, sels.as_slice()));
            self.landed(doc, me, at)?;
        }
        Ok(undone)
    }

    /// What a save of document DOC writes, taken now (`Refused` read-only, `Invalid` with no file).
    /// The document's state is `Saving` from here (one version), until [`DocStore::saved`] or [`DocStore::save_failed`].
    pub fn save_job(&self, doc: DocId) -> villa::Result<SaveJob> {
        let mut job = None;
        self.change(doc, |d| {
            job = Some(d.save_job()?);
            Ok(())
        })?;
        job.ok_or_else(|| villa::Error::internal("A save job was not made."))
    }

    /// Document DOC's file is written: its journal gets the save point of RECEIPT, and the state ends the save.
    pub fn saved(&self, doc: DocId, receipt: SaveReceipt) -> villa::Result<()> {
        self.change(doc, |d| d.saved(receipt)).map(|_| ())
    }

    /// The save of document DOC did not come to its end: the state is `Conflicted` with the failure's kind.
    pub fn save_failed(&self, doc: DocId, failed: &SaveFailed) -> villa::Result<()> {
        self.change(doc, |d| d.save_failed(failed)).map(|_| ())
    }

    /// Another version of `docs` in which document DOC changed.
    fn publish(&self, doc: DocId) -> villa::Result<()> {
        self.change(doc, |_| Ok(())).map(|_| ())
    }

    /// Document DOC looks at what its file has NOW (docs/develop/documents.md, "The file changed"). The read of the file
    /// began when the document knew it as BEGAN. The texts are compared here with no lock held, so this is for the thread
    /// that read the file.
    pub fn look(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        mut began: FileHash,
        now: &OnDisk,
    ) -> villa::Result<DiskLook> {
        loop {
            let mut merge = None;
            let mut old = false;
            self.change(doc, |d| {
                old = d.disk() != began && d.disk() != now.found.hash();
                if !old {
                    merge = d.look(now)?;
                }
                Ok(())
            })?;
            if old {
                return Ok(DiskLook::Old);
            }
            let Some(merge) = merge else {
                return Ok(DiskLook::Done);
            };
            let merged = merge.run()?;
            let by = self.state().disk;
            match self.take_in(b, doc, by, merged)? {
                Took::In | Took::Apart => return Ok(DiskLook::Done),
                Took::Changed => {}
                // the document knows the text of the branch before again
                Took::LookAgain => began = self.state().docs.get(doc)?.disk(),
            }
        }
    }

    fn take_in(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        by: WriterId,
        merged: skjal::Merged,
    ) -> villa::Result<Took> {
        let _turn = self.shared.writer.enter(b);
        let took = skjal::take_in(b, &Door { store: self, doc }, by, merged)?;
        self.publish(doc)?;
        Ok(took)
    }

    /// The user keeps their text of document DOC: where both changed the same lines theirs stay, and the lines that only the
    /// file changed come in, as one step that one undo takes back with the choice. With another question, or when the two
    /// cannot be merged ([`Document::keeps_whole`]), the whole text stays. The next save writes it over what the file has. The
    /// texts are compared here with no lock held.
    pub fn keep_mine(&self, b: &saman::Blocking, doc: DocId) -> villa::Result<()> {
        loop {
            let merge = self.state().docs.get(doc)?.mine();
            let Some(merge) = merge else {
                break;
            };
            if self.take_in(b, doc, self.me(), merge.run()?)? != Took::Changed {
                return Ok(());
            }
        }
        let _turn = self.shared.writer.enter(b);
        skjal::keep_mine_in(b, &Door { store: self, doc })?;
        self.publish(doc)
    }

    /// The user takes the file's text for document DOC. With KEEP its own text is on the disk before it goes: it is kept
    /// under that folder for that reason, and what is typed while this runs is kept too. Without KEEP no copy of it is
    /// made: it is gone. False: with KEEP, a text has a secret inside, so no copy of it was made and the document has its
    /// text still.
    pub fn take_file(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        keep: Option<(&Path, WhyKept)>,
    ) -> villa::Result<bool> {
        let mut kept: Option<KeptId> = None;
        loop {
            let both = {
                let s = self.state();
                let d = s.docs.get(doc)?;
                match keep {
                    Some((root, why)) => {
                        let keeping = d.keeping(why).map(|keeping| (root, keeping));
                        d.theirs().zip(keeping.map(Some))
                    }
                    None => d.theirs().map(|merge| (merge, None)),
                }
            };
            let Some((merge, keeping)) = both else {
                return Ok(true);
            };
            if let Some((root, keeping)) = keeping {
                if keeping.holds_secret()? {
                    // the copy of the round before goes too: the document has its text still
                    if let Some(old) = kept.take() {
                        KeptText::came_back(b, root, &old)?;
                    }
                    return Ok(false);
                }
                let id = keeping.run(b, root)?;
                if let Some(old) = kept.replace(id) {
                    // the text of now has all that this one has
                    KeptText::came_back(b, root, &old)?;
                }
            }
            let by = self.state().disk;
            if self.take_in(b, doc, by, merge.run()?)? != Took::Changed {
                return Ok(true);
            }
        }
    }

    /// A text of document DOC that was kept under ROOT when its branch went away comes back, when the document has that
    /// branch again and nothing unsaved. Whether one did.
    pub fn give_back(&self, b: &saman::Blocking, doc: DocId, root: &Path) -> villa::Result<bool> {
        let place = self.state().docs.get(doc)?.waits_for();
        let Some((path, head)) = place else {
            return Ok(false);
        };
        let Some((id, kept)) = skjal::waiting(b, root, &path, &head)? else {
            return Ok(false);
        };
        let giving = self.state().docs.get(doc)?.giving_back(kept);
        let Some(giving) = giving else {
            return Ok(false);
        };
        let given = giving.run()?;
        {
            let _turn = self.shared.writer.enter(b);
            let me = self.me();
            if !skjal::give_back_in(b, &Door { store: self, doc }, me, given)? {
                return Ok(false);
            }
            self.landed(doc, me, None)?;
        }
        let journal = self.state().docs.get(doc)?.journal_sync();
        if let Some(journal) = journal {
            journal.sync(b)?;
        }
        KeptText::came_back(b, root, &id)?;
        Ok(true)
    }

    /// Wait until every document's journal is on disk (a close, a test's restart): the handles are taken under the
    /// lock, the wait is made off it. A journal that failed does not stop the others; the last failure is given.
    pub fn sync_journals(&self, b: &saman::Blocking) -> villa::Result<()> {
        let handles: Vec<skjal::JournalSync> = saman::lock(&self.shared.state)
            .docs
            .iter()
            .filter_map(Document::journal_sync)
            .collect();
        let mut done = Ok(());
        for h in handles {
            done = h.sync(b).and(done);
        }
        done
    }

    /// Why the text of document DOC that is typed now is only in memory ([`Document::trouble`]).
    pub fn trouble(&self, doc: DocId) -> Option<skra::Trouble> {
        saman::lock(&self.shared.state)
            .docs
            .get(doc)
            .ok()?
            .trouble()
    }

    /// The journal of document DOC is tried again when it failed: it starts with the whole text of now.
    pub(crate) fn keep(&self, b: &saman::Blocking, doc: DocId) -> villa::Result<()> {
        let _turn = self.shared.writer.enter(b);
        skjal::keep_in(b, &Door { store: self, doc })
    }

    /// The history takes what the journal of document DOC has of saved changes, and the journal keeps only the text that is
    /// not saved ([`skjal::hand_over_in`]). False when some of it could not be done now.
    pub fn hand_over(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        aside: skra::Aside,
    ) -> villa::Result<bool> {
        let _turn = self.shared.writer.enter(b);
        skjal::hand_over_in(b, &Door { store: self, doc }, aside)
    }

    /// Whether an undo step of document DOC has TEXT. The steps are looked through with no lock held.
    pub fn undo_has(&self, doc: DocId, text: &str) -> villa::Result<bool> {
        let look = self.state().docs.get(doc)?.undo_look();
        Ok(!look.run(text).is_empty())
    }

    /// The undo steps of document DOC that have TEXT go, and those below them. OLDER: the older changes of its file, which
    /// the undo goes on into, had it too.
    pub fn forget_undo(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        text: &str,
        older: bool,
    ) -> villa::Result<()> {
        // no step comes in between the look and the change
        let _turn = self.shared.writer.enter(b);
        let look = self.state().docs.get(doc)?.undo_look();
        let hits = look.run(text);
        self.change(doc, |d| {
            d.forget_undo(&hits, older);
            Ok(())
        })
        .map(|_| ())
    }

    /// The event numbers of the documents' set.
    pub fn seq_space(&self) -> skjal::SeqSpace {
        saman::lock(&self.shared.state).docs.seq_space()
    }

    /// Edits written through the one writer.
    pub fn writes(&self) -> u64 {
        saman::lock(&self.shared.state).writes
    }
}

impl Surface for DocStore {
    fn text(&self, doc: u64, start: usize, end: usize) -> villa::Result<String> {
        let s = self.state();
        let buf = s.docs.get(DocId(doc))?.buffer();
        let n = buf.len_chars();
        let from = start.min(n);
        Ok(buf.slice(from..end.clamp(from, n)))
    }

    fn language(&self, doc: u64) -> villa::Result<String> {
        Ok(self.state().docs.get(DocId(doc))?.language.0.clone())
    }

    fn writers(&self, doc: u64) -> villa::Result<Vec<WriterId>> {
        Ok(self.state().docs.get(DocId(doc))?.writers())
    }

    fn edit(
        &mut self,
        b: &saman::Blocking,
        doc: u64,
        by: WriterId,
        at: usize,
        del: usize,
        ins: String,
    ) -> villa::Result<()> {
        DocStore::edit(self, b, DocId(doc), by, Edit { at, del, ins }).map(|_| ())
    }

    fn cursors(&self, view: u64) -> villa::Result<Vec<(usize, usize)>> {
        let s = self.state();
        let v = s.view(view)?;
        let sels = v.cursors.get(s.me, s.docs.get(v.doc)?.buffer())?;
        Ok(sels.iter().map(|x| (x.anchor, x.head)).collect())
    }

    fn projection(&self, view: u64, rows: Range<usize>) -> villa::Result<String> {
        let s = self.state();
        let v = s.view(view)?;
        Ok(s.docs.get(v.doc)?.text(rows))
    }
}
