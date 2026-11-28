//! The merge queue (work tracking §5.3; `docs/develop/records.md`, "The merge queue"): the branches the manager means
//! to land, in order, each with its head, target, the tasks it carries and the merges it waits for.  The manager still
//! runs the merge; the queue records the order and the readiness, and the hub's ref watcher marks a merge landed.

use super::method;
use crate::registry::Method;
use crate::types::null_as_empty;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One merge of the queue.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeRow {
    pub id: String,
    pub branch: String,
    pub head: String,
    pub target: String,
    /// `queued`, `gating`, `ready`, `landed` or `refused`.
    pub state: String,
    /// 1 is next (the open ones; a closed one keeps its last).
    pub position: u32,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub tasks: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub waits_for: Vec<String>,
    /// The green run that made it ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_run: Option<String>,
    /// Landed: the target's head when it was seen there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// Refused: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    /// The open merges in position order, then the landed and refused ones, latest first.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub merges: Vec<MergeRow>,
}

/// A change to the queue.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum QueueWrite {
    /// A merge of BRANCH at HEAD into TARGET at the queue's end.
    Add {
        branch: String,
        head: String,
        target: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tasks: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        waits_for: Vec<String>,
    },
    /// The merge moves to POSITION (1 is next).
    Order { id: String, position: u32 },
    /// The merge's gate is running on its head.
    Gating { id: String },
    /// The merge is ready: RUN is a green run on its head (refused otherwise).
    Ready { id: String, run: String },
    /// The merge leaves the queue for REASON.
    Refuse { id: String, reason: String },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueWritten {
    /// The merge written.
    pub id: String,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "queue/list", QueueList(super::Empty) -> Queue,
            classes: [User], writes: false,
            doc: "the merge queue: the open merges in order with their tasks and waits, then the landed and refused ones",
        ),
        method!(
            "queue/write", QueueWrite(QueueWrite) -> QueueWritten,
            classes: [User], writes: true,
            doc: "the merge queue changed: add a merge, order, gating, ready (refused without a green run on the merge's head) or refuse",
        ),
    ]
}
