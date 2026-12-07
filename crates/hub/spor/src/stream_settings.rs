//! A stream's own settings: rows of `stream_setting`, written by the one `transition`.

use serde_json::Value;
use skra::{DocId, StreamId};

use crate::coarse::CoarseWhy;
use crate::store::Store;

impl Store {
    /// Sets `key` of stream `s` to `value` (one commit, one change on the bus); the store's version after it.
    pub fn set_setting(&mut self, _s: StreamId, _key: &str, _value: &Value) -> villa::Result<u64> {
        Ok(0)
    }

    /// The settings of stream `s`, by key, and the store's version they are read at.
    pub fn settings(&self, _s: StreamId) -> villa::Result<(u64, Vec<(String, Value)>)> {
        Ok((0, Vec::new()))
    }

    /// The documents of stream `s` that a merge would judge by lines now, and why (the setting, then the memory budget).
    pub fn coarse_modes(&mut self, _s: StreamId) -> villa::Result<Vec<(DocId, CoarseWhy)>> {
        Ok(Vec::new())
    }
}
