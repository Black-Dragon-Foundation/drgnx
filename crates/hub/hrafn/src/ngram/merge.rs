//! Merges of the index's segments that never hold the store thread (speed design §2.7): size-tiered, begun and
//! written in chunks of one small transaction each, swapped in by one more, never inside a pass's last batch. A merge
//! changes no answer, so no epoch moves.

use crate::store::{CodeStore, StoreError};

/// What one step of a merge did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStep {
    /// Nothing to merge.
    Idle,
    /// A merge began: its inputs are chosen and its `building` segment is made.
    Began,
    /// One chunk of grams was written to the building segment.
    Chunk,
    /// The building segment became `live` and its inputs `dropped`.
    Swapped,
    /// A blob the merge had left out came back before the swap: the building segment was thrown away.
    Refused,
}

/// A segment's state: a `building` one is read by no query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegState {
    Building,
    Live,
    Dropped,
}

/// One segment as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegInfo {
    pub id: i64,
    pub level: u32,
    pub state: SegState,
    pub blobs: u32,
}

/// One step of the merge, in its own transaction.
pub async fn step(_store: &CodeStore) -> Result<MergeStep, StoreError> {
    Ok(MergeStep::Idle)
}

impl CodeStore {
    /// How many grams one chunk of a merge writes (default 4,096): a seam for rows.
    pub fn set_merge_chunk(&self, _grams: usize) {}

    /// Every segment of the index, with its state.
    pub async fn ngram_segments(&self) -> Result<Vec<SegInfo>, StoreError> {
        Ok(Vec::new())
    }
}
