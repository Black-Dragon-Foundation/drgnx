//! The store's one change on the bus. [`transition`] is the commit's second half: the owner calls it once the transaction
//! of `stream_state::transition` has committed, so nothing is published before the commit and nothing else builds a change
//! (the same shape as `urdr::graph::publish`).

use std::collections::BTreeSet;

use skra::{DocId, StreamId};

use crate::stream_state::STORE;

/// Publishes the change of one commit: the version, the streams it moved and the documents it wrote.
pub(crate) fn transition(
    bus: &straumr::Bus,
    instance: &str,
    version: u64,
    streams: &[StreamId],
    docs: &BTreeSet<DocId>,
) {
    bus.publish(straumr::Change::new(
        straumr::StoreId::from(STORE),
        instance.to_string(),
        version,
        None,
        straumr::Delta::Streams {
            streams: streams.iter().map(|s| s.0.to_string()).collect(),
            docs: docs.iter().map(|d| d.0.to_string()).collect(),
        },
    ));
}
