//! Merges of the index's segments that never hold the store thread (speed design §2.7): size-tiered, begun and
//! written in chunks of one small transaction each, swapped in by one more, never inside a pass's last batch. A merge
//! changes no answer, so no epoch moves. The steps are [`Change::Merge`] commands of the one writer
//! (`snapshot/ngram.rs` has their SQL, and why a blob that comes back mid-merge is not lost); the owner schedules them
//! as an effect after a commit ([`crate::maintain`]), never on a timer.

use crate::snapshot::{Change, Outcome};
use crate::store::{CodeStore, StoreError};

/// What one step of a merge did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStep {
    /// Nothing to merge.
    Idle,
    /// A merge began: its inputs are chosen and its `building` segment is made.
    Began,
    /// One chunk of grams was written to the building segment, or of a dropped segment's rows was deleted.
    Chunk,
    /// The building segment became `live` and its inputs `dropped`.
    Swapped,
}

/// A segment's state: a `building` one is read by no query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegState {
    Building,
    Live,
    Dropped,
}

impl SegState {
    fn parse(s: &str) -> SegState {
        match s {
            "building" => SegState::Building,
            "dropped" => SegState::Dropped,
            _ => SegState::Live,
        }
    }
}

/// One segment as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegInfo {
    pub id: i64,
    /// Its size tier (the log to the base 8 of its blob count).
    pub level: u32,
    pub state: SegState,
    pub blobs: u32,
}

/// How many grams of each input one chunk of a merge reads, unless [`CodeStore::set_merge_chunk`] says another. A step can
/// end earlier, at a number of bytes written (`snapshot/ngram.rs`).
pub const CHUNK: usize = 512;

/// A write with fewer new blobs than this keeps them fresh, and this many fresh ones are written as one segment, unless
/// [`CodeStore::set_fresh_min`] says another count for the second.
pub const FRESH: usize = 64;

/// One step of the merge, in its own transaction.
pub async fn step(store: &CodeStore) -> Result<MergeStep, StoreError> {
    let chunk = store.merge_chunk();
    let fresh = store.fresh_min();
    let done = store
        .apply(vec![Change::Merge { chunk, fresh }])
        .await?
        .outcomes()?;
    Ok(done
        .into_iter()
        .find_map(|o| match o {
            Outcome::Merge(s) => Some(s),
            _ => None,
        })
        .unwrap_or(MergeStep::Idle))
}

/// The most steps that one run of the merger takes ([`maintain`], and the project's own loop).
pub const MAX_STEPS: usize = 32_768;

/// What the owner runs after commits (a pass's, a save's), off the commit's own job: the base view's delta folded when it
/// is due, then the index's merge a step at a time (each its own small transaction, so a query or a save is answered
/// between them) until nothing is due. Never inside a pass's last batch.
pub async fn maintain(store: &CodeStore) -> Result<(), StoreError> {
    if let Some(fold) = store.fold_begin(crate::tree::View::Base).await? {
        store.fold_swap(fold).await?;
    }
    for _ in 0..MAX_STEPS {
        if step(store).await? == MergeStep::Idle {
            break;
        }
    }
    Ok(())
}

impl CodeStore {
    /// Every segment of the index, with its state.
    pub async fn ngram_segments(&self) -> Result<Vec<SegInfo>, StoreError> {
        Ok(self
            .handle()
            .read(|c| {
                let rows = c
                    .prepare("select id, state, blobs from ngram_seg order by id")?
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows
                    .into_iter()
                    .map(|(id, state, blobs)| SegInfo {
                        id,
                        level: crate::snapshot::tier(blobs),
                        state: SegState::parse(&state),
                        blobs: u32::try_from(blobs).unwrap_or(u32::MAX),
                    })
                    .collect())
            })
            .await?)
    }
}
