//! TEMPORARY stubs for the red run: every method compiles and returns a wrong value. Deleted when the real code lands.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hulda::Secret;
use skra::{DocId, Event, EventId, JournalPos, Op, StreamId, TaskId, Version, WriterId};
use straumr::Bus;

use crate::coarse::MergeBudget;
use crate::types::{
    Cause, CloseWhy, ConflictView, MergeReport, Stream, StreamState, TakeFrom, Taken, UndoScope,
    WriterSpec,
};

/// An effect row of the outbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectRow {
    pub kind: String,
    pub payload: String,
}

/// A batch written to its segment and not yet committed.
pub struct Staged(pub Vec<u8>);

/// What compaction keeps.
pub struct Keep {
    pub versions: Vec<Version>,
}

/// One compaction step's result.
pub enum Step {
    More { folded: u32 },
    Done { freed: u64 },
}

/// What a redaction overwrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Redacted {
    pub events: u32,
    pub snapshots: u32,
    pub forks: u32,
}

/// The store of streams.
pub struct Store(pub Vec<u8>);

pub fn doc_of(_op: &Op) -> Option<DocId> {
    None
}

pub fn compact_step(_st: &mut Store, _s: StreamId, _k: &Keep, _max: u32) -> villa::Result<Step> {
    Ok(Step::Done { freed: 0 })
}

pub fn redact(
    _st: &mut Store,
    _s: StreamId,
    _target: EventId,
    _by: WriterId,
) -> villa::Result<Redacted> {
    Ok(Redacted::default())
}

impl Store {
    pub fn open_with(
        _root: &Path,
        _key: Secret<[u8; 32]>,
        _bus: Bus,
        _synchronous_full: bool,
    ) -> villa::Result<Store> {
        Ok(Store(Vec::new()))
    }
    pub fn writer(&mut self, _spec: WriterSpec) -> villa::Result<WriterId> {
        Ok(WriterId([0; 16]))
    }
    pub fn writer_of(&self, _id: WriterId) -> Option<WriterSpec> {
        None
    }
    pub fn trunk(&mut self, _branch: &str) -> villa::Result<StreamId> {
        Ok(StreamId(0))
    }
    pub fn fork(&mut self, _parent: StreamId, _task: TaskId) -> villa::Result<StreamId> {
        Ok(StreamId(0))
    }
    pub fn stream(&self, _s: StreamId) -> villa::Result<Stream> {
        Ok(Stream {
            id: StreamId(0),
            task: None,
            parent: None,
            branch: None,
            state: StreamState::Closed {
                why: CloseWhy::User,
            },
        })
    }
    pub fn stream_for(&mut self, _task: Option<TaskId>, _branch: &str) -> villa::Result<StreamId> {
        Ok(StreamId(0))
    }
    pub fn take(
        &mut self,
        _s: StreamId,
        _evs: &[Event],
        _cause: &Cause,
        _from: TakeFrom,
    ) -> villa::Result<Taken> {
        Ok(Taken::default())
    }
    pub fn stage(
        &mut self,
        _s: StreamId,
        _evs: &[Event],
        _cause: &Cause,
        _from: TakeFrom,
    ) -> villa::Result<Staged> {
        Ok(Staged(Vec::new()))
    }
    pub fn commit(&mut self, _staged: Staged) -> villa::Result<Taken> {
        Ok(Taken::default())
    }
    pub fn events(
        &mut self,
        _s: StreamId,
        _doc: Option<DocId>,
        _after: &Version,
    ) -> villa::Result<Vec<Event>> {
        Ok(Vec::new())
    }
    pub fn verify(&mut self, _s: StreamId) -> villa::Result<()> {
        Ok(())
    }
    pub fn set_segment_events(&mut self, _n: u32) {}
    pub fn next_seq(&mut self, _s: StreamId, _w: WriterId) -> villa::Result<u64> {
        Ok(0)
    }
    pub fn stream_version(&mut self, _s: StreamId) -> villa::Result<Version> {
        Ok(Version::default())
    }
    pub fn cause_of(&self, _s: StreamId, _e: EventId) -> villa::Result<Option<Cause>> {
        Ok(Some(Cause::default()))
    }
    pub fn journal_pos(&self, _root: &Path, _doc: DocId) -> villa::Result<Option<JournalPos>> {
        Ok(Some(JournalPos {
            segment: 0,
            offset: 0,
        }))
    }
    pub fn effects(&self) -> villa::Result<Vec<EffectRow>> {
        Ok(Vec::new())
    }
    pub fn version(&self) -> villa::Result<u64> {
        Ok(0)
    }
    pub fn close(&mut self, _s: StreamId, _why: CloseWhy) -> villa::Result<()> {
        Ok(())
    }
    pub fn merge(&mut self, _into: StreamId, _from: StreamId) -> villa::Result<MergeReport> {
        Ok(MergeReport {
            version: Version::default(),
            conflicts: Vec::new(),
            took: std::time::Duration::ZERO,
            modes: Vec::new(),
        })
    }
    pub fn text(&mut self, _s: StreamId, _p: &Path) -> villa::Result<Option<Vec<u8>>> {
        Ok(None)
    }
    pub fn paths(&mut self, _s: StreamId) -> villa::Result<BTreeMap<PathBuf, DocId>> {
        Ok(BTreeMap::new())
    }
    pub fn undo_writer(
        &mut self,
        _s: StreamId,
        _w: WriterId,
        _scope: UndoScope,
    ) -> villa::Result<Vec<Event>> {
        Ok(Vec::new())
    }
    pub fn conflicts(&mut self, _s: StreamId) -> villa::Result<Vec<ConflictView>> {
        Ok(Vec::new())
    }
    pub fn resolve(
        &mut self,
        _s: StreamId,
        _c: EventId,
        _keep: Vec<EventId>,
        _by: WriterId,
    ) -> villa::Result<Event> {
        Err(villa::Error::internal("a stub"))
    }
    pub fn transform_pos(
        &mut self,
        _s: StreamId,
        _doc: DocId,
        _pos: usize,
        _from: &Version,
    ) -> villa::Result<usize> {
        Ok(0)
    }
    pub fn set_settings(&mut self, _s: Arc<skipan::SettingsSnapshot>) {}
    pub fn set_budget(&mut self, _b: MergeBudget) {}
    pub fn disk_bytes(&self, _s: StreamId) -> villa::Result<u64> {
        Ok(0)
    }
}
