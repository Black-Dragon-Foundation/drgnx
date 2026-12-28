//! The list of the pieces, its limits, and what each act writes.

use std::path::Path;

use super::{Keep, Limits, NewPiece, NoDisk, Piece, PieceId, Why};

/// What the log did with a text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Taken {
    New(PieceId),
    /// The list has this text already: the piece of that id went to the top.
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

#[derive(Debug)]
pub struct PieceLog {
    pieces: Vec<Piece>,
}

impl PieceLog {
    pub fn open(_b: &saman::Blocking, _dir: &Path, limits: Limits, _now: u64) -> PieceLog {
        PieceLog::in_memory(limits)
    }

    pub fn in_memory(_limits: Limits) -> PieceLog {
        PieceLog { pieces: Vec::new() }
    }

    pub fn no_disk(&self) -> Option<NoDisk> {
        Some(NoDisk::NoFolder)
    }

    pub fn cut_bytes(&self) -> u64 {
        0
    }

    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    pub fn add(&mut self, _b: &saman::Blocking, new: NewPiece, _keep: Keep, _now: u64) -> Answer {
        Answer {
            taken: Taken::TooLarge {
                bytes: new.text.len() as u64,
            },
            gone: Vec::new(),
        }
    }

    pub fn bring_back(
        &mut self,
        _b: &saman::Blocking,
        piece: Piece,
        _id: PieceId,
        _now: u64,
    ) -> Answer {
        Answer {
            taken: Taken::Known(piece.id),
            gone: Vec::new(),
        }
    }

    pub fn top(&mut self, _b: &saman::Blocking, _id: PieceId, _now: u64) -> villa::Result<()> {
        Ok(())
    }

    pub fn keep(&mut self, _b: &saman::Blocking, _id: PieceId) -> villa::Result<()> {
        Ok(())
    }

    pub fn pin(&mut self, _b: &saman::Blocking, _id: PieceId, _on: bool) -> villa::Result<()> {
        Ok(())
    }

    pub fn name(&mut self, _b: &saman::Blocking, _id: PieceId, _name: &str) -> villa::Result<()> {
        Ok(())
    }

    pub fn delete(&mut self, _b: &saman::Blocking, _id: PieceId) -> villa::Result<Piece> {
        Err(villa::Error::not_found("the list has no such piece"))
    }

    pub fn set_limits(
        &mut self,
        _b: &saman::Blocking,
        _limits: Limits,
        _now: u64,
    ) -> Vec<(PieceId, Why)> {
        Vec::new()
    }
}
