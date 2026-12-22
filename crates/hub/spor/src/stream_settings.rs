//! A stream's own settings: rows of `stream_setting`, written by the one `transition`. The store reads its own row first, so
//! a merge needs no copy of the hub's settings (the editor's `skipan` level is a write-through copy of these rows).

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::Value;
use skra::{DocId, StreamId};

use crate::coarse::{CoarseWhy, MergeMode, merge_mode};
use crate::db;
use crate::store::Store;
use crate::stream_state::StreamEvent;

impl Store {
    /// Sets `key` of stream `s` to `value` (one commit, one change on the bus); the store's version after it.
    pub fn set_setting(&mut self, s: StreamId, key: &str, value: &Value) -> villa::Result<u64> {
        let (_, _, version) = self.run(
            s,
            &StreamEvent::SetSetting {
                key: key.to_owned(),
                value_json: value.to_string(),
            },
            &[s],
            BTreeSet::new(),
        )?;
        Ok(version)
    }

    /// The settings of stream `s`, by key, and the store's version they are read at.
    pub fn settings(&self, s: StreamId) -> villa::Result<(u64, Vec<(String, Value)>)> {
        let mut st = self
            .owned
            .conn()
            .prepare("select key, value_json from stream_setting where stream = ?1 order by key")
            .map_err(db)?;
        let rows = st
            .query_map([s.0 as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let mut out = Vec::with_capacity(rows.len());
        for (k, text) in rows {
            let v = serde_json::from_str(&text).map_err(|e| {
                villa::Error::invalid("a stream setting in streams.db does not read").with_source(e)
            })?;
            out.push((k, v));
        }
        Ok((self.version()?, out))
    }

    /// The value of the stream's own row for `key`, if it has one.
    pub(crate) fn own_setting(&self, s: StreamId, key: &str) -> Option<Value> {
        let text: String = self
            .owned
            .conn()
            .query_row(
                "select value_json from stream_setting where stream = ?1 and key = ?2",
                (s.0 as i64, key),
                |r| r.get(0),
            )
            .ok()?;
        serde_json::from_str(&text).ok()
    }

    /// The documents of stream `s` that a merge would judge by lines now, and why (the setting, then the memory budget).
    pub fn coarse_modes(
        &mut self,
        b2: &saman::Blocking,
        s: StreamId,
    ) -> villa::Result<Vec<(DocId, CoarseWhy)>> {
        let paths: Vec<(PathBuf, DocId)> = self.paths(b2, s)?.into_iter().collect();
        let above = self.coarse_above(s);
        let mut out = Vec::new();
        for (path, doc) in paths {
            let bytes = self.text(b2, s, &path)?.map_or(0, |b| b.len() as u64);
            if let MergeMode::Lines(why) = merge_mode(bytes, above, &self.budget) {
                out.push((doc, why));
            }
        }
        Ok(out)
    }
}
