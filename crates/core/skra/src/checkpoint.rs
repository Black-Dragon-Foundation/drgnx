//! Checkpoints every `CHECKPOINT_EVERY` events of one document, so that an open replays at most 127 of them.
//!
//! A checkpoint is where a replay can start: a snapshot record of the document's text in the log (`Text`), or, for a huge
//! document that was saved, the saved file itself (`File`, with its modification time and length, so a file that changed
//! since is noticed). The index of checkpoints lives in the stream store (`spor`), which implements [`IndexSource`]: there
//! is no checkpoint file per document.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::event::{DocId, Record, Snapshot, Version};
use crate::segment::Segment;

/// Events between two checkpoints of one document. An open replays at most `CHECKPOINT_EVERY - 1`.
pub const CHECKPOINT_EVERY: u32 = 128;

/// Where a replay of a document can start from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checkpoint {
    /// The document's text is in the snapshot record at this offset.
    Text { snapshot_off: u64 },
    /// The document is this file as it was saved (huge documents: the base stays mapped).
    File {
        path: PathBuf,
        mtime_ns: i128,
        len: u64,
    },
}

#[derive(Clone, Debug)]
struct Point {
    replay_from: u64,
    cp: Checkpoint,
}

/// The checkpoints of one document: every `CHECKPOINT_EVERY` events, where to start a replay.
#[derive(Clone, Debug, Default)]
pub struct DocIndex {
    events: u32,
    points: Vec<Point>,
}

impl DocIndex {
    pub fn new() -> DocIndex {
        DocIndex::default()
    }

    /// How many events of the document were noted.
    pub fn events(&self) -> u32 {
        self.events
    }

    /// Notes one more event of the document. `true` when a checkpoint is due: the count is a multiple of
    /// `CHECKPOINT_EVERY`.
    pub fn note_event(&mut self) -> bool {
        self.events += 1;
        self.events.is_multiple_of(CHECKPOINT_EVERY)
    }

    /// Records a checkpoint at the events noted so far: a replay starts at `replay_from` (the offset after the
    /// checkpoint's record, or of the first event since the save).
    pub fn push(&mut self, replay_from: u64, cp: Checkpoint) {
        self.points.push(Point { replay_from, cp });
    }

    /// The latest checkpoint.
    pub fn latest(&self) -> Option<(u64, Checkpoint)> {
        self.points.last().map(|p| (p.replay_from, p.cp.clone()))
    }
}

/// What the open path asks for a document's latest checkpoint.
pub trait IndexSource {
    /// The latest checkpoint of `doc`: the offset a replay starts at, and the checkpoint. `None`: replay from the start.
    fn checkpoint_before(&self, doc: DocId) -> Option<(u64, Checkpoint)>;
}

impl IndexSource for HashMap<DocId, DocIndex> {
    fn checkpoint_before(&self, doc: DocId) -> Option<(u64, Checkpoint)> {
        self.get(&doc).and_then(DocIndex::latest)
    }
}

/// Writes a snapshot record of `doc`'s text (`buffer`, at version `at`) and returns the checkpoint for it: the offset
/// a replay starts at (just after the snapshot) and the `Text` checkpoint.
pub fn write_checkpoint(
    seg: &Segment,
    doc: DocId,
    path: &Path,
    bytes: bool,
    buffer: &vefr::Buffer,
    at: &Version,
) -> villa::Result<(u64, Checkpoint)> {
    let text = buffer.slice(0..buffer.len_chars());
    let snapshot_off = seg.append(&Record::Snapshot(Snapshot {
        at: at.clone(),
        docs: vec![(doc, path.to_path_buf(), bytes, text)],
    }))?;
    Ok((seg.next_offset(), Checkpoint::Text { snapshot_off }))
}

/// The modification time (nanoseconds) and length of the file now: what a `File` checkpoint holds.
pub fn file_stamp(b: &saman::Blocking, path: &Path) -> villa::Result<(i128, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = eitri::fs::metadata(b, path)?;
    let ns = i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec());
    Ok((ns, m.len()))
}
