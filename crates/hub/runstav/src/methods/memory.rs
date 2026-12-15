//! Memories and research as records (work tracking §5.12, §5.15; `docs/develop/records.md`, "Memories and research"):
//! the user's doors, which the agent hook and `ratatoskr memory` call. The agents' own doors are the tools
//! (`memory_write`, `memory_recall`, …).

use super::method;
use crate::registry::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `records/mirror-kind`'s params.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorKindParams {
    /// The file's absolute path.
    pub path: String,
}

/// What the file is to the records.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorKind {
    /// `memory`, `research`, `memory-index`, or none: the file is no memory or research mirror, or is not a mirror at
    /// all (the hook reads the other mirrors from `records/mirrors`).
    #[serde(default)]
    pub kind: Option<String>,
}

/// A change to the memories.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MemoryWrite {
    /// The memory ID is forgotten, for REASON (a rule is the user's to forget; a candidate is dropped).
    Forget { id: String, reason: String },
    /// The candidate ID is confirmed: it is recalled from now on.
    Confirm { id: String },
    /// An agent's Edit or Write of the memory or research file PATH, which the hook did not let through: the new text is
    /// CONTENT (a Write), or the file's text with OLD changed to NEW (an Edit). The hub makes it a record write, as the
    /// agent AGENT.
    HookWrite {
        path: String,
        #[serde(default)]
        content: Option<String>,
        #[serde(default)]
        old: Option<String>,
        #[serde(default)]
        new: Option<String>,
        #[serde(default)]
        replace_all: bool,
        #[serde(default)]
        agent: Option<String>,
    },
    /// The agent's session ended a segment (`pre-compact`): the transcript entry ENTRY is the boundary of the next recap
    /// of TASK (or of the session's own work, when it has none).
    Boundary {
        session: String,
        #[serde(default)]
        task: Option<String>,
        entry: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryWritten {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// What the hub saved, in the words the hook tells the agent (`saved as memory NAME`).
    #[serde(default)]
    pub saved: Option<String>,
}

/// A read of the memories.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MemoryRead {
    /// Every memory (CANDIDATES: only those waiting for the user).
    List {
        #[serde(default)]
        candidates: bool,
    },
    /// One memory with its state and history.
    Show { id: String },
    /// The weekly check now: its findings, and with RECALL (a file of `{"question", "expected"}` lines) the recall@5.
    Check {
        #[serde(default)]
        recall: Option<String>,
    },
    /// The short index a session starts with: rules, the user's, the facts for the work, the task's recap and dead ends.
    Brief {
        home: String,
        #[serde(default)]
        task: Option<String>,
        #[serde(default)]
        first_message: Option<String>,
    },
    /// What is recalled for a question (the prompt hook asks it).
    Recall {
        home: String,
        query: String,
        #[serde(default)]
        task: Option<String>,
        #[serde(default)]
        k: Option<u32>,
        #[serde(default)]
        tier: Option<String>,
    },
    /// Findings for a question.
    ResearchRecall {
        home: String,
        query: String,
        #[serde(default)]
        k: Option<u32>,
        #[serde(default)]
        grade: Option<String>,
        #[serde(default)]
        since: Option<f64>,
    },
    /// What a record rests on (its tree).
    Why { id: String },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MemoryRows {
    #[serde(default)]
    pub rows: Vec<Value>,
    /// The answer as text, when it is one (a brief, a tree).
    #[serde(default)]
    pub text: Option<String>,
    /// recall@5 of the file `check` read.
    #[serde(default)]
    pub recall_at_5: Option<f64>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "records/mirror-kind", RecordsMirrorKind(MirrorKindParams) -> MirrorKind,
            size: Small,
            classes: [User], writes: false,
            doc: "what a file is to the records: a memory, a research, the memory index, or none",
        ),
        method!(
            "memory/write", MemoryWriteOp(MemoryWrite) -> MemoryWritten,
            size: Small,
            classes: [User], writes: true,
            doc: "memories changed: forget, confirm, an agent's hooked file write made a record write, a recap boundary",
        ),
        method!(
            "memory/read", MemoryReadOp(MemoryRead) -> MemoryRows,
            size: Small,
            classes: [User], writes: false,
            doc: "memories read: the list, one, the weekly check, a session's brief, recall, findings, why",
        ),
    ]
}
