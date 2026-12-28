//! The list of the pieces, its limits, and what each act writes.

use std::path::Path;
use std::sync::Arc;

use super::disk::Disk;
use super::record::Rec;
use super::{
    How, Keep, Limits, NewPiece, NoDisk, Piece, PieceEvent, PieceId, PieceState, Use, Why,
};
use crate::segment::Trouble;

/// What the log did with a text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Taken {
    New(PieceId),
    /// The list has this text already, as the piece of that id.
    Known(PieceId),
    /// It is above the limit of one piece and is not kept.
    TooLarge {
        bytes: u64,
    },
}

/// The answer to a new text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Answer {
    pub taken: Taken,
    /// The pieces that the limits took for it.
    pub gone: Vec<(PieceId, Why)>,
}

/// The pieces and their log. Each act changes the list first; a write that fails leaves the list as it is, and
/// [`PieceLog::no_disk`] says why the disk does not have it. Only [`PieceLog::delete`] waits for the disk before the
/// list changes.
pub struct PieceLog {
    /// The oldest use first. No piece here is `Gone`, and no text is here twice.
    pieces: Vec<Piece>,
    limits: Limits,
    disk: Result<Disk, NoDisk>,
    /// The records that the disk refused, in their order. The next write begins with them.
    waiting: Vec<Rec>,
    trouble: Option<Trouble>,
    cut: u64,
}

impl PieceLog {
    /// Reads the log in the folder `dir`, which is made when it is not there. With a log that cannot be used the
    /// answer keeps its pieces in memory only, and [`PieceLog::no_disk`] says why.
    pub fn open(b: &saman::Blocking, dir: &Path, limits: Limits, now_ms: u64) -> PieceLog {
        let mut log = PieceLog::in_memory(limits);
        let loaded = match Disk::open(b, dir, limits.part) {
            Ok(loaded) => loaded,
            Err(why) => {
                log.disk = Err(why);
                return log;
            }
        };
        log.cut = loaded.cut;
        log.pieces = loaded.pieces;
        for p in &mut log.pieces {
            // the clock went back since: with its later time the piece would stay on top and have no age
            p.used.time_ms = p.used.time_ms.min(now_ms);
        }
        log.pieces.sort_by_key(|p| p.used.time_ms);
        log.disk = Ok(loaded.disk);
        let (_, recs) = log.limit(now_ms);
        log.write(b, recs);
        if let Ok(disk) = &mut log.disk
            && let Err(e) = disk.sweep(b)
        {
            log.trouble = Some(Trouble::of(&e));
        }
        log
    }

    /// A log with no folder.
    pub fn in_memory(limits: Limits) -> PieceLog {
        PieceLog {
            pieces: Vec::new(),
            limits,
            disk: Err(NoDisk::NoFolder),
            waiting: Vec::new(),
            trouble: None,
            cut: 0,
        }
    }

    /// Why the disk does not have the newest pieces; none when it has them.
    pub fn no_disk(&self) -> Option<NoDisk> {
        match &self.disk {
            Err(why) => Some(why.clone()),
            Ok(_) => self.trouble.clone().map(NoDisk::Trouble),
        }
    }

    /// The bytes at the ends of the parts that the start could not read and cut off: a crash in a write leaves some.
    pub fn cut_bytes(&self) -> u64 {
        self.cut
    }

    /// The pieces, the oldest use first.
    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    /// Takes a text that was copied, cut or pasted now. A text that the list has goes to the top.
    ///
    /// A paste says nothing new about a text that the list has: it is the editor's own clipboard that comes back. So
    /// the piece keeps its place and its `keep`.
    pub fn add(&mut self, b: &saman::Blocking, new: NewPiece, keep: Keep, now_ms: u64) -> Answer {
        let bytes = new.text.len() as u64;
        if bytes > self.limits.largest {
            return Answer {
                taken: Taken::TooLarge { bytes },
                gone: Vec::new(),
            };
        }
        let time_ms = self.time_of_top(now_ms);
        let used = Use {
            time_ms,
            how: new.how,
            origin: new.origin,
            parts: new.parts,
        };
        let (piece, taken, mut recs) = match self.with_text(&new.text) {
            Some(at) => {
                let mut piece = self.pieces.remove(at);
                let known = Taken::Known(piece.id);
                if used.how == How::Pasted || (keep == Keep::Memory && piece.keep == Keep::Disk) {
                    piece.used.time_ms = time_ms;
                } else {
                    piece.used = used;
                }
                let recs = if piece.keep == Keep::Disk {
                    vec![top(&piece)]
                } else if keep == Keep::Disk && new.how != How::Pasted {
                    piece.keep = Keep::Disk;
                    whole(&piece)
                } else {
                    Vec::new()
                };
                (piece, known, recs)
            }
            None => {
                let piece = Piece {
                    id: new.id,
                    used,
                    text: new.text,
                    name: None,
                    state: PieceState::Kept,
                    keep,
                };
                let recs = match keep {
                    Keep::Disk => whole(&piece),
                    Keep::Memory => Vec::new(),
                };
                (piece, Taken::New(new.id), recs)
            }
        };
        self.pieces.push(piece);
        let (gone, more) = self.limit(now_ms);
        recs.extend(more);
        self.write(b, recs);
        Answer { taken, gone }
    }

    /// Puts a piece that [`PieceLog::delete`] gave back into the list, at its place, with its name and its pin. It is
    /// a new piece, so it needs a new id. When the text was copied again since, the answer is that piece.
    pub fn bring_back(
        &mut self,
        b: &saman::Blocking,
        piece: Piece,
        id: PieceId,
        now_ms: u64,
    ) -> Answer {
        if let Some(at) = self.with_text(&piece.text) {
            return Answer {
                taken: Taken::Known(self.pieces[at].id),
                gone: Vec::new(),
            };
        }
        let piece = Piece { id, ..piece };
        let mut recs = match piece.keep {
            Keep::Disk => whole(&piece),
            Keep::Memory => Vec::new(),
        };
        let at = self
            .pieces
            .partition_point(|p| p.used.time_ms <= piece.used.time_ms);
        self.pieces.insert(at, piece);
        let (gone, more) = self.limit(now_ms);
        recs.extend(more);
        self.write(b, recs);
        Answer {
            taken: Taken::New(id),
            gone,
        }
    }

    /// The piece was used now: it goes to the top.
    pub fn top(&mut self, b: &saman::Blocking, id: PieceId, now_ms: u64) -> villa::Result<()> {
        let at = self.at(id)?;
        let time_ms = self.time_of_top(now_ms);
        let mut piece = self.pieces.remove(at);
        piece.used.time_ms = time_ms;
        let recs = on_disk(&piece, top);
        self.pieces.push(piece);
        self.write(b, recs);
        Ok(())
    }

    /// The disk may have the piece from now on: the answer came that the file of a copy is not private. `used` is that
    /// copy; the piece keeps its place, so the time of `used` is not taken.
    pub fn keep(&mut self, b: &saman::Blocking, id: PieceId, used: Use) -> villa::Result<()> {
        let at = self.at(id)?;
        let piece = &mut self.pieces[at];
        piece.used = Use {
            time_ms: piece.used.time_ms,
            ..used
        };
        let recs = match piece.keep {
            Keep::Disk => vec![top(piece)],
            Keep::Memory => {
                piece.keep = Keep::Disk;
                whole(piece)
            }
        };
        self.write(b, recs);
        Ok(())
    }

    /// Takes out a piece that only the memory has: the answer came that its file is private. A piece that the disk has
    /// stays, because the same text was copied from another file.
    pub fn leave(&mut self, id: PieceId) {
        self.pieces.retain(|p| p.id != id || p.keep == Keep::Disk);
    }

    pub fn pin(&mut self, b: &saman::Blocking, id: PieceId, on: bool) -> villa::Result<()> {
        let at = self.at(id)?;
        let piece = &mut self.pieces[at];
        let event = if on {
            PieceEvent::Pin
        } else {
            PieceEvent::Unpin
        };
        if let Some(state) = piece.state.transition(event) {
            piece.state = state;
            let recs = on_disk(piece, |p| Rec::Pinned { id: p.id, on });
            self.write(b, recs);
        }
        Ok(())
    }

    /// Gives the piece a name; an empty one takes its name away.
    pub fn name(&mut self, b: &saman::Blocking, id: PieceId, name: &str) -> villa::Result<()> {
        let at = self.at(id)?;
        let piece = &mut self.pieces[at];
        piece.name = (!name.is_empty()).then(|| name.to_owned());
        let recs = on_disk(piece, |p| Rec::Named {
            id: p.id,
            name: name.to_owned(),
        });
        self.write(b, recs);
        Ok(())
    }

    /// Deletes a piece for the user, and gives it as it was, for [`PieceLog::bring_back`]. When this answers, its text
    /// and its names are out of the files, and so is each earlier piece of the same text. On an error the piece stays.
    pub fn delete(&mut self, b: &saman::Blocking, id: PieceId) -> villa::Result<Piece> {
        let at = self.at(id)?;
        if let Ok(disk) = &mut self.disk {
            disk.delete(b, id, &self.pieces[at].text)?;
        }
        self.waiting.retain(|r| r.id() != id);
        Ok(self.pieces.remove(at))
    }

    /// The pieces that the new limits take.
    pub fn set_limits(
        &mut self,
        b: &saman::Blocking,
        limits: Limits,
        now_ms: u64,
    ) -> Vec<(PieceId, Why)> {
        self.limits = limits;
        let (gone, recs) = self.limit(now_ms);
        self.write(b, recs);
        gone
    }

    fn at(&self, id: PieceId) -> villa::Result<usize> {
        self.pieces
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| villa::Error::not_found("the list has no such piece"))
    }

    fn with_text(&self, text: &Arc<str>) -> Option<usize> {
        self.pieces.iter().position(|p| p.text == *text)
    }

    /// The time of a use now. It is never before the newest one, also when the clock went back.
    fn time_of_top(&self, now_ms: u64) -> u64 {
        self.pieces
            .last()
            .map_or(now_ms, |p| p.used.time_ms.max(now_ms))
    }

    /// Takes the pieces above the limits out of the list: the ids, and what the disk must know. The newest piece stays
    /// also when the pinned ones alone are above a limit: a copy that is gone at once would look like a fault.
    fn limit(&mut self, now_ms: u64) -> (Vec<(PieceId, Why)>, Vec<Rec>) {
        let mut bytes: u64 = self.pieces.iter().map(|p| p.text.len() as u64).sum();
        let mut left = self.pieces.len();
        let newest = self.pieces.last().map(|p| p.id);
        let (limits, mut gone, mut recs) = (self.limits, Vec::new(), Vec::new());
        let (disk, waiting) = (&self.disk, &mut self.waiting);
        self.pieces.retain(|p| {
            let age = now_ms.saturating_sub(p.used.time_ms);
            let above = left > limits.pieces || bytes > limits.bytes;
            let why = if limits.age_ms.is_some_and(|most| age > most) {
                Why::Age
            } else if above && newest != Some(p.id) {
                Why::Size
            } else {
                return true;
            };
            if p.state.transition(PieceEvent::Go(why)).is_none() {
                return true;
            }
            left -= 1;
            bytes -= p.text.len() as u64;
            waiting.retain(|r| r.id() != p.id);
            if disk.as_ref().is_ok_and(|d| d.has(p.id)) {
                recs.push(Rec::Gone { id: p.id, why });
            }
            gone.push((p.id, why));
            false
        });
        (gone, recs)
    }

    fn write(&mut self, b: &saman::Blocking, recs: Vec<Rec>) {
        let Ok(disk) = &mut self.disk else {
            return;
        };
        if recs.is_empty() {
            return;
        }
        self.waiting.extend(recs);
        let done = disk
            .append(b, &mut self.waiting)
            .and_then(|()| disk.tidy(b));
        self.trouble = done.err().map(|e| Trouble::of(&e));
    }
}

fn top(p: &Piece) -> Rec {
    Rec::Top {
        id: p.id,
        used: p.used.clone(),
    }
}

/// The one record that `rec` makes of `p`, when the disk has the piece.
fn on_disk(p: &Piece, rec: impl FnOnce(&Piece) -> Rec) -> Vec<Rec> {
    match p.keep {
        Keep::Disk => vec![rec(p)],
        Keep::Memory => Vec::new(),
    }
}

/// All records of a piece that the disk does not have yet.
fn whole(p: &Piece) -> Vec<Rec> {
    let id = p.id;
    let mut recs = vec![Rec::Added {
        id,
        used: p.used.clone(),
        text: p.text.clone(),
    }];
    if p.state == PieceState::Pinned {
        recs.push(Rec::Pinned { id, on: true });
    }
    if let Some(name) = &p.name {
        recs.push(Rec::Named {
            id,
            name: name.clone(),
        });
    }
    recs
}
