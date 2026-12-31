//! How a copy, a cut, a kill and the text of another program come to the pieces ([`super::owner`]), and what the next paste
//! takes.
//!
//! A copy goes to the clipboard and to the pieces in the same turn. Only the hub knows if its file is private, so the hub is
//! asked for each copy, off this thread, and the piece waits in memory for the word. The mark of a secret text cannot wait:
//! it goes by the hub's last word for the open file, and before the first one by the file's name.
//!
//! A kill does not touch the clipboard. It is what the next paste takes as long as nothing was copied after it. The desktop
//! offers the same text again each time that a window gets the keyboard, so a new offer alone is no new copy: the hash of what
//! another program had there at the kill is compared with what it has at the paste.
//!
//! The text of another program is read when the user pastes it or opens the Clipboard; with the setting `clipboard.outside`
//! also at each new offer. Nothing here runs on a timer.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, mpsc};

use mynd::view::ViewModel;
use mynd::{Erase, Obj, Taken};
use runstav::methods::files::Privacy;
use skra::pieces::{How, Keep, Origin, PieceId, PieceState};

use super::owner::{Act, Private};
use super::rows::RowId;
use super::view::OUTSIDE;
use crate::frame::{App, Changed, WindowAct};
use crate::link::Msg;
use crate::paste::{AskPaste, Clip, Pasted};
use crate::private::{Answered, answered};
use crate::turn::Desktop;

/// The hash of a text of another program, once it was read; none when it could not be read.
pub(crate) type Before = Arc<OnceLock<Option<u64>>>;

/// The kills that follow each other at one place are one text. Its piece is only in memory until something else is done.
struct Run {
    os: u64,
    view: Obj<ViewModel>,
    /// The text and the cursors as the last kill left them.
    after: (u64, u64),
    /// The piece, and its file, which the hub is asked for at the end of the run.
    piece: Option<(PieceId, Option<PathBuf>)>,
}

/// A kill after which nothing was copied here.
struct Kill {
    taken: Arc<Taken>,
    run: Option<Run>,
    /// What another program had on the clipboard at the kill; none until the end of the turn. The read ends when the other
    /// part is dropped.
    before: Option<(Before, Option<Box<dyn Any>>)>,
    /// The clipboard has another offer since.
    moved: bool,
}

/// The newest text of another program that is read.
struct Look {
    number: u64,
    got: mpsc::Receiver<villa::Result<String>>,
    _stop: Box<dyn Any>,
}

/// What the hub's word on a file is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asker {
    /// The mark of the next copy only.
    Mark,
    Piece(PieceId),
}

#[derive(Default)]
pub(crate) struct Copies {
    /// The hub's last word for each open file, for the mark of the next copy. What the disk may have never goes by it.
    said: BTreeMap<PathBuf, Privacy>,
    /// The files that the hub has not judged. The first `asked` ones are in the question that is on its way.
    waits: Vec<(PathBuf, Asker)>,
    asked: usize,
    /// Something asks for another question after that one.
    again: bool,
    kill: Option<Kill>,
    /// The clipboard has another offer since the last turn.
    pub(crate) moved: bool,
    /// The user opened the Clipboard in this turn.
    pub(super) opened: bool,
    look: Option<Look>,
    last: u64,
    /// The newest text of another program that the pieces were told of, when nothing was copied here since.
    outside: Option<u64>,
    /// The clipboard has the text of another program.
    pub(crate) theirs: bool,
    /// The last paste, until another command ([`super::small::keeps_paste`]).
    pub(super) pasted: Option<LastPaste>,
    /// The piece that `M-y` put in the place of the last paste: the next pastes take it, until the next copy or kill.
    pub(super) chosen: Option<Arc<Taken>>,
}

/// A paste after which nothing was done.
#[derive(Clone, Copy)]
pub(super) struct LastPaste {
    pub os: u64,
    pub view: Obj<ViewModel>,
    /// The text and the cursors as it left them.
    after: (u64, u64),
    /// The hash of its text, and the row that it is from.
    pub same: u64,
    pub row: Option<RowId>,
}

impl Copies {
    /// Whether a text of the file PATH gets the mark of a secret now.
    pub(super) fn is_secret(&self, path: &Path) -> bool {
        match self.said.get(path) {
            Some(word) => *word == Privacy::Denied,
            None => stig::secret::named(&path.to_string_lossy()),
        }
    }

    /// The last kill, and what another program had on the clipboard then: for a paste that finds out which is newer.
    pub(crate) fn last_kill(&self) -> Option<(Arc<Taken>, Before)> {
        let kill = self.kill.as_ref()?;
        let (before, _) = kill.before.as_ref()?;
        Some((Arc::clone(&kill.taken), Arc::clone(before)))
    }

    /// Whether a text of another program is still read, or will be at the end of this turn.
    pub(super) fn looks(&self) -> bool {
        self.opened || self.look.is_some()
    }

    /// The last kill, when the clipboard has no other offer since.
    fn newest_kill(&self) -> Option<Arc<Taken>> {
        let kill = self.kill.as_ref();
        let kill = kill.filter(|k| !k.moved || k.before.is_none())?;
        Some(Arc::clone(&kill.taken))
    }
}

/// The hash of TEXT: to know the same text again in this run.
pub(crate) fn hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// The hash of what another program has on the clipboard (GOT), read on a thread of its own. The read ends when the second
/// part is dropped.
fn read_hash(got: villa::Result<Option<Pasted>>) -> (Before, Option<Box<dyn Any>>) {
    let before = Before::default();
    let (read, stop) = match got {
        Ok(Some(Pasted {
            clip, ours: false, ..
        })) => match clip {
            Clip::Now(text) => {
                before.get_or_init(|| Some(hash(&text)));
                return (before, None);
            }
            Clip::Later { read, stop } => (read, stop),
        },
        // nothing that is older than the kill
        _ => {
            before.get_or_init(|| None);
            return (before, None);
        }
    };
    let text = Arc::clone(&before);
    let started = saman::spawn_thread("app:offer", move |b| {
        let got = read(b).ok().map(|t| hash(&t));
        text.get_or_init(|| got);
    });
    if let Err(e) = started {
        tracing::warn!("the clipboard was not read: {e}");
        before.get_or_init(|| None);
    }
    (before, Some(stop))
}

impl App {
    /// The user copied or cut (HOW) TAKEN in view VIEW of window OS: the clipboard has it, and the pieces.
    pub(crate) fn copied(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        how: How,
        taken: &Taken,
    ) -> Changed {
        let origin = self.origin_of(view, taken.line);
        self.copied_from(os, how, origin, taken)
    }

    /// Where the text at LINE of view VIEW is.
    fn origin_of(&self, view: Obj<ViewModel>, line: usize) -> Origin {
        match self.file_of_view(view) {
            Some(path) => Origin::File {
                project: self.project_of(&path),
                path,
                line: line as u64,
                step: None,
            },
            None => Origin::Field,
        }
    }

    /// [`App::copied`] for a text that is from ORIGIN.
    pub(super) fn copied_from(
        &mut self,
        os: u64,
        how: How,
        origin: Origin,
        taken: &Taken,
    ) -> Changed {
        self.own_copy();
        let (piece, secret) = self.new_piece(how, origin.clone(), taken);
        if let Origin::File { path, .. } = origin {
            self.ask_copy(path, piece.map_or(Asker::Mark, Asker::Piece));
        }
        let text = Arc::from(taken.text.as_str());
        self.shell_act(os, WindowAct::CopyText { text, secret })
    }

    /// The user copied TEXT, a whole text of the file PATH that is in no view, in window OS.
    pub(crate) fn copied_text(&mut self, os: u64, path: &Path, text: String) -> Changed {
        let origin = Origin::File {
            project: self.project_of(path),
            path: path.to_path_buf(),
            line: 0,
            step: None,
        };
        let taken = Taken::of(vec![text], 0);
        self.docs.documents().on_clipboard(&taken);
        self.copied_from(os, How::Copied, origin, &taken)
    }

    /// The user copied WORDS that the editor itself shows, in window OS.
    pub(crate) fn copied_words(&mut self, os: u64, words: &str) -> Changed {
        let taken = Taken::of(vec![words.to_owned()], 0);
        self.docs.documents().on_clipboard(&taken);
        self.copied_from(os, How::Copied, Origin::Field, &taken)
    }

    /// The user copied the path PATH itself in window OS.
    pub(crate) fn copied_path(&mut self, os: u64, path: PathBuf) -> Changed {
        self.own_copy();
        let text = path.display().to_string();
        let origin = Origin::File {
            project: self.project_of(&path),
            path,
            line: 0,
            step: None,
        };
        self.pieces.take(Act::New {
            how: How::Copied,
            origin,
            parts: Vec::new(),
            text: Arc::from(text.as_str()),
            private: Some(Private::Normal),
        });
        self.shell_act(os, WindowAct::Copy(text))
    }

    /// The clipboard gets the text of the piece ID, which is from ORIGIN, from window OS.
    pub(super) fn copied_piece(
        &mut self,
        os: u64,
        id: PieceId,
        origin: &Origin,
        taken: &Taken,
    ) -> Changed {
        self.own_copy();
        self.pieces.take(Act::Used(id));
        let secret = match origin {
            Origin::File { path, .. } => self.copies.is_secret(path),
            _ => false,
        };
        let text = Arc::from(taken.text.as_str());
        self.shell_act(os, WindowAct::CopyText { text, secret })
    }

    /// TAKEN from ORIGIN goes to the pieces: the piece, and whether the text is a secret, which is no piece.
    fn new_piece(&mut self, how: How, origin: Origin, taken: &Taken) -> (Option<PieceId>, bool) {
        let private = self.private_of(&origin);
        let piece = self.take_piece(how, origin, taken, private);
        (piece, private == Some(Private::Denied))
    }

    /// If the disk may have a text from ORIGIN; none when only the hub knows.
    pub(super) fn private_of(&self, origin: &Origin) -> Option<Private> {
        match origin {
            Origin::File { path, .. } if self.copies.is_secret(path) => Some(Private::Denied),
            Origin::File { .. } => None,
            Origin::Outside { .. } => Some(Private::Normal),
            // nothing says that the disk may have it
            _ => Some(Private::Ignored),
        }
    }

    fn take_piece(
        &mut self,
        how: How,
        origin: Origin,
        taken: &Taken,
        private: Option<Private>,
    ) -> Option<PieceId> {
        self.pieces.take(Act::New {
            how,
            origin,
            parts: taken.sizes(),
            text: Arc::from(taken.text.as_str()),
            private,
        })
    }

    /// TAKEN from ORIGIN is a piece now, and the clipboard stays as it is. The hub is asked when PRIVATE is not known.
    pub(super) fn keep_piece(
        &mut self,
        how: How,
        origin: Origin,
        taken: &Taken,
        private: Option<Private>,
    ) -> Option<PieceId> {
        let piece = self.take_piece(how, origin.clone(), taken, private)?;
        if let (Origin::File { path, .. }, None) = (origin, private) {
            self.ask_copy(path, Asker::Piece(piece));
        }
        Some(piece)
    }

    /// The clipboard gets TAKEN from window OS, a text that the user made of pieces; PRIVATE says if the disk may have it.
    pub(super) fn copied_made(
        &mut self,
        os: u64,
        origin: Origin,
        taken: &Taken,
        private: Option<Private>,
    ) -> Changed {
        self.own_copy();
        self.keep_piece(How::Copied, origin, taken, private);
        let text = Arc::from(taken.text.as_str());
        let secret = private == Some(Private::Denied);
        self.shell_act(os, WindowAct::CopyText { text, secret })
    }

    /// `edit.copy-append` in view VIEW of window OS: the selection goes to the end of the newest piece, and the clipboard and
    /// the list have the two as one text.
    pub(crate) fn copy_append(&mut self, os: u64, view: Obj<ViewModel>) -> villa::Result<Changed> {
        if self.pieces.not_kept().is_some() {
            return Err(villa::Error::refused(
                "The newest text is not kept, so nothing can go to its end.",
            ));
        }
        let Some(taken) = self.docs.documents().copy_selection(view)? else {
            return Ok(Changed::Nothing);
        };
        let old = self.pieces.rows().first().map(|p| (*p).clone());
        let Some(old) = old else {
            return Ok(self.copied(os, view, How::Copied, &taken));
        };
        let from = self.origin_of(view, taken.line);
        let private = match self.private_of(&from) {
            Some(Private::Denied) => Some(Private::Denied),
            _ if old.keep == Keep::Memory => Some(Private::Ignored),
            private => private,
        };
        let joined = Taken::of(vec![format!("{}{}", old.text, taken.text)], 0);
        self.docs.documents().on_clipboard(&joined);
        self.own_copy();
        // the joined text begins where the old one does, but the file of the new part is the one that nobody knows yet
        let piece = self.take_piece(How::Copied, old.used.origin, &joined, private);
        if let Some(piece) = piece {
            if let (Origin::File { path, .. }, None) = (from, private) {
                self.ask_copy(path, Asker::Piece(piece));
            }
            if old.state != PieceState::Pinned {
                self.pieces.take(Act::Joined(old.id));
            }
        }
        let text = Arc::from(joined.text.as_str());
        let secret = private == Some(Private::Denied);
        Ok(self.shell_act(os, WindowAct::CopyText { text, secret }))
    }

    /// The hub is asked about the file PATH for ASKER.
    fn ask_copy(&mut self, path: PathBuf, asker: Asker) {
        let ask = (path, asker);
        // one that is on its way was asked before this
        if !self.copies.waits[self.copies.asked..].contains(&ask) {
            self.copies.waits.push(ask);
        }
        self.ask_copies();
    }

    /// The hub is asked about the files of the copies that wait, one question at a time. With no hub nothing is asked: the
    /// next connection does it.
    pub(crate) fn ask_copies(&mut self) {
        if self.copies.asked > 0 {
            self.copies.again = true;
            return;
        }
        if self.copies.waits.is_empty() {
            return;
        }
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        self.copies.asked = self.copies.waits.len();
        let files: BTreeSet<PathBuf> = self.copies.waits.iter().map(|w| w.0.clone()).collect();
        link.pool()
            .clone()
            .spawn("app:copies", async move {
                let told = answered(&link, files.into_iter().collect(), Vec::new()).await;
                link.tell(Msg::Copied(Box::new(told)));
            })
            .detach("a question ends with the hub's answer");
    }

    /// The hub answered. A copy with no word waits for the next question: the one of the next copy or connection.
    pub(crate) fn copies_told(&mut self, told: &Answered) {
        let asked = std::mem::take(&mut self.copies.asked);
        let asked: Vec<_> = self.copies.waits.drain(..asked).collect();
        self.hub_said(told);
        let mut left = Vec::new();
        for (path, asker) in asked {
            let word = told.files.iter().find(|(p, _)| *p == path);
            let private = match word.and_then(|(_, word)| *word) {
                Some(Privacy::Normal) => Private::Normal,
                Some(Privacy::Ignored) => Private::Ignored,
                Some(Privacy::Denied) => Private::Denied,
                Some(Privacy::NotKnown) | None => {
                    if asker != Asker::Mark {
                        left.push((path, asker));
                    }
                    continue;
                }
            };
            if let Asker::Piece(piece) = asker {
                self.pieces.take(Act::Answered(piece, private));
            }
        }
        left.append(&mut self.copies.waits);
        self.copies.waits = left;
        if std::mem::take(&mut self.copies.again) {
            self.ask_copies();
        }
    }

    /// What the hub said of files, for the marks of the next copies from the ones that are open.
    pub(crate) fn hub_said(&mut self, told: &Answered) {
        for (path, word) in &told.files {
            if let Some(word) = word.filter(|w| *w != Privacy::NotKnown) {
                self.copies.said.insert(path.clone(), word);
            }
        }
        let open: BTreeSet<PathBuf> = self.open_texts().into_iter().map(|t| t.0).collect();
        self.copies.said.retain(|path, _| open.contains(path));
    }

    /// A kill of WHAT in view VIEW of window OS. The clipboard stays as it is.
    pub(crate) fn kill_in(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        view: Obj<ViewModel>,
        what: Erase,
    ) -> villa::Result<()> {
        let goes_on = self.run_goes_on(os, view);
        let (docs, e) = (self.docs.documents(), &mut self.engine);
        let Some(mut taken) = docs.kill(b, e, view, what)? else {
            return Ok(());
        };
        self.copies.chosen = None;
        let mut before = None;
        let old = self.copies.kill.take_if(|_| goes_on);
        let before_it = what == Erase::WordBack;
        let joined = old.as_ref();
        let joined = joined.and_then(|k| k.taken.joined(&taken, before_it));
        match (old, joined) {
            (Some(old), Some(all)) => {
                taken = all;
                before = old.before.filter(|_| !old.moved);
                if let Some((piece, _)) = old.run.and_then(|r| r.piece) {
                    self.pieces.take(Act::Grown(piece));
                }
            }
            (old, _) => {
                if old.is_some() {
                    self.copies.kill = old;
                }
                self.end_kill();
            }
        }
        let origin = self.origin_of(view, taken.line);
        // blanks alone are no row, but the next paste has them
        let piece = if taken.text.trim().is_empty() {
            None
        } else {
            self.new_piece(How::Killed, origin.clone(), &taken).0
        };
        let path = match origin {
            Origin::File { path, .. } => Some(path),
            _ => None,
        };
        self.copies.kill = Some(Kill {
            taken: Arc::new(taken),
            run: self.place_of_run(view).map(|after| Run {
                os,
                view,
                after,
                piece: piece.map(|p| (p, path)),
            }),
            before,
            moved: false,
        });
        Ok(())
    }

    /// The version of the text of view VIEW, and how often its cursors were put somewhere.
    fn place_of_run(&self, view: Obj<ViewModel>) -> Option<(u64, u64)> {
        let docs = self.docs.docs();
        let doc = docs.view_doc(view).ok()?;
        let version = docs.text_doc(doc, |d| d.buffer().local_version()).ok()?;
        Some((version, docs.cursors_placed(view)))
    }

    /// Whether a kill in view VIEW of window OS goes on from the last one.
    fn run_goes_on(&self, os: u64, view: Obj<ViewModel>) -> bool {
        let run = self.copies.kill.as_ref().and_then(|k| k.run.as_ref());
        run.is_some_and(|r| {
            r.os == os
                && r.view == view
                && self.docs.docs().keys_view(os).is_none_or(|v| v == view)
                && self.place_of_run(view) == Some(r.after)
        })
    }

    /// Whether the hub or its name says that the file PATH is private.
    pub(crate) fn is_private(&self, path: &Path) -> bool {
        self.copies.said.get(path) == Some(&Privacy::Ignored) || self.copies.is_secret(path)
    }

    /// Whether words of the file PATH may show in another file: the hub said that it is not private.
    pub(crate) fn may_show_words(&self, path: &Path) -> bool {
        self.copies.said.get(path) == Some(&Privacy::Normal) && !self.copies.is_secret(path)
    }

    /// The run of kills ends: its text is whole, and the hub is asked if the disk may have it.
    fn end_run(&mut self) {
        let run = self.copies.kill.as_mut().and_then(|k| k.run.take());
        if let Some((piece, Some(path))) = run.and_then(|r| r.piece) {
            self.ask_copy(path, Asker::Piece(piece));
        }
    }

    /// The next paste takes the clipboard, not a kill.
    pub(super) fn end_kill(&mut self) {
        self.end_run();
        self.copies.kill = None;
    }

    /// This editor copies: what was there before is not the newest text any more.
    fn own_copy(&mut self) {
        self.end_kill();
        self.copies.outside = None;
        self.copies.look = None;
        self.copies.theirs = false;
        self.copies.chosen = None;
    }

    /// The piece with TEXT is deleted: the clipboard and the next paste have it no more. Window OS asks.
    pub(super) fn uncopy(&mut self, os: u64, text: &str) {
        if self
            .copies
            .kill
            .as_ref()
            .is_some_and(|k| k.taken.text == text)
        {
            self.end_kill();
        }
        if self.pieces.on_clipboard(text) {
            self.pieces.take(Act::ClipboardLost);
            self.shell_act(os, WindowAct::Uncopy);
        }
    }

    /// TEXT is deleted everywhere: what the next paste takes has it no more. Window OS asks.
    pub(crate) fn forget_copies(&mut self, os: u64, text: &str) {
        let kill = self.copies.kill.as_ref();
        if kill.is_some_and(|k| k.taken.text.contains(text)) {
            self.end_kill();
        }
        let chosen = self.copies.chosen.as_ref();
        if chosen.is_some_and(|t| t.text.contains(text)) {
            self.copies.chosen = None;
        }
        if self.pieces.clipboard_holds(text) {
            self.pieces.take(Act::ClipboardLost);
            self.shell_act(os, WindowAct::Uncopy);
        }
    }

    /// The paste that ASK says: what is the newest of the clipboard and the last kill, or the piece that `M-y` chose.
    pub(crate) fn paste_newest(
        &mut self,
        b: &saman::Blocking,
        ask: AskPaste,
        desk: &mut dyn Desktop,
    ) -> Changed {
        match self.own_newest() {
            Some(taken) => self.paste_kill(b, ask, &taken),
            None => self.paste_from(b, ask, desk.paste()),
        }
    }

    /// What a paste takes without the clipboard: the piece that `M-y` chose, or a kill that is newer than it.
    pub(crate) fn own_newest(&self) -> Option<Arc<Taken>> {
        let own = self.copies.chosen.clone();
        own.or_else(|| self.copies.newest_kill())
    }

    /// The user copied or cut (HOW) TEXT in a field of window OS. PRIVATE: the text goes to the clipboard with the mark of
    /// a secret and is no piece.
    pub(crate) fn copied_field(
        &mut self,
        os: u64,
        how: How,
        text: String,
        private: bool,
    ) -> Changed {
        let taken = Taken::of(vec![text], 0);
        self.docs.documents().on_clipboard(&taken);
        if private {
            self.own_copy();
            let text = Arc::from(taken.text.as_str());
            return self.shell_act(os, WindowAct::CopyText { text, secret: true });
        }
        self.copied_from(os, how, Origin::Field, &taken)
    }

    /// A text with the hash SAME went in at the cursors of view VIEW in window OS; ROW is its row, when a list had it.
    pub(crate) fn note_paste(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        same: u64,
        row: Option<RowId>,
    ) {
        self.copies.pasted = self.place_of_run(view).map(|after| LastPaste {
            os,
            view,
            after,
            same,
            row,
        });
    }

    /// The last paste of window OS, when nothing else was done after it.
    pub(super) fn last_paste(&self, os: u64) -> Option<LastPaste> {
        let last = self.copies.pasted.filter(|p| p.os == os)?;
        (self.place_of_run(last.view) == Some(last.after)).then_some(last)
    }

    /// TEXT of another program (SECRET: it has the mark) went in at view VIEW. OLDER is the kill that it is newer than.
    pub(crate) fn came_in(
        &mut self,
        view: Obj<ViewModel>,
        text: &str,
        secret: bool,
        older: Option<&Arc<Taken>>,
    ) {
        self.end_older(older);
        // the text of a private file is no piece, whoever wrote it
        let file = self.file_of_view(view);
        let secret = secret || file.as_deref().is_some_and(|p| self.copies.is_secret(p));
        self.outside_piece(text, secret, file);
    }

    /// [`App::came_in`] for a text that went into a field.
    pub(crate) fn came_into_field(&mut self, text: &str, secret: bool, older: Option<&Arc<Taken>>) {
        self.end_older(older);
        self.outside_piece(text, secret, None);
    }

    /// OLDER is the kill that a text of another program is newer than: it is over.
    fn end_older(&mut self, older: Option<&Arc<Taken>>) {
        let kill = self.copies.kill.as_ref();
        if kill.is_some_and(|k| older.is_some_and(|o| Arc::ptr_eq(o, &k.taken))) {
            self.end_kill();
        }
    }

    /// TEXT of another program goes to the pieces; INTO is the file that got it. One that is not kept now is no new copy at
    /// the next look either.
    fn outside_piece(&mut self, text: &str, secret: bool, into: Option<PathBuf>) {
        self.copies.outside = (!text.is_empty()).then(|| hash(text));
        if secret {
            // a piece that a look made of this text before it went into the private file
            let rows = self.pieces.rows();
            let known = rows.iter().find(|p| {
                *p.text == *text
                    && p.state != PieceState::Pinned
                    && matches!(p.used.origin, Origin::Outside { .. })
            });
            if let Some(id) = known.map(|p| p.id) {
                self.pieces.take(Act::Joined(id));
            }
        }
        let private = match &into {
            _ if secret => Some(Private::Denied),
            Some(_) => None,
            None => Some(Private::Normal),
        };
        let piece = self.pieces.take(Act::New {
            how: How::Pasted,
            origin: Origin::Outside { program: None },
            parts: Vec::new(),
            text: Arc::from(text),
            private,
        });
        if let (Some(path), Some(piece), None) = (into, piece, private) {
            self.ask_copy(path, Asker::Piece(piece));
        }
    }

    /// The start of a turn: the clipboard has perhaps another offer.
    pub(crate) fn note_offer(&mut self, desk: &mut dyn Desktop) {
        if !std::mem::take(&mut self.copies.moved) || desk.owns_clipboard() {
            return;
        }
        self.pieces.take(Act::ClipboardLost);
        self.copies.theirs = true;
        self.copies.chosen = None;
        if let Some(kill) = &mut self.copies.kill {
            kill.moved = true;
        }
        // the setting has a default, so it is always there
        self.copies.opened |= self.settings().get(OUTSIDE).unwrap_or(false);
    }

    /// The end of a turn: a run of kills that something else followed ends, and what another program has on the clipboard is
    /// read when a kill or the Clipboard asks for it.
    pub(crate) fn read_offers(&mut self, desk: &mut dyn Desktop) {
        let run = self.copies.kill.as_ref().and_then(|k| k.run.as_ref());
        if let Some((os, view)) = run.map(|r| (r.os, r.view))
            && !self.run_goes_on(os, view)
        {
            self.end_run();
        }
        if let Some(kill) = &mut self.copies.kill
            && kill.before.is_none()
        {
            kill.before = Some(read_hash(desk.paste()));
        }
        // in the pause nothing is taken, so nothing is read
        if std::mem::take(&mut self.copies.opened) && !self.pieces.paused() {
            self.look_at_offer(desk.paste());
        }
    }

    /// GOT is on the clipboard: the text of another program is a piece.
    fn look_at_offer(&mut self, got: villa::Result<Option<Pasted>>) {
        let Pasted { clip, secret, .. } = match got {
            Ok(Some(pasted)) if !pasted.ours => pasted,
            Ok(_) => return,
            Err(e) => {
                tracing::debug!("the clipboard was not read: {e}");
                return;
            }
        };
        if secret {
            // the mark says enough: the text is not read
            self.outside_piece("", true, None);
            return;
        }
        match clip {
            Clip::Now(text) => self.looked_at(&text),
            Clip::Later { read, stop } => {
                self.copies.last += 1;
                let number = self.copies.last;
                let (tx, got) = mpsc::channel();
                let post = self.post.clone();
                let started = saman::spawn_thread("app:offer", move |b| {
                    // nobody takes it when a newer look began
                    if tx.send(read(b)).is_ok() {
                        post.send(Msg::Offered(number));
                    }
                });
                match started {
                    Ok(_) => {
                        self.copies.look = Some(Look {
                            number,
                            got,
                            _stop: stop,
                        });
                    }
                    Err(e) => tracing::warn!("the clipboard was not read: {e}"),
                }
            }
        }
    }

    /// The read of look NUMBER ended.
    pub(crate) fn offer_came(&mut self, number: u64) {
        let Some(look) = self.copies.look.take_if(|l| l.number == number) else {
            return;
        };
        match look.got.try_recv() {
            Ok(Ok(text)) => self.looked_at(&text),
            Ok(Err(e)) => tracing::debug!("the clipboard was not read: {e}"),
            Err(_) => {}
        }
    }

    fn looked_at(&mut self, text: &str) {
        if !text.is_empty() && self.copies.outside != Some(hash(text)) {
            self.outside_piece(text, false, None);
        }
    }
}
