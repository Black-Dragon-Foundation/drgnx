//! What the review tab and the undo card show.  Nothing here writes a file.

use super::{Shown, act, private};
use crate::ops::parts::{Content, MODE, Old, Part, Parts};
use crate::ops::{FileHistory, OpInfo, Ops, Undone};
use runstav::methods::review::{
    Card, CardFile, CardParams, FileKind, KeptTextBody, Marks, ModeChange, NameChange,
    NoCopyReason, NoUndo, PartState, ReviewFileParams, ReviewFiles, ReviewFilesParams, ReviewPart,
    ReviewProof, ReviewRow, ReviewText, ReviewWriter, UndoChoice, UndoneText, UndoneTexts,
};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The hex of a file's id.
pub(super) fn hex(id: eitri::safe::Id) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file at PATH of CHECKOUT now: its bytes, or the target of a link; none when there is none.
pub(super) async fn disk(checkout: &Path, path: &str) -> villa::Result<Option<Vec<u8>>> {
    let at = checkout.join(path);
    crate::clock::blocking(move |b| {
        match match eitri::fs::is_symlink(b, &at) {
            true => eitri::fs::read_link(b, &at).map(|to| to.into_os_string().into_vec()),
            false => eitri::fs::read(b, &at),
        } {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(villa::Error::io(format!("{}: {e}", at.display()))),
        }
    })
    .await?
}

/// The checkout of SID, with what changed there from outside written into the list, so that the files are as the
/// last state says.
pub(super) async fn look(ops: &Arc<Ops>, sid: &str) -> villa::Result<Option<PathBuf>> {
    let Some(checkout) = ops.checkout_of(sid).await? else {
        return Ok(None);
    };
    ops.look(&checkout, sid).await?;
    Ok(Some(checkout))
}

/// The operations of SID's calls.
pub(super) fn of_session(sid: &str) -> impl Fn(&OpInfo) -> bool + '_ {
    move |op| op.kind == "call" && op.session == sid
}

pub(super) fn lines(c: &Content) -> Vec<String> {
    match c {
        Content::Text(t) => t.split_inclusive('\n').map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

fn slice(all: &[String], from: u32, to: u32) -> Vec<String> {
    all.iter()
        .take(to as usize)
        .skip(from as usize)
        .cloned()
        .collect()
}

pub(super) fn wire(part: &Part, now: &[String]) -> ReviewPart {
    ReviewPart {
        now: part.now,
        mode: match part.old {
            Old::Mode { old, new } => Some(ModeChange { old, new }),
            _ => None,
        },
        text: slice(now, part.now.start, part.now.end),
        before: slice(now, part.now.start.saturating_sub(1), part.now.start),
        behind: slice(now, part.now.end, part.now.end.saturating_add(2)),
        old: match &part.old {
            Old::Lines(l) => l.clone(),
            Old::File(c) => lines(c),
            Old::Mode { .. } => Vec::new(),
        },
        after: part.after.clone(),
        writers: part.writers.clone(),
        proof: part.proof,
        state: part.state.clone(),
        mixed: part.mixed,
        others: part.others.clone(),
        also: part.also.clone(),
        no_take_back: match &part.old {
            Old::Mode { .. } => false,
            _ => {
                stig::secret::content(slice(now, part.now.start, part.now.end).concat().as_bytes())
            }
        },
    }
}

fn kind(history: &FileHistory, parts: &Parts, private: bool) -> FileKind {
    if private {
        FileKind::Private
    } else if history.renamed_from.is_some() {
        FileKind::Renamed
    } else if history.first_mode == 0o120000 || history.last_mode == 0o120000 {
        FileKind::Link
    } else if !parts.parts.is_empty() && parts.parts.iter().all(|p| p.now == MODE) {
        FileKind::Mode
    } else if matches!(parts.now, Content::Whole(_)) {
        FileKind::Binary
    } else if history.initial == Content::Absent {
        FileKind::New
    } else if parts.now == Content::Absent {
        FileKind::Deleted
    } else {
        FileKind::Edited
    }
}

/// Why the parts cannot be undone.
pub(super) fn no_undo(path: &str, parts: &[&Part], private: bool) -> Option<NoUndo> {
    if private {
        return Some(NoUndo::Private);
    }
    let lost = parts.iter().find(|p| p.open() && !p.undoable())?;
    Some(if matches!(lost.old, Old::File(Content::Secret(_))) {
        NoUndo::SecretText
    } else if lost.proof == ReviewProof::NoState {
        NoUndo::NoState
    } else {
        NoUndo::NoCopy {
            reason: if stig::secret::named(path) {
                NoCopyReason::SecretFile
            } else {
                NoCopyReason::IgnoreRule
            },
        }
    })
}

/// [`no_undo`], and whether the undo needs a kept copy of a text NOW that has a password or a key.
fn refused(path: &str, parts: &[&Part], private: bool, now: Option<&[u8]>) -> Option<NoUndo> {
    no_undo(path, parts, private).or_else(|| {
        let needed = parts
            .iter()
            .any(|p| p.mixed || p.proof == ReviewProof::During);
        (needed && now.is_some_and(stig::secret::content)).then_some(NoUndo::SecretText)
    })
}

fn marks(parts: &[&Part]) -> Marks {
    Marks {
        not_certain: parts
            .iter()
            .any(|p| matches!(p.proof, ReviewProof::OnlyStep | ReviewProof::During)),
        mixed: parts.iter().any(|p| p.mixed),
        no_old_text: parts.iter().any(|p| !p.undoable()),
    }
}

/// One file of a session: its history, its parts and whether it is private.
struct Seen {
    path: String,
    history: FileHistory,
    parts: Parts,
    private: bool,
}

async fn seen(
    ops: &Ops,
    front: &dyn Shown,
    checkout: &Path,
    paths: Vec<String>,
    chosen: &(dyn Fn(&OpInfo) -> bool + Send + Sync),
) -> villa::Result<Vec<Seen>> {
    let private = private(front, checkout, &paths).await?;
    let histories = ops.histories(checkout, paths.clone()).await?;
    let mut out = Vec::with_capacity(paths.len());
    for ((path, private), history) in paths.into_iter().zip(private).zip(histories) {
        let parts = history.parts(chosen);
        out.push(Seen {
            path,
            history,
            parts,
            private,
        });
    }
    Ok(out)
}

/// Why the parts of F are not its text: the disk has other bytes than the last state that they were computed from.
/// Such a file shows no part, so that no old text stands there as the text of now.
async fn newer(
    ops: &Ops,
    checkout: &Path,
    sid: &str,
    f: &Seen,
    bytes: &Option<Vec<u8>>,
) -> villa::Result<Option<NoUndo>> {
    // these have their own reason, and no text that could be old
    if f.private
        || f.history.deleted_later(sid).is_some()
        || !f
            .parts
            .parts
            .iter()
            .filter(|p| p.open())
            .all(Part::undoable)
    {
        return Ok(None);
    }
    let same = act::recorded(ops, checkout, &f.path, &f.history, &f.parts.now, bytes).await?;
    Ok(match same {
        Some(false) => Some(act::why_newer(ops, checkout, &f.parts.now, bytes).await?),
        _ => None,
    })
}

fn row(sid: &str, f: &Seen, bytes: Option<Vec<u8>>, newer: Option<NoUndo>) -> ReviewRow {
    let hash = bytes.as_deref().map(|b| hex(eitri::safe::id(b)));
    let now = lines(&f.parts.now);
    let deleted = f.history.deleted_later(sid);
    let open: Vec<&Part> = match deleted {
        Some(_) => Vec::new(),
        None => f.parts.parts.iter().filter(|p| p.open()).collect(),
    };
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let (mut plus, mut minus) = (0, 0);
    let mut no_take_back = false;
    for p in open.iter().filter(|_| !f.private) {
        let part = wire(p, &now);
        plus += p.now.end - p.now.start;
        minus += count(part.old.len());
        no_take_back |= part.no_take_back;
    }
    let mut writers: Vec<ReviewWriter> = Vec::new();
    for w in f.parts.parts.iter().flat_map(|p| &p.writers) {
        if !writers.contains(w) {
            writers.push(w.clone());
        }
    }
    ReviewRow {
        path: f.path.clone(),
        from: f.history.renamed_from.clone(),
        kind: match deleted {
            Some(_) if !f.private => FileKind::Deleted,
            _ => kind(&f.history, &f.parts, f.private),
        },
        marks: marks(&open),
        plus,
        minus,
        open: count(open.len()),
        kept: count(
            f.parts
                .parts
                .iter()
                .filter(|p| matches!(p.state, PartState::Kept { .. }))
                .count(),
        ),
        undone: count(
            f.parts
                .parts
                .iter()
                .filter(|p| matches!(p.state, PartState::Undone { .. }))
                .count(),
        ),
        writers,
        no_undo: match deleted {
            Some(by) if !f.private => Some(NoUndo::DeletedLater { by }),
            _ => newer.or_else(|| refused(&f.path, &open, f.private, bytes.as_deref())),
        },
        hash: hash.filter(|_| !f.private),
        no_take_back,
    }
}

pub(super) async fn files(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    p: &ReviewFilesParams,
) -> villa::Result<ReviewFiles> {
    let sid = p.session.as_str();
    let Some(checkout) = look(ops, sid).await? else {
        return Ok(ReviewFiles {
            version: ops.version().await?,
            files: Vec::new(),
            unreviewed: 0,
            keepable: 0,
            empty_why: Some("drgnx has no record of a change by this session".into()),
            unnamed: 0,
        });
    };
    let paths = ops.paths_of(sid, &checkout, None, None).await?;
    let mut unnamed = ops.unnamed(sid, &checkout).await?;
    unnamed.retain(|p| !paths.contains(p));
    let chosen = of_session(sid);
    let seen = seen(ops, front, &checkout, paths, &chosen).await?;
    let (mut files, mut unreviewed, mut keepable) = (Vec::new(), 0, 0);
    for f in &seen {
        if f.parts.parts.is_empty() && f.history.deleted_later(sid).is_none() {
            continue;
        }
        let bytes = disk(&checkout, &f.path).await?;
        let newer = newer(ops, &checkout, sid, f, &bytes).await?;
        let shown = newer.is_none();
        let row = row(sid, f, bytes, newer);
        if row.open > 0 && !f.private {
            unreviewed += 1;
            if shown && !row.marks.not_certain && !row.marks.mixed && !row.marks.no_old_text {
                keepable += 1;
            }
        }
        if row.open > 0 || p.all == Some(true) {
            files.push(row);
        }
    }
    Ok(ReviewFiles {
        version: ops.version().await?,
        files,
        unreviewed,
        keepable,
        empty_why: None,
        unnamed: u32::try_from(unnamed.len()).unwrap_or(u32::MAX),
    })
}

fn name_of(f: &Seen) -> Option<NameChange> {
    f.history.renamed_from.as_ref().map(|from| NameChange {
        from: from.clone(),
        to: f.path.clone(),
    })
}

pub(super) async fn file(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    p: &ReviewFileParams,
) -> villa::Result<ReviewText> {
    let sid = p.session.as_str();
    let checkout = look(ops, sid)
        .await?
        .ok_or_else(|| villa::Error::not_found("this session changed no file"))?;
    let paths = ops.paths_of(sid, &checkout, None, None).await?;
    if !paths.contains(&p.path) {
        return Err(villa::Error::not_found(format!(
            "this session did not change {}",
            p.path
        )));
    }
    let chosen = of_session(sid);
    let f = seen(ops, front, &checkout, vec![p.path.clone()], &chosen)
        .await?
        .pop()
        .ok_or_else(|| villa::Error::internal("no file"))?;
    if f.private {
        return Err(villa::Error::refused(
            "this file is private: it has no text here",
        ));
    }
    let now = lines(&f.parts.now);
    let open: Vec<&Part> = f.parts.parts.iter().filter(|p| p.open()).collect();
    let bytes = disk(&checkout, &f.path).await?;
    let deleted = f.history.deleted_later(sid);
    let newer = newer(ops, &checkout, sid, &f, &bytes).await?;
    let gone = deleted.is_some();
    let hidden = gone || newer.is_some();
    Ok(ReviewText {
        name: name_of(&f),
        kind: match gone {
            true => FileKind::Deleted,
            false => kind(&f.history, &f.parts, false),
        },
        hash: bytes.as_deref().map(|b| hex(eitri::safe::id(b))),
        version: ops.version().await?,
        parts: match hidden {
            true => Vec::new(),
            false => f.parts.parts.iter().map(|p| wire(p, &now)).collect(),
        },
        later: match hidden {
            true => None,
            false => f.history.later(&f.parts, &chosen),
        },
        no_undo: match deleted {
            Some(by) => Some(NoUndo::DeletedLater { by }),
            None => newer.or_else(|| refused(&f.path, &open, false, bytes.as_deref())),
        },
        path: f.path.clone(),
    })
}

/// The chosen operations of a card: SID's calls of the step, the turn or the session.
pub(super) fn choose(sid: &str, choice: UndoChoice) -> impl Fn(&OpInfo) -> bool + Send + Sync {
    let sid = sid.to_owned();
    move |op| {
        op.kind == "call"
            && op.session == sid
            && match choice {
                UndoChoice::Step { entry } => op.entry == entry,
                UndoChoice::Turn { turn } => op.turn == turn,
                UndoChoice::Session => true,
            }
    }
}

pub(super) async fn card(ops: &Arc<Ops>, front: &dyn Shown, p: &CardParams) -> villa::Result<Card> {
    let sid = p.session.as_str();
    let mut card = Card {
        version: 0,
        files: Vec::new(),
        commands: 0,
    };
    let Some(checkout) = look(ops, sid).await? else {
        return Ok(card);
    };
    let (turn, entry) = match p.choice {
        UndoChoice::Step { entry } => (None, Some(entry)),
        UndoChoice::Turn { turn } => (Some(turn), None),
        UndoChoice::Session => (None, None),
    };
    let paths = ops.paths_of(sid, &checkout, turn, entry).await?;
    let chosen = choose(sid, p.choice.clone());
    let unsaved = ops
        .unsaved(&checkout, paths.iter().cloned().collect())
        .await?;
    for f in seen(ops, front, &checkout, paths, &chosen).await? {
        let now = lines(&f.parts.now);
        let open: Vec<&Part> = f.parts.parts.iter().filter(|p| p.open()).collect();
        if open.is_empty() {
            continue;
        }
        let marks = marks(&open);
        let during = open.iter().any(|p| p.proof == ReviewProof::During);
        let bytes = disk(&checkout, &f.path).await?;
        let deleted = f.history.deleted_later(sid).filter(|_| !f.private);
        let newer = newer(ops, &checkout, sid, &f, &bytes).await?;
        let gone = deleted.is_some();
        let hidden = f.private || gone || newer.is_some();
        let no_undo = match deleted {
            Some(by) => Some(NoUndo::DeletedLater { by }),
            None => newer.or_else(|| refused(&f.path, &open, f.private, bytes.as_deref())),
        };
        let hash = bytes.as_deref().map(|b| hex(eitri::safe::id(b)));
        card.files.push(CardFile {
            later: match hidden {
                true => None,
                false => f.history.later(&f.parts, &chosen),
            },
            name: name_of(&f),
            kind: kind(&f.history, &f.parts, f.private),
            marks,
            hash: hash.filter(|_| !f.private),
            parts: match hidden {
                true => Vec::new(),
                false => open.iter().map(|p| wire(p, &now)).collect(),
            },
            selected: !marks.mixed && !during && no_undo.is_none(),
            no_undo,
            kept: f
                .parts
                .parts
                .iter()
                .filter(|p| matches!(p.state, PartState::Kept { .. }))
                .count() as u32,
            unsaved: unsaved.contains(&f.path),
            path: f.path.clone(),
        });
    }
    card.commands = ops.commands(sid, turn, entry).await?;
    card.version = ops.version().await?;
    Ok(card)
}

/// The writes that have a kept text: each undo, and each take-back that wrote over lines that changed since.
async fn kept(ops: &Ops) -> villa::Result<Vec<Undone>> {
    let mut kept = ops.undos().await?;
    kept.extend(
        ops.written_back("takeback")
            .await?
            .into_iter()
            .filter(|u| u.data.asked),
    );
    kept.retain(|u| !u.data.no_copy);
    kept.sort_by_key(|u| std::cmp::Reverse(u.id));
    Ok(kept)
}

pub(super) async fn kept_texts(ops: &Ops, path: Option<String>) -> villa::Result<UndoneTexts> {
    let texts = kept(ops)
        .await?
        .into_iter()
        .filter(|u| path.as_ref().is_none_or(|p| *p == u.path))
        .map(|u| UndoneText {
            id: u.id,
            root: u.checkout,
            path: u.path,
            operation: u.run.unwrap_or(u.id),
            writers: u.writers,
            at: u.at,
            lines: u.lines,
        })
        .take(1000)
        .collect();
    Ok(UndoneTexts { texts })
}

pub(super) async fn kept_text(
    ops: &Ops,
    front: &dyn Shown,
    id: u64,
) -> villa::Result<KeptTextBody> {
    let kept = kept(ops)
        .await?
        .into_iter()
        .find(|u| u.id == id)
        .ok_or_else(|| villa::Error::not_found("there is no such kept text"))?;
    let checkout = PathBuf::from(&kept.checkout);
    if private(front, &checkout, std::slice::from_ref(&kept.path)).await?[0] {
        return Ok(KeptTextBody { text: None });
    }
    let text = match ops.before(&checkout, &kept).await? {
        Content::Text(t) => Some(t.to_string()),
        _ => None,
    };
    Ok(KeptTextBody { text })
}
