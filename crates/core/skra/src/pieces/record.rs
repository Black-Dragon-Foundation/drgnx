//! The records of the log of pieces and their encoding.
//!
//! A part is a sequence of frames (`frame.rs`). The payload of the first is the head: the magic word, the version and
//! the number of the part. Each other payload is a kind byte and the fields, with the numbers and texts of `event.rs`:
//! `1 Added id use text`, `2 Top id use`, `3 Gone id why`, `4 Pinned id`, `5 Unpinned id`, `6 Named id name`.
//! A use is `time how origin parts`. A record of a kind that this reader does not know is skipped and kept; a kind that
//! holds the text of a piece needs a new version, because an older drgnx could not delete it.

use std::sync::Arc;

use super::{How, Origin, PieceId, Use, Why};
use crate::event::{Reader, put_id, put_path, put_text, put_var};

pub(super) const VERSION: u64 = 1;
const MAGIC: &[u8] = b"drgnx-pieces";

#[derive(Clone)]
pub(super) enum Rec {
    Added {
        id: PieceId,
        used: Use,
        text: Arc<str>,
    },
    Top {
        id: PieceId,
        used: Use,
    },
    Gone {
        id: PieceId,
        why: Why,
    },
    Pinned {
        id: PieceId,
        on: bool,
    },
    Named {
        id: PieceId,
        name: String,
    },
}

impl Rec {
    pub(super) fn id(&self) -> PieceId {
        match self {
            Rec::Added { id, .. }
            | Rec::Top { id, .. }
            | Rec::Gone { id, .. }
            | Rec::Pinned { id, .. }
            | Rec::Named { id, .. } => *id,
        }
    }

    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        out.push(match self {
            Rec::Added { .. } => 1,
            Rec::Top { .. } => 2,
            Rec::Gone { .. } => 3,
            Rec::Pinned { on: true, .. } => 4,
            Rec::Pinned { on: false, .. } => 5,
            Rec::Named { .. } => 6,
        });
        out.extend_from_slice(&self.id().0);
        match self {
            Rec::Added { used, text, .. } => {
                put_use(out, used);
                put_text(out, text);
            }
            Rec::Top { used, .. } => put_use(out, used),
            Rec::Gone { why, .. } => out.push(match why {
                Why::You => 1,
                Why::Age => 2,
                Why::Size => 3,
            }),
            Rec::Pinned { .. } => {}
            Rec::Named { name, .. } => put_text(out, name),
        }
    }
}

/// What a whole frame of a part holds.
pub(super) enum Decoded {
    Rec(Rec),
    /// A kind of a later drgnx.
    Unknown,
    /// A known kind with wrong fields.
    Bad,
}

pub(super) fn decode(payload: &[u8]) -> Decoded {
    match payload.first() {
        Some(1..=6) => fields(payload).map_or(Decoded::Bad, Decoded::Rec),
        Some(_) => Decoded::Unknown,
        None => Decoded::Bad,
    }
}

fn fields(payload: &[u8]) -> Option<Rec> {
    let mut r = Reader::new(payload);
    let kind = r.u8()?;
    let id = take_piece(&mut r)?;
    Some(match kind {
        1 => Rec::Added {
            id,
            used: take_use(&mut r)?,
            text: Arc::from(r.text(false)?),
        },
        2 => Rec::Top {
            id,
            used: take_use(&mut r)?,
        },
        3 => Rec::Gone {
            id,
            why: match r.u8()? {
                1 => Why::You,
                2 => Why::Age,
                3 => Why::Size,
                _ => return None,
            },
        },
        4 => Rec::Pinned { id, on: true },
        5 => Rec::Pinned { id, on: false },
        _ => Rec::Named {
            id,
            name: r.text(false)?,
        },
    })
}

fn take_piece(r: &mut Reader<'_>) -> Option<PieceId> {
    Some(PieceId(r.take(16)?.try_into().ok()?))
}

fn put_use(out: &mut Vec<u8>, used: &Use) {
    put_var(out, used.time_ms);
    out.push(match used.how {
        How::Copied => 1,
        How::Cut => 2,
        How::Killed => 3,
        How::Pasted => 4,
        How::Edited => 5,
    });
    match &used.origin {
        Origin::File {
            project,
            path,
            line,
            step,
        } => {
            out.push(1);
            put_path(out, project);
            put_path(out, path);
            put_var(out, *line);
            match step {
                None => out.push(0),
                Some(step) => {
                    out.push(1);
                    put_id(out, step);
                }
            }
        }
        Origin::Terminal { project } => {
            out.push(2);
            put_path(out, project);
        }
        Origin::Outside { program } => {
            out.push(3);
            match program {
                None => out.push(0),
                Some(program) => {
                    out.push(1);
                    put_text(out, program);
                }
            }
        }
        Origin::Agent { name } => {
            out.push(4);
            put_text(out, name);
        }
        Origin::Field => out.push(5),
        Origin::Edited { from } => {
            out.push(6);
            out.extend_from_slice(&from.0);
        }
    }
    put_var(out, used.parts.len() as u64);
    for n in &used.parts {
        put_var(out, *n);
    }
}

fn take_use(r: &mut Reader<'_>) -> Option<Use> {
    let time_ms = r.var()?;
    let how = match r.u8()? {
        1 => How::Copied,
        2 => How::Cut,
        3 => How::Killed,
        4 => How::Pasted,
        5 => How::Edited,
        _ => return None,
    };
    let origin = match r.u8()? {
        1 => Origin::File {
            project: r.path()?,
            path: r.path()?,
            line: r.var()?,
            step: match r.u8()? {
                0 => None,
                1 => Some(r.id()?),
                _ => return None,
            },
        },
        2 => Origin::Terminal { project: r.path()? },
        3 => Origin::Outside {
            program: match r.u8()? {
                0 => None,
                1 => Some(r.text(false)?),
                _ => return None,
            },
        },
        4 => Origin::Agent {
            name: r.text(false)?,
        },
        5 => Origin::Field,
        6 => Origin::Edited {
            from: take_piece(r)?,
        },
        _ => return None,
    };
    let n = r.var()? as usize;
    let mut parts = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        parts.push(r.var()?);
    }
    Some(Use {
        time_ms,
        how,
        origin,
        parts,
    })
}

/// The payload of the head of the part `no`.
pub(super) fn head(no: u32) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    put_var(&mut out, VERSION);
    put_var(&mut out, u64::from(no));
    out
}

/// The version of the part whose first payload this is; none when it is no head.
pub(super) fn head_version(payload: &[u8]) -> Option<u64> {
    Reader::new(payload.strip_prefix(MAGIC)?).var()
}
