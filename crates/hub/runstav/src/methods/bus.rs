//! The change bus (`bus/*`, data-flow design §3, §8; docs/develop/bus.md): a connection follows the stores' versioned changes
//! from its cursors, resumes from them after a disconnect, and is told by one typed `Resync` when a cursor cannot be served.

use super::{Empty, method};
use crate::registry::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use straumr::Cursor;

/// `bus/subscribe`'s params: the cursors of the stores to follow, one each. A store the connection has seen nothing of
/// takes `Cursor::start`'s `{instance_id: "", version: 0}`: it hears one `bus/resync` to the head, then the changes.
/// A second `bus/subscribe` on a connection replaces its first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscribeParams {
    pub cursors: Vec<Cursor>,
}

/// `bus/subscribe`'s answer: the cursors the subscription starts from, as the hub took them (a cursor of a store the hub
/// has no change of yet is kept as asked).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Subscribed {
    #[schemars(length(max = 256))]
    pub cursors: Vec<Cursor>,
}

/// `bus/heads`' answer: every store the hub knows, with its instance and its newest version: the snapshot handle a
/// `bus/resync` names, for a subscriber that starts from nothing.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Heads {
    #[schemars(length(max = 256))]
    pub heads: Vec<Cursor>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "bus/subscribe", BusSubscribe(SubscribeParams) -> Subscribed,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "follow the stores' changes from these cursors: every change after a cursor comes as a bus/change event in commit order per store, and a cursor the hub cannot serve (it is behind the ring, its store is another instance, or it is new) as one bus/resync naming the head to read a snapshot at; a second call replaces the first",
        ),
        method!(
            "bus/unsubscribe", BusUnsubscribe(Empty) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "stop the connection's bus subscription",
        ),
        method!(
            "bus/heads", BusHeads(Empty) -> Heads,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "every store's instance and newest version",
        ),
    ]
}
