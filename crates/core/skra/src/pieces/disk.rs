//! The files of the log of pieces.
//!
//! `<dir>/00000001.pieces` and on, each a head and records. The last part takes the new records. A part is written again
//! as a whole when the user deletes a text of it, or when half of it is dead: the new bytes go to `N.new`, are synced, and
//! take the name of the part. So a crash leaves the old part or the new one, and a start removes what is left.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, Permissions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::ops::Range;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::record::{Decoded, Rec, VERSION, decode, head, head_version};
use super::{Keep, NoDisk, Piece, PieceEvent, PieceId, PieceState, Why};
use crate::event::content_hash;
use crate::frame::{frame, unframe};
use crate::segment::{Trouble, refused};

const PART: &str = ".pieces";
const NEW: &str = ".new";
/// The largest file that is read: a part, or one piece with a part of its own.
const MOST: u64 = 1 << 30;
/// More than the frame of a head has.
const HEAD_BYTES: u64 = 64;

/// The steps of a rewrite, in their order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RewriteStep {
    Written,
    Synced,
    Renamed,
    FolderSynced,
}

/// The folders whose rewrites stop, and after which step.
static STOPS: Mutex<BTreeMap<PathBuf, RewriteStep>> = Mutex::new(BTreeMap::new());

/// For a test: from now on a rewrite of a part under `dir` stops after `step`, as a crash stops it, or with none it goes
/// to its end again.
pub fn stop_rewrites_under(dir: &Path, step: Option<RewriteStep>) {
    let mut stops = saman::lock(&STOPS);
    match step {
        Some(step) => stops.insert(dir.to_path_buf(), step),
        None => stops.remove(dir),
    };
}

fn stop_of(dir: &Path) -> Option<RewriteStep> {
    saman::lock(&STOPS).get(dir).copied()
}

/// Where a record is.
#[derive(Clone, Copy)]
struct At {
    part: u32,
    len: u64,
}

struct Part {
    len: u64,
    /// The bytes of its head.
    head: u64,
    /// The bytes of its records that say nothing any more.
    dead: u64,
    /// It has a name of a piece that is in no part.
    stray: bool,
}

/// The records of one id. A piece that went for a limit stays here as long as a part has its text.
#[derive(Default)]
struct Slot {
    added: Option<At>,
    /// The hash of its text.
    text: [u8; 32],
    top: Option<At>,
    pin: Option<At>,
    name: Option<At>,
    /// Each part that has a name of it, the old names too.
    names: BTreeSet<u32>,
    gone: Option<(At, Why)>,
}

pub(super) struct Disk {
    dir: PathBuf,
    _lock: eitri::LockFile,
    parts: BTreeMap<u32, Part>,
    slots: HashMap<PieceId, Slot>,
    /// The append handle of the last part.
    file: Option<File>,
    /// The last part has a half-written record that could not be cut off, so the next record starts a new part.
    torn: bool,
    part_bytes: u64,
}

pub(super) struct Loaded {
    pub disk: Disk,
    /// In the order of their last use as the log has it.
    pub pieces: Vec<Piece>,
    pub cut: u64,
}

/// A part that is written again and has no name yet.
struct Ready {
    no: u32,
    /// None: no record of it is alive and it is not the last part, so it only goes.
    new: Option<PathBuf>,
    len: u64,
    head: u64,
    /// The pieces whose text it had and has no more.
    dropped: Vec<PieceId>,
    /// The pieces whose name it still has.
    named: HashSet<PieceId>,
}

impl Disk {
    pub(super) fn open(b: &saman::Blocking, dir: &Path, part_bytes: u64) -> Result<Loaded, NoDisk> {
        Disk::load(b, dir, part_bytes).unwrap_or_else(|e| Err(NoDisk::Trouble(Trouble::of(&e))))
    }

    fn load(
        b: &saman::Blocking,
        dir: &Path,
        part_bytes: u64,
    ) -> villa::Result<Result<Loaded, NoDisk>> {
        eitri::fs::create_dir_all(b, dir)?;
        eitri::fs::set_permissions(b, dir, Permissions::from_mode(0o700))?;
        let lock = eitri::open_lock(b, &dir.join("lock"), 0o600)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(Err(NoDisk::OtherProgram)),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let (mut numbers, mut left) = (BTreeSet::new(), Vec::new());
        for entry in eitri::fs::read_dir(b, dir)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(NEW) {
                left.push(path);
            } else if let Some(no) = name.strip_suffix(PART).and_then(|n| n.parse().ok()) {
                numbers.insert(no);
            }
        }
        let mut disk = Disk {
            dir: dir.to_path_buf(),
            _lock: lock,
            parts: BTreeMap::new(),
            slots: HashMap::new(),
            file: None,
            torn: false,
            part_bytes,
        };
        // the versions first: nothing of a newer log is changed
        for no in &numbers {
            let mut start = Vec::new();
            eitri::open_read(b, &disk.path(*no))?
                .take(HEAD_BYTES)
                .read_to_end(&mut start)?;
            if let Some(version) = unframe(&start).and_then(|(p, _)| head_version(p))
                && version > VERSION
            {
                return Ok(Err(NoDisk::Newer { version }));
            }
        }
        for path in left {
            eitri::fs::remove_file(b, &path)?;
        }
        let (mut pieces, mut cut, mut turn) = (HashMap::new(), 0, 0u64);
        for no in numbers {
            cut += disk.read_part(b, no, |rec, first| {
                turn += 1;
                replay(&mut pieces, rec, first, turn);
            })?;
        }
        let mut pieces: Vec<(u64, Piece)> = pieces.into_values().collect();
        pieces.sort_by_key(|(turn, _)| *turn);
        Ok(Ok(Loaded {
            disk,
            pieces: pieces.into_iter().map(|(_, p)| p).collect(),
            cut,
        }))
    }

    /// Reads the part `no` and gives each record to `take`, with whether it is the first one of its id. The answer is
    /// the bytes that are cut off: what comes after the last whole frame, or all when the file has no head.
    fn read_part(
        &mut self,
        b: &saman::Blocking,
        no: u32,
        mut take: impl FnMut(Rec, bool),
    ) -> villa::Result<u64> {
        let path = self.path(no);
        let bytes = eitri::fs::read_capped(b, &path, MOST)?;
        let all = bytes.len() as u64;
        let Some((_, head)) = unframe(&bytes).filter(|(p, _)| head_version(p) == Some(VERSION))
        else {
            // nobody can read or delete what is in it
            eitri::fs::remove_file(b, &path)?;
            return Ok(all);
        };
        let mut part = Part {
            len: head as u64,
            head: head as u64,
            dead: 0,
            stray: false,
        };
        let records = frames(&bytes, head);
        part.len = records.last().map_or(part.len, |(r, _)| r.end as u64);
        let len = part.len;
        self.parts.insert(no, part);
        for (range, decoded) in records {
            let at = At {
                part: no,
                len: range.len() as u64,
            };
            match decoded {
                Decoded::Rec(rec) => {
                    let first = !self.slots.contains_key(&rec.id());
                    self.note(&rec, at);
                    take(rec, first);
                }
                Decoded::Bad => self.dead(at),
                Decoded::Unknown => {}
            }
        }
        if all > len {
            let f = eitri::open_append(b, &path, None)?;
            f.set_len(len)?;
            eitri::sync::data(b, &f)?;
        }
        Ok(all - len)
    }

    /// Whether a part has the text of the piece.
    pub(super) fn has(&self, id: PieceId) -> bool {
        self.slots.get(&id).is_some_and(|s| s.added.is_some())
    }

    /// Writes the records at the end of the last part and takes each one that is on the disk out of `waiting`.
    pub(super) fn append(
        &mut self,
        b: &saman::Blocking,
        waiting: &mut Vec<Rec>,
    ) -> villa::Result<()> {
        while !waiting.is_empty() {
            let used = self.parts.last_key_value().map_or(0, |(_, p)| p.len);
            let room = self.part_bytes.saturating_sub(used);
            let (mut bytes, mut lens, mut payload) = (Vec::new(), Vec::new(), Vec::new());
            for rec in waiting.iter() {
                let start = bytes.len();
                payload.clear();
                rec.encode(&mut payload);
                frame(&payload, &mut bytes);
                if start > 0 && bytes.len() as u64 > room {
                    bytes.truncate(start);
                    break;
                }
                lens.push((bytes.len() - start) as u64);
            }
            let part = self.write(b, &bytes)?;
            for (rec, len) in waiting.drain(..lens.len()).zip(lens) {
                self.note(&rec, At { part, len });
            }
        }
        Ok(())
    }

    /// Writes `bytes` with one sync: the part that has them.
    fn write(&mut self, b: &saman::Blocking, bytes: &[u8]) -> villa::Result<u32> {
        let fits = |p: &Part| p.len == p.head || p.len + bytes.len() as u64 <= self.part_bytes;
        let (no, len) = match self.parts.last_key_value() {
            Some((no, p)) if !self.torn && fits(p) => (*no, p.len),
            _ => self.start(b)?,
        };
        let path = self.path(no);
        refused(&path)?;
        let mut file = match self.file.take() {
            Some(file) => file,
            None => eitri::open_append(b, &path, None)?,
        };
        if let Err(e) = file
            .write_all(bytes)
            .and_then(|()| eitri::sync::data(b, &file))
        {
            self.torn = file.set_len(len).is_err();
            return Err(e.into());
        }
        self.file = Some(file);
        if let Some(p) = self.parts.get_mut(&no) {
            p.len += bytes.len() as u64;
        }
        Ok(no)
    }

    /// Makes the next part: its number and its length.
    fn start(&mut self, b: &saman::Blocking) -> villa::Result<(u32, u64)> {
        let no = self.parts.last_key_value().map_or(1, |(no, _)| no + 1);
        let path = self.path(no);
        refused(&path)?;
        remove_if_there(b, &path)?;
        let mut bytes = Vec::new();
        frame(&head(no), &mut bytes);
        let mut file = eitri::create_exclusive(b, &path, 0o600)?;
        file.write_all(&bytes)?;
        eitri::sync::data(b, &file)?;
        eitri::sync::dir(b, &self.dir)?;
        let len = bytes.len() as u64;
        self.parts.insert(
            no,
            Part {
                len,
                head: len,
                dead: 0,
                stray: false,
            },
        );
        self.file = None;
        self.torn = false;
        Ok((no, len))
    }

    /// Writes each part again that is half dead. The last part is let alone while its dead bytes are few: it changes
    /// with each copy.
    pub(super) fn tidy(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let last = self.last();
        let few = self.part_bytes / 64;
        let due: Vec<u32> = self
            .parts
            .iter()
            .filter(|(no, p)| {
                p.dead > 0 && p.dead * 2 >= p.len && (Some(**no) != last || p.dead > few)
            })
            .map(|(no, _)| *no)
            .collect();
        self.rewrite(b, due, &HashSet::new())
    }

    /// What a start does: a text above its age leaves the files now, and so does a name with no piece, which a crash in
    /// a delete leaves.
    pub(super) fn sweep(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        let mut due: BTreeSet<u32> = BTreeSet::new();
        for slot in self.slots.values() {
            if slot.gone.is_some_and(|(_, why)| why != Why::Size) {
                due.extend(slot.added.map(|at| at.part));
                due.extend(&slot.names);
            }
        }
        due.extend(
            self.parts
                .iter()
                .filter(|(_, p)| p.stray)
                .map(|(no, _)| *no),
        );
        self.rewrite(b, due, &HashSet::new())?;
        self.tidy(b)
    }

    /// Takes the text of the piece `id` and its names out of the files. An earlier piece with the same text that went
    /// for a limit can still be there: it goes too.
    pub(super) fn delete(
        &mut self,
        b: &saman::Blocking,
        id: PieceId,
        text: &str,
    ) -> villa::Result<()> {
        let hash = content_hash(text.as_bytes());
        let ids: HashSet<PieceId> = self
            .slots
            .iter()
            .filter(|(i, s)| **i == id || s.text == hash)
            .map(|(i, _)| *i)
            .collect();
        // the texts first: a crash between two parts leaves a name with no piece, which the start takes away
        let texts: BTreeSet<u32> = ids
            .iter()
            .filter_map(|i| self.slots.get(i)?.added)
            .map(|at| at.part)
            .collect();
        let names: BTreeSet<u32> = ids
            .iter()
            .filter_map(|i| self.slots.get(i))
            .flat_map(|s| s.names.iter().copied())
            .collect();
        let mut due: Vec<u32> = texts.iter().copied().collect();
        due.extend(names.difference(&texts));
        self.rewrite(b, due.iter().copied(), &ids)?;
        // an earlier try can have stopped before the folder was on the disk
        eitri::sync::dir(b, &self.dir)?;
        if let Some(slot) = self.slots.remove(&id) {
            for at in [slot.top, slot.pin, slot.name].into_iter().flatten() {
                if !due.contains(&at.part) {
                    self.dead(at);
                }
            }
        }
        Ok(())
    }

    /// Writes the parts `due` again without their dead records and without the pieces `drop`. All new files are whole
    /// on the disk before the first one takes its name, so a full disk changes nothing.
    fn rewrite(
        &mut self,
        b: &saman::Blocking,
        due: impl IntoIterator<Item = u32>,
        drop: &HashSet<PieceId>,
    ) -> villa::Result<()> {
        let mut ready = Vec::new();
        for no in due {
            match self.prepare(b, no, drop) {
                Ok(r) => ready.push(r),
                Err(e) => {
                    if stop_of(&self.dir).is_none() {
                        for path in ready.iter().filter_map(|r: &Ready| r.new.as_ref()) {
                            remove_if_there(b, path)?;
                        }
                        remove_if_there(b, &self.new_path(no))?;
                    }
                    return Err(e);
                }
            }
        }
        for r in ready {
            self.put_in_place(b, r)?;
        }
        Ok(())
    }

    fn prepare(
        &self,
        b: &saman::Blocking,
        no: u32,
        drop: &HashSet<PieceId>,
    ) -> villa::Result<Ready> {
        let path = self.path(no);
        refused(&path)?;
        let bytes = eitri::fs::read_capped(b, &path, MOST)?;
        let start = self.parts.get(&no).map_or(0, |p| p.head as usize);
        let (mut alive, mut dropped, mut named) = (Vec::new(), Vec::new(), HashSet::new());
        let mut seen = HashSet::new();
        // from the end: of two records of one kind the later one counts
        for (range, decoded) in frames(&bytes, start).into_iter().rev() {
            let rec = match decoded {
                Decoded::Rec(rec) => rec,
                Decoded::Unknown => {
                    alive.push(range);
                    continue;
                }
                Decoded::Bad => continue,
            };
            let id = rec.id();
            let live = !drop.contains(&id)
                && self.is_live(no, &rec)
                && seen.insert((std::mem::discriminant(&rec), id));
            match rec {
                Rec::Added { .. } if !live => dropped.push(id),
                Rec::Named { .. } if live => {
                    named.insert(id);
                }
                _ => {}
            }
            if live {
                alive.push(range);
            }
        }
        let mut out = Vec::new();
        frame(&head(no), &mut out);
        let head = out.len() as u64;
        let empty = alive.is_empty() && self.last() != Some(no);
        for range in alive.into_iter().rev() {
            out.extend_from_slice(&bytes[range]);
        }
        let new = self.new_path(no);
        if !empty {
            remove_if_there(b, &new)?;
            let mut file = eitri::create_exclusive(b, &new, 0o600)?;
            file.write_all(&out)?;
            self.stop_after(RewriteStep::Written)?;
            eitri::sync::data(b, &file)?;
            self.stop_after(RewriteStep::Synced)?;
        }
        Ok(Ready {
            no,
            new: (!empty).then_some(new),
            len: out.len() as u64,
            head,
            dropped,
            named,
        })
    }

    /// Whether a record of the part `no` still says something, when it is the last one of its kind in that part.
    fn is_live(&self, no: u32, rec: &Rec) -> bool {
        let Some(slot) = self.slots.get(&rec.id()) else {
            return false;
        };
        let here = |at: Option<At>| at.is_some_and(|at| at.part == no);
        match (rec, slot.gone) {
            // it stays as long as another part has the text
            (Rec::Gone { .. }, Some((at, _))) => {
                at.part == no && slot.added.is_some_and(|a| a.part != no)
            }
            (Rec::Gone { .. }, None) | (_, Some(_)) => false,
            (Rec::Added { .. }, None) => here(slot.added),
            (Rec::Top { .. }, None) => here(slot.top),
            (Rec::Pinned { .. }, None) => here(slot.pin),
            (Rec::Named { .. }, None) => here(slot.name),
        }
    }

    fn put_in_place(&mut self, b: &saman::Blocking, r: Ready) -> villa::Result<()> {
        let path = self.path(r.no);
        match &r.new {
            Some(new) => eitri::fs::rename_unsynced(b, new, &path)?,
            None => eitri::fs::remove_file(b, &path)?,
        }
        if self.last() == Some(r.no) {
            self.file = None;
        }
        if r.new.is_some() {
            self.parts.insert(
                r.no,
                Part {
                    len: r.len,
                    head: r.head,
                    dead: 0,
                    stray: false,
                },
            );
        } else {
            self.parts.remove(&r.no);
        }
        for (id, slot) in &mut self.slots {
            if !r.named.contains(id) {
                slot.names.remove(&r.no);
            }
        }
        for id in r.dropped {
            self.text_left(id, r.no);
        }
        self.stop_after(RewriteStep::Renamed)?;
        eitri::sync::dir(b, &self.dir)?;
        self.stop_after(RewriteStep::FolderSynced)
    }

    /// The part `no` has the text of `id` no more.
    fn text_left(&mut self, id: PieceId, no: u32) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        if slot.added.is_none_or(|at| at.part != no) {
            return;
        }
        slot.added = None;
        let Some((at, _)) = slot.gone else {
            return;
        };
        // no part has its text, so nothing needs the record that it went
        let names = std::mem::take(&mut slot.names);
        self.slots.remove(&id);
        if at.part != no {
            self.dead(at);
        }
        for part in names {
            if let Some(p) = self.parts.get_mut(&part) {
                p.stray = true;
            }
        }
    }

    /// Counts a record that is in a part now, and what it makes dead.
    fn note(&mut self, rec: &Rec, at: At) {
        let id = rec.id();
        if let Rec::Added { text, .. } = rec
            && !self.slots.contains_key(&id)
        {
            let slot = Slot {
                added: Some(at),
                text: content_hash(text.as_bytes()),
                ..Slot::default()
            };
            self.slots.insert(id, slot);
            return;
        }
        let old = match self.slots.get_mut(&id) {
            Some(slot) if slot.gone.is_none() => match rec {
                Rec::Added { .. } => vec![at],
                Rec::Top { .. } => slot.top.replace(at).into_iter().collect(),
                Rec::Pinned { .. } => slot.pin.replace(at).into_iter().collect(),
                Rec::Named { .. } => {
                    slot.names.insert(at.part);
                    slot.name.replace(at).into_iter().collect()
                }
                Rec::Gone { why, .. } => {
                    slot.gone = Some((at, *why));
                    [
                        slot.added,
                        slot.top.take(),
                        slot.pin.take(),
                        slot.name.take(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()
                }
            },
            _ => {
                if matches!(rec, Rec::Named { .. })
                    && let Some(p) = self.parts.get_mut(&at.part)
                {
                    p.stray = true;
                }
                vec![at]
            }
        };
        for at in old {
            self.dead(at);
        }
    }

    fn dead(&mut self, at: At) {
        if let Some(p) = self.parts.get_mut(&at.part) {
            p.dead += at.len;
        }
    }

    fn last(&self) -> Option<u32> {
        self.parts.last_key_value().map(|(no, _)| *no)
    }

    fn path(&self, no: u32) -> PathBuf {
        self.dir.join(format!("{no:08}{PART}"))
    }

    fn new_path(&self, no: u32) -> PathBuf {
        self.dir.join(format!("{no:08}{NEW}"))
    }

    fn stop_after(&self, step: RewriteStep) -> villa::Result<()> {
        if stop_of(&self.dir) == Some(step) {
            return Err(villa::Error::cancelled("a test stopped the rewrite"));
        }
        Ok(())
    }
}

fn remove_if_there(b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The whole frames of a part after its head, until the first torn one: where each is, and what it holds.
fn frames(bytes: &[u8], head: usize) -> Vec<(Range<usize>, Decoded)> {
    let (mut at, mut out) = (head, Vec::new());
    while let Some((payload, n)) = bytes.get(at..).and_then(unframe) {
        out.push((at..at + n, decode(payload)));
        at += n;
    }
    out
}

/// One record of a start on the pieces that were read so far. `first`: no record before it has its id.
fn replay(pieces: &mut HashMap<PieceId, (u64, Piece)>, rec: Rec, first: bool, turn: u64) {
    let id = rec.id();
    if let Rec::Added { used, text, .. } = rec {
        if first {
            let piece = Piece {
                id,
                used,
                text,
                name: None,
                state: PieceState::Kept,
                keep: Keep::Disk,
            };
            pieces.insert(id, (turn, piece));
        }
        return;
    }
    let Some((last, piece)) = pieces.get_mut(&id) else {
        return;
    };
    match rec {
        Rec::Top { used, .. } => {
            piece.used = used;
            *last = turn;
        }
        Rec::Pinned { on, .. } => {
            let event = if on {
                PieceEvent::Pin
            } else {
                PieceEvent::Unpin
            };
            piece.state = piece.state.transition(event).unwrap_or(piece.state);
        }
        Rec::Named { name, .. } => piece.name = (!name.is_empty()).then_some(name),
        Rec::Gone { .. } => {
            pieces.remove(&id);
        }
        Rec::Added { .. } => {}
    }
}
