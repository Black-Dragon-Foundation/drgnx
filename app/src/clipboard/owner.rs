//! The owner of the pieces in the editor: one list for all windows and projects. [`Pieces::take`] is the one door in.
//!
//! The truth is [`PieceLog`], on a thread of its own, because it waits for the disk. An act goes there with a number, and
//! the answer has the whole list after that act. [`Pieces::rows`] is the list of the last answer with the acts on top
//! that have none yet, so a copy shows at once and nothing here can drift from the log.

use std::collections::{BTreeMap, HashMap, VecDeque};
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

/// What the user did.
#[derive(Debug)]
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
    /// The clipboard has another program's text now.
    ClipboardLost,
    /// The piece was copied from the list.
    Used(PieceId),
    /// The Clipboard view of window `os` deletes a piece.
    Delete {
        id: PieceId,
        os: u64,
    },
    BringBack {
        id: PieceId,
        os: u64,
    },
    /// The Clipboard view of the window is closed: what it deleted cannot come back.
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
    Top(PieceId),
    Delete {
        id: PieceId,
        os: u64,
    },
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
    os: u64,
    id: PieceId,
    got: villa::Result<Piece>,
}

/// What an act changes in the list before its answer.
enum Ahead {
    /// The piece, at the place of its time.
    In(Piece),
    Top(PieceId),
}

/// A piece that the view of window `os` deleted and can bring back. Only the memory has it.
struct Back {
    os: u64,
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
    not_kept: Option<NotKept>,
    back: Vec<Back>,
    failed: BTreeMap<PieceId, String>,
}

/// The limits that SETTINGS say.
pub fn limits(settings: &skipan::Settings) -> villa::Result<Limits> {
    let ships = Limits::default();
    let bytes = settings.get::<u64>("clipboard.limit-mib")? << 20;
    Ok(Limits {
        pieces: settings.get("clipboard.pieces")?,
        bytes,
        largest: ships.largest.min(bytes),
        age_ms: Some(settings.get::<u64>("clipboard.days")? * DAY_MS),
        part: ships.part,
    })
}

fn now_ms() -> u64 {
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
            not_kept: None,
            back: Vec::new(),
            failed: BTreeMap::new(),
        })
    }

    /// ACT happened. The piece that it made, if it made one.
    pub fn take(&mut self, _act: Act) -> Option<PieceId> {
        None
    }

    /// Takes the answers that came ([`Msg::Pieces`]). It does not wait.
    pub fn answers(&mut self) {}

    /// The pieces, the newest use first.
    pub fn rows(&self) -> Vec<&Piece> {
        Vec::new()
    }

    /// The pieces that the view of window OS deleted and can bring back.
    pub fn deleted_in(&self, os: u64) -> impl Iterator<Item = &Piece> {
        let mine = self.back.iter().filter(move |b| b.os == os);
        mine.map(|b| &b.piece)
    }

    /// Why the last delete of the piece did not work; it is still in the list.
    pub fn could_not_delete(&self, id: PieceId) -> Option<&str> {
        self.failed.get(&id).map(String::as_str)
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

    /// Whether an act has no answer yet.
    pub fn waits(&self) -> bool {
        self.answered < self.sent
    }

    /// Waits until each act so far is on the disk, and ends the thread. The run loop calls it when the editor ends.
    pub fn end(&mut self, b: &saman::Blocking) {
        if let Some((jobs, thread)) = self.work.take() {
            drop(jobs);
            if saman::block::join(b, thread).is_err() {
                tracing::error!("the thread of the clipboard's pieces ended with a panic");
            }
        }
    }
}

/// The thread that has the log.
struct Thread {
    /// The copies that wait for their answer: the piece that has the text, and how it was copied.
    waits: HashMap<PieceId, (PieceId, Use)>,
    tell: mpsc::Sender<Told>,
    post: Post<Msg>,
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
        while let Ok(sent) = saman::block::recv(b, todo) {
            let deleted = self.job(b, &mut log, sent.job, sent.now_ms);
            self.tell(sent.number, &log, deleted);
        }
    }

    fn tell(&self, number: u64, log: &PieceLog, deleted: Option<Deleted>) {
        let told = Told {
            number,
            pieces: log.pieces().to_vec(),
            no_disk: log.no_disk().filter(|why| *why != NoDisk::NoFolder),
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
                    .retain(|_, (id, _)| !gone.iter().any(|(gone, _)| gone == id));
                match answer.taken {
                    Taken::New(at) if asked => {
                        self.waits.insert(id, (at, used));
                    }
                    // a paste says nothing new of a text that the list has
                    Taken::Known(at) if asked && how != How::Pasted => {
                        self.waits.insert(id, (at, used));
                    }
                    _ => {}
                }
            }
            Job::Answered(id, private) => {
                if let Some((at, used)) = self.waits.remove(&id) {
                    match private {
                        Private::Normal => {
                            // the user can delete the piece before the answer comes
                            if log.pieces().iter().any(|p| p.id == at) {
                                said(log.keep(b, at, used));
                            }
                        }
                        Private::Ignored => {}
                        Private::Denied if at == id => log.leave(id),
                        Private::Denied => {}
                    }
                }
            }
            Job::Top(id) => said(log.top(b, id, now_ms)),
            Job::Delete { id, os } => {
                let got = log.delete(b, id);
                return Some(Deleted { os, id, got });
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
