//! The owner of the pieces in the editor: one list for all windows and projects. [`Pieces::take`] is the one door in.
//!
//! The truth is [`PieceLog`], on a thread of its own, because it waits for the disk. An act goes there with a number, and
//! the answer has the whole list after that act. [`Pieces::rows`] is the list of the last answer with the acts on top
//! that have none yet, so a copy shows at once and nothing here can drift from the log.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use skra::pieces::{
    How, Keep, Limits, NewPiece, NoDisk, Origin, Piece, PieceId, PieceIds, PieceLog, PieceState,
    Taken, Use,
};

use crate::inbox::Post;
use crate::link::Msg;

/// The settings of the limits begin with this.
pub const PREFIX: &str = "clipboard.";

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// If the disk may have a text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Private {
    Normal,
    /// Git ignores its file: it ends with the program.
    Ignored,
    /// Its file is on the user's list, or its text has the secret mark: it is not kept at all.
    Denied,
}

/// A text that is on the clipboard and that the pieces do not have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotKept {
    Secret,
    TooLarge { bytes: u64 },
}

/// What the user did. It has no `Debug`: a text of the user must not get into a log.
pub enum Act {
    /// A text was copied, cut, killed or pasted from another program.
    New {
        how: How,
        origin: Origin,
        parts: Vec<u64>,
        text: Arc<str>,
        /// None: it is asked, and the piece is in memory until [`Act::Answered`].
        private: Option<Private>,
    },
    /// The answer for the piece that [`Act::New`] gave.
    Answered(PieceId, Private),
    /// The kill that made this piece went on: a new piece has all of its text.
    Grown(PieceId),
    /// The clipboard has another program's text now.
    ClipboardLost,
    /// The piece was copied from the list.
    Used(PieceId),
    /// The user pins the piece, or takes its pin away.
    Pin {
        id: PieceId,
        on: bool,
    },
    /// The user gives the piece a name, which pins it too. An empty one takes its name away.
    Name {
        id: PieceId,
        name: String,
    },
    /// A new piece has the text of this one and more: this one goes, and nothing brings it back.
    Joined(PieceId),
    /// The user deletes this text everywhere: each piece that has it inside goes, and nothing brings it back.
    Forget(Arc<str>),
    /// The view with the number `view` ([`super::view::Views`]) deletes a piece.
    Delete {
        id: PieceId,
        view: u64,
    },
    BringBack {
        id: PieceId,
        view: u64,
    },
    /// The view is closed: what it deleted cannot come back.
    ViewClosed(u64),
    Pause(bool),
    Limits(Limits),
}

/// What the thread does, in the order of the acts.
enum Job {
    New {
        new: NewPiece,
        keep: Keep,
        asked: bool,
    },
    Answered(PieceId, Private),
    Leave(PieceId),
    Top(PieceId),
    Pin(PieceId, bool),
    Name(PieceId, String),
    Delete(PieceId),
    BringBack {
        piece: Piece,
        id: PieceId,
    },
    Limits(Limits),
}

struct Sent {
    number: u64,
    now_ms: u64,
    job: Job,
}

/// The answer to a job.
struct Told {
    /// The number of the job; 0 for the log as it was read.
    number: u64,
    pieces: Vec<Piece>,
    no_disk: Option<NoDisk>,
    deleted: Option<Deleted>,
}

struct Deleted {
    id: PieceId,
    got: villa::Result<Piece>,
}

/// What an act changes in the list before its answer.
enum Ahead {
    /// The piece, at the place of its time.
    In(Piece),
    Top(PieceId),
    /// The piece with this id is this one now, at its place.
    Now(Piece),
    Out(PieceId),
}

/// A piece that the view with the number `view` deleted and can bring back. Only the memory has it.
struct Back {
    view: u64,
    piece: Piece,
}

pub struct Pieces {
    /// The log's list at the last answer, the oldest use first.
    kept: Vec<Piece>,
    no_disk: Option<NoDisk>,
    ahead: VecDeque<(u64, Ahead)>,
    /// The numbers of the last act and of the last answer.
    sent: u64,
    answered: u64,
    /// None after the end.
    work: Option<(mpsc::Sender<Sent>, JoinHandle<()>)>,
    told: mpsc::Receiver<Told>,
    ids: PieceIds,
    limits: Limits,
    paused: bool,
    /// The text that the clipboard has, with the id of its copy.
    on_clipboard: Option<(PieceId, Arc<str>)>,
    not_kept: Option<NotKept>,
    /// The deletes with no answer yet, each with the view that asked.
    deleting: Vec<(PieceId, u64)>,
    back: Vec<Back>,
    /// Why the last delete of a piece did not work.
    failed: BTreeMap<PieceId, String>,
    /// The pieces of files that are perhaps private: the answer is still to come.
    asked: BTreeSet<PieceId>,
    revision: u64,
}

/// The limits that SETTINGS say.
pub fn limits(settings: &skipan::Settings) -> villa::Result<Limits> {
    let ships = Limits::default();
    // each of them is 1 or more, by its definition
    let read = |key: &str| settings.get::<i64>(key).map(i64::unsigned_abs);
    let bytes = read("clipboard.limit-mib")? << 20;
    Ok(Limits {
        pieces: read("clipboard.pieces")? as usize,
        bytes,
        largest: ships.largest.min(bytes),
        age_ms: Some(read("clipboard.days")? * DAY_MS),
        part: ships.part,
    })
}

/// Whether PIECE has TEXT inside, in its name too.
fn has(piece: &Piece, text: &str) -> bool {
    let name = piece.name.as_deref();
    piece.text.contains(text) || name.is_some_and(|n| n.contains(text))
}

/// The time now, as the pieces have it.
pub(super) fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Pieces {
    /// The pieces of the folder DIR (none: only the memory has them), read on their thread. POST wakes the UI thread for
    /// each answer.
    pub fn start(
        b: &saman::Blocking,
        dir: Option<PathBuf>,
        limits: Limits,
        post: Post<Msg>,
    ) -> villa::Result<Pieces> {
        let (jobs, todo) = mpsc::channel();
        let (tell, told) = mpsc::channel();
        let thread = saman::spawn_thread("app:pieces", move |b| {
            Thread {
                waits: HashMap::new(),
                tell,
                post,
            }
            .run(b, dir, limits, &todo);
        })?;
        Ok(Pieces {
            kept: Vec::new(),
            no_disk: None,
            ahead: VecDeque::new(),
            sent: 0,
            answered: 0,
            work: Some((jobs, thread)),
            told,
            ids: PieceIds::new_run(b)?,
            limits,
            paused: false,
            on_clipboard: None,
            not_kept: None,
            deleting: Vec::new(),
            back: Vec::new(),
            failed: BTreeMap::new(),
            asked: BTreeSet::new(),
            revision: 0,
        })
    }

    /// ACT happened. The piece that it made, if it made one.
    pub fn take(&mut self, act: Act) -> Option<PieceId> {
        self.revision += 1;
        match act {
            Act::New {
                how,
                origin,
                parts,
                text,
                private,
            } => {
                let id = self.ids.next_id();
                let new = NewPiece {
                    id,
                    how,
                    origin,
                    parts,
                    text,
                };
                return self.new_piece(new, private).then_some(id);
            }
            Act::Answered(id, private) => {
                self.asked.remove(&id);
                let denied = private == Private::Denied;
                if denied && self.on_clipboard.as_ref().is_some_and(|(of, _)| *of == id) {
                    self.on_clipboard = None;
                    self.not_kept = Some(NotKept::Secret);
                }
                self.send(Job::Answered(id, private), denied.then_some(Ahead::Out(id)));
            }
            Act::ClipboardLost => self.clipboard_has(None, None),
            Act::Grown(id) => {
                self.asked.remove(&id);
                self.send(Job::Leave(id), Some(Ahead::Out(id)));
            }
            Act::Used(id) => {
                let rows = self.rows();
                let row = rows.iter().find(|p| p.id == id);
                let has = row.map(|p| (id, Arc::clone(&p.text)));
                self.clipboard_has(has, None);
                self.send(Job::Top(id), Some(Ahead::Top(id)));
            }
            Act::Pin { id, on } => {
                let state = if on {
                    PieceState::Pinned
                } else {
                    PieceState::Kept
                };
                let ahead = self.changed(id, |p| p.state = state);
                self.send(Job::Pin(id, on), ahead);
            }
            Act::Name { id, name } => {
                let ahead = self.changed(id, |p| {
                    p.name = (!name.is_empty()).then(|| name.clone());
                    if p.name.is_some() {
                        p.state = PieceState::Pinned;
                    }
                });
                self.send(Job::Name(id, name), ahead);
            }
            Act::Joined(id) => self.send(Job::Delete(id), Some(Ahead::Out(id))),
            Act::Forget(text) => {
                self.back.retain(|b| !has(&b.piece, &text));
                let rows = self.rows().into_iter();
                let gone: Vec<PieceId> = rows.filter(|p| has(p, &text)).map(|p| p.id).collect();
                for id in gone {
                    self.send(Job::Delete(id), Some(Ahead::Out(id)));
                }
            }
            Act::Delete { id, view } => {
                self.failed.remove(&id);
                self.deleting.push((id, view));
                self.send(Job::Delete(id), None);
            }
            Act::BringBack { id, view } => {
                let mut back = self.back.iter();
                let at = back.position(|b| b.view == view && b.piece.id == id)?;
                let piece = self.back.remove(at).piece;
                let id = self.ids.next_id();
                let ahead = Ahead::In(Piece {
                    id,
                    ..piece.clone()
                });
                self.send(Job::BringBack { piece, id }, Some(ahead));
                return Some(id);
            }
            Act::ViewClosed(view) => {
                self.back.retain(|b| b.view != view);
                self.deleting.retain(|(_, by)| *by != view);
            }
            Act::Pause(on) => self.paused = on,
            Act::Limits(limits) => {
                self.limits = limits;
                self.send(Job::Limits(limits), None);
            }
        }
        None
    }

    /// The piece ID as CHANGE makes it, in the list before the answer.
    fn changed(&self, id: PieceId, change: impl FnOnce(&mut Piece)) -> Option<Ahead> {
        let mut piece = self.rows().into_iter().find(|p| p.id == id)?.clone();
        change(&mut piece);
        Some(Ahead::Now(piece))
    }

    /// The clipboard has this text, with the id of its copy, or one that is no piece for the reason NOT_KEPT.
    fn clipboard_has(&mut self, text: Option<(PieceId, Arc<str>)>, not_kept: Option<NotKept>) {
        self.on_clipboard = text;
        self.not_kept = not_kept;
    }

    /// NEW goes into the list, if it may; whether it did. What a text holds counts beside what PRIVATE says of its file.
    fn new_piece(&mut self, new: NewPiece, private: Option<Private>) -> bool {
        let bytes = new.text.len() as u64;
        // a text above the limit is not kept in any case, so it is not read
        let large = bytes > self.limits.largest;
        let secret = private == Some(Private::Denied)
            || (!large && stig::secret::content(new.text.as_bytes()));
        let not_kept = if secret {
            Some(NotKept::Secret)
        } else if large {
            Some(NotKept::TooLarge { bytes })
        } else {
            None
        };
        let kept = not_kept.is_none() && !self.paused;
        // a kill does not touch the clipboard, and an edit of a piece neither
        if matches!(new.how, How::Copied | How::Cut | How::Pasted) {
            let has = not_kept.is_none().then(|| (new.id, Arc::clone(&new.text)));
            self.clipboard_has(has, not_kept);
        }
        if !kept {
            return false;
        }
        let now_ms = now_ms();
        let newest = self.rows().first().map_or(0, |p| p.used.time_ms);
        let keep = match private {
            Some(Private::Normal) => Keep::Disk,
            _ => Keep::Memory,
        };
        let ahead = Ahead::In(Piece {
            id: new.id,
            used: Use {
                time_ms: now_ms.max(newest),
                how: new.how,
                origin: new.origin.clone(),
                parts: new.parts.clone(),
            },
            text: Arc::clone(&new.text),
            name: None,
            state: PieceState::Kept,
            keep,
        });
        let asked = private.is_none();
        if asked {
            self.asked.insert(new.id);
        }
        self.send(Job::New { new, keep, asked }, Some(ahead));
        true
    }

    /// JOB goes to the thread; the list shows AHEAD until its answer comes.
    fn send(&mut self, job: Job, ahead: Option<Ahead>) {
        let Some((jobs, _)) = &self.work else {
            return;
        };
        let number = self.sent + 1;
        let sent = Sent {
            number,
            now_ms: now_ms(),
            job,
        };
        if jobs.send(sent).is_err() {
            tracing::error!("the thread of the clipboard's pieces is gone");
            return;
        }
        self.sent = number;
        self.ahead.extend(ahead.map(|a| (number, a)));
    }

    /// Takes the answers that came ([`Msg::Pieces`]). It does not wait.
    pub fn answers(&mut self) {
        while let Ok(told) = self.told.try_recv() {
            self.answered = told.number;
            self.kept = told.pieces;
            self.no_disk = told.no_disk;
            while self.ahead.front().is_some_and(|(n, _)| *n <= told.number) {
                self.ahead.pop_front();
            }
            let Some(Deleted { id, got }) = told.deleted else {
                continue;
            };
            let by = self.deleting.iter().position(|(of, _)| *of == id);
            let by = by.map(|at| self.deleting.remove(at).1);
            match got {
                Ok(piece) => self.back.extend(by.map(|view| Back { view, piece })),
                Err(e) => {
                    self.failed.insert(id, e.to_string());
                }
            }
        }
        let kept = &self.kept;
        self.failed.retain(|id, _| kept.iter().any(|p| p.id == *id));
        self.revision += 1;
    }

    /// The pieces, the newest use first.
    pub fn rows(&self) -> Vec<&Piece> {
        let mut rows: Vec<&Piece> = self.kept.iter().collect();
        for (_, ahead) in &self.ahead {
            match ahead {
                Ahead::In(piece) => {
                    let time_ms = piece.used.time_ms;
                    let at = rows.partition_point(|p| p.used.time_ms <= time_ms);
                    rows.insert(at, piece);
                }
                Ahead::Top(id) => {
                    if let Some(at) = rows.iter().position(|p| p.id == *id) {
                        let piece = rows.remove(at);
                        rows.push(piece);
                    }
                }
                Ahead::Now(piece) => {
                    if let Some(at) = rows.iter().position(|p| p.id == piece.id) {
                        rows[at] = piece;
                    }
                }
                Ahead::Out(id) => rows.retain(|p| p.id != *id),
            }
        }
        rows.reverse();
        rows
    }

    /// The pieces with no pin, each with its text.
    pub fn unpinned(&self) -> Vec<(PieceId, Arc<str>)> {
        let rows = self.rows().into_iter();
        rows.filter(|p| p.state != PieceState::Pinned)
            .map(|p| (p.id, Arc::clone(&p.text)))
            .collect()
    }

    /// How many pieces have TEXT inside, those that a view can bring back too.
    pub fn with_text(&self, text: &str) -> usize {
        let back = self.back.iter().map(|b| &b.piece);
        self.rows()
            .into_iter()
            .chain(back)
            .filter(|p| has(p, text))
            .count()
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The pieces that the view with the number VIEW deleted and can bring back.
    pub fn deleted_in(&self, view: u64) -> impl Iterator<Item = &Piece> {
        let mine = self.back.iter().filter(move |b| b.view == view);
        mine.map(|b| &b.piece)
    }

    /// Why the last delete of the piece did not work; it is still in the list.
    pub fn could_not_delete(&self, id: PieceId) -> Option<&str> {
        self.failed.get(&id).map(String::as_str)
    }

    /// Whether the last copy or paste gave the clipboard TEXT, and nothing says that it has another one since.
    pub fn on_clipboard(&self, text: &str) -> bool {
        self.on_clipboard
            .as_ref()
            .is_some_and(|(_, t)| **t == *text)
    }

    /// Whether that text has TEXT inside.
    pub fn clipboard_holds(&self, text: &str) -> bool {
        let own = self.on_clipboard.as_ref();
        own.is_some_and(|(_, t)| t.contains(text))
    }

    /// The text that is on the clipboard and that is no piece.
    pub fn not_kept(&self) -> Option<NotKept> {
        self.not_kept
    }

    /// Why the disk does not have the newest pieces; none when it has them.
    pub fn no_disk(&self) -> Option<&NoDisk> {
        self.no_disk.as_ref()
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Whether it is not known yet if the file of the piece is private.
    pub fn asked(&self, id: PieceId) -> bool {
        self.asked.contains(&id)
    }

    /// A number that is another one after each change of the pieces.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether an act has no answer yet.
    pub fn waits(&self) -> bool {
        self.answered < self.sent
    }

    /// Waits until each act so far is on the disk, and ends the thread. The run loop calls it when the editor ends.
    pub fn end(&mut self, b: &saman::Blocking) {
        if let Some((jobs, thread)) = self.work.take() {
            drop(jobs);
            if saman::join(b, thread).is_err() {
                tracing::error!("the thread of the clipboard's pieces ended with a panic");
            }
        }
    }

    /// The pieces are MADE, and their thread does not know of them: a made-up state of a picture. No view has the ones that
    /// are gone yet ([`Pieces::hold_gone_in`]).
    pub(crate) fn hold_made(&mut self, made: Made) {
        self.kept = made.pieces;
        let back = made.gone.into_iter();
        self.back = back.map(|piece| Back { view: 0, piece }).collect();
        self.failed = made.failed.into_iter().collect();
        self.asked = made.asked.into_iter().collect();
        self.no_disk = made.no_disk;
        self.not_kept = made.not_kept;
        self.paused = made.paused;
        self.revision += 1;
    }

    /// The view with the number VIEW deleted the made-up pieces that are gone.
    pub(crate) fn hold_gone_in(&mut self, view: u64) {
        for back in &mut self.back {
            back.view = view;
        }
        self.revision += 1;
    }
}

/// A made-up state of the pieces ([`Pieces::hold_made`]).
#[derive(Default)]
pub(crate) struct Made {
    /// The oldest use first.
    pub pieces: Vec<Piece>,
    pub gone: Vec<Piece>,
    /// The piece that could not be deleted, and why.
    pub failed: Option<(PieceId, String)>,
    /// The piece whose file is perhaps private.
    pub asked: Option<PieceId>,
    pub no_disk: Option<NoDisk>,
    pub not_kept: Option<NotKept>,
    pub paused: bool,
}

/// A copy that waits for the word on its file.
struct Wait {
    /// The piece that has the text: perhaps one that the list had before.
    at: PieceId,
    used: Use,
}

/// The thread that has the log.
struct Thread {
    waits: HashMap<PieceId, Wait>,
    tell: mpsc::Sender<Told>,
    post: Post<Msg>,
}

/// The word PRIVATE came for the copy ID, which WAIT is about.
fn judged(
    b: &saman::Blocking,
    log: &mut PieceLog,
    (id, Wait { at, used }): (PieceId, Wait),
    private: Private,
    now_ms: u64,
) {
    // the user can delete the piece before the answer comes
    let Some(piece) = log.pieces().iter().find(|p| p.id == at).cloned() else {
        return;
    };
    // a paste says nothing new of a text that the list has
    let pasted = used.how == How::Pasted && at != id;
    if private == Private::Normal {
        if !pasted {
            said(log.keep(b, at, used));
        }
        return;
    }
    if at == id {
        if private == Private::Denied {
            log.leave(id);
        }
        return;
    }
    // the text of another program was read before it went into this private file: that piece goes by the file too
    let outside = matches!(piece.used.origin, Origin::Outside { .. });
    if !pasted || !outside || piece.state == PieceState::Pinned {
        return;
    }
    match log.delete(b, at) {
        Err(e) => tracing::warn!("a piece of a private text stays: {e}"),
        Ok(_) if private == Private::Denied => {}
        Ok(piece) => {
            let new = NewPiece {
                id,
                how: piece.used.how,
                origin: piece.used.origin,
                parts: piece.used.parts,
                text: piece.text,
            };
            log.add(b, new, Keep::Memory, now_ms);
        }
    }
}

impl Thread {
    fn run(
        mut self,
        b: &saman::Blocking,
        dir: Option<PathBuf>,
        limits: Limits,
        todo: &mpsc::Receiver<Sent>,
    ) {
        let mut log = match dir {
            None => PieceLog::in_memory(limits),
            Some(dir) => {
                let log = PieceLog::open(b, &dir, limits, now_ms());
                self.tell(0, &log, None);
                log
            }
        };
        while let Ok(sent) = saman::recv(b, todo) {
            let deleted = self.job(b, &mut log, sent.job, sent.now_ms);
            self.tell(sent.number, &log, deleted);
        }
    }

    fn tell(&self, number: u64, log: &PieceLog, deleted: Option<Deleted>) {
        let told = Told {
            number,
            pieces: log.pieces().to_vec(),
            no_disk: log.no_disk(),
            deleted,
        };
        // the acts that are left go to the disk also when the UI is gone
        if self.tell.send(told).is_ok() {
            self.post.send(Msg::Pieces);
        }
    }

    fn job(
        &mut self,
        b: &saman::Blocking,
        log: &mut PieceLog,
        job: Job,
        now_ms: u64,
    ) -> Option<Deleted> {
        match job {
            Job::New { new, keep, asked } => {
                let (id, how) = (new.id, new.how);
                let used = Use {
                    time_ms: now_ms,
                    how,
                    origin: new.origin.clone(),
                    parts: new.parts.clone(),
                };
                let answer = log.add(b, new, keep, now_ms);
                let gone = &answer.gone;
                self.waits
                    .retain(|_, w| !gone.iter().any(|(gone, _)| *gone == w.at));
                if let Taken::New(at) | Taken::Known(at) = answer.taken
                    && asked
                {
                    self.waits.insert(id, Wait { at, used });
                }
            }
            Job::Answered(id, private) => {
                if let Some(wait) = self.waits.remove(&id) {
                    judged(b, log, (id, wait), private, now_ms);
                }
            }
            Job::Leave(id) => {
                // a text that the list had before stays, as the piece that it was
                let at = self.waits.remove(&id).map_or(id, |w| w.at);
                if at == id {
                    log.leave(id);
                }
            }
            Job::Top(id) => said(log.top(b, id, now_ms)),
            Job::Pin(id, on) => said(log.pin(b, id, on)),
            Job::Name(id, name) => {
                said(log.name(b, id, &name));
                if !name.is_empty() {
                    said(log.pin(b, id, true));
                }
            }
            Job::Delete(id) => {
                let got = log.delete(b, id);
                return Some(Deleted { id, got });
            }
            Job::BringBack { piece, id } => {
                log.bring_back(b, piece, id, now_ms);
            }
            Job::Limits(limits) => {
                log.set_limits(b, limits, now_ms);
            }
        }
        None
    }
}

/// An act on a piece that a limit took meanwhile does nothing.
fn said(done: villa::Result<()>) {
    if let Err(e) = done {
        tracing::debug!("a piece of the clipboard: {e}");
    }
}
