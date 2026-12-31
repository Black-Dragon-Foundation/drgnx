//! The conversation of the Agents panel (docs/develop/agents-panel.md): a session's entries folded into blocks, read a
//! page at a time by the views that hold it, with the event `agent-talk` for what changes while they do.

use super::agent_rows::{RowQueued, RowRequest};
use super::{invalid, method};
use crate::registry::Method;
use crate::types::Id;
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `agents/talk/open`: the view HOLDER of this connection holds SESSION from now on, and gets its last LAST blocks
/// (100 without one, at most 200).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct OpenParams {
    pub session: Id,
    pub holder: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<u32>,
}

/// `agents/talk/page`: the blocks before BEFORE (the newest of them) or after AFTER, exactly one of the two. EPOCH is
/// the one the view's blocks came with.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PageParams {
    pub session: Id,
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `agents/talk/block`: what is inside the block BLOCK.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct BlockParams {
    pub session: Id,
    pub epoch: u64,
    pub block: u64,
}

/// `agents/talk/close` and `agents/talk/focus`: a view of this connection.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct HolderParams {
    pub holder: Id,
}

/// One block. Its ID is the number of its first entry, which does not change within an epoch.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct TalkBlock {
    pub id: u64,
    #[serde(flatten)]
    pub body: BlockBody,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BlockBody {
    You {
        text: String,
        #[serde(default)]
        more: bool,
    },
    Explored {
        reads: u32,
        searches: u32,
        secs: u32,
        /// The names of the last files that were read, at most 3.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[schemars(length(max = 3))]
        names: Vec<String>,
        /// The status of the last step.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        status: String,
    },
    /// What the agent said; MORE: it is longer than 64 KiB and is cut here.
    Text {
        text: String,
        #[serde(default)]
        more: bool,
    },
    Finding {
        conclusion: String,
        text: String,
    },
    Edit {
        path: String,
        plus: u32,
        minus: u32,
        #[serde(default)]
        secs: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        status: String,
        /// The rules of the project that allowed it, in words.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[schemars(length(max = 16))]
        ruled: Vec<String>,
    },
    Step {
        title: String,
        tool: String,
        status: String,
        /// The text of the step was not saved: it names a private file.
        #[serde(default)]
        private: bool,
        #[serde(default)]
        secs: u32,
        /// The rules of the project that allowed it, in words.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[schemars(length(max = 16))]
        ruled: Vec<String>,
    },
    Answered {
        title: String,
        answer: String,
        by: String,
        /// The rules of the project that allowed it, in words.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[schemars(length(max = 16))]
        named: Vec<String>,
    },
    Subagent {
        title: String,
        steps: u32,
    },
    Notice {
        text: String,
        error: bool,
    },
    /// The user went back to an earlier step here (seconds since the epoch).
    Cut {
        at: f64,
    },
    /// One entry that could not be read.
    Lost,
}

/// What stands below the last block and has no entry.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct TalkTail {
    pub requests: Vec<RowRequest>,
    /// What the turn does now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
    pub queue: Vec<RowQueued>,
}

/// Where the blocks come from.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "from", rename_all = "kebab-case")]
pub enum TalkSource {
    /// The running process.
    Live,
    /// The saved conversation.
    Stored,
    /// There is no conversation.
    Gone,
    Unreadable {
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Talk {
    pub source: TalkSource,
    /// 0 for a saved conversation. Another number: the numbers of the blocks can mean other entries, so the view asks
    /// again.
    pub epoch: u64,
    /// The number of the last event `agent-talk` that these blocks hold: the next one is this and one. 0 for a saved one.
    #[serde(default)]
    pub seq: u64,
    /// At most 200 and 1 MiB, the oldest first.
    pub blocks: Vec<TalkBlock>,
    /// There are blocks before the first one.
    pub earlier: bool,
    /// There are blocks after the last one.
    pub later: bool,
    pub tail: TalkTail,
}

/// One step inside an explored run or a subagent's work.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InsideStep {
    pub entry: u64,
    pub title: String,
    pub tool: String,
    pub status: String,
    #[serde(default)]
    pub private: bool,
}

/// One comparison of an edit.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InsideDiff {
    pub path: String,
    pub old: String,
    pub new: String,
    /// The two texts are cut at 256 KiB.
    #[serde(default)]
    pub more: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Inside {
    pub steps: Vec<InsideStep>,
    pub diffs: Vec<InsideDiff>,
    /// The whole text of a `text` or `you` block that was cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The tool call whose output `agents/tool-output` gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// The event `agent-talk`: the blocks from FROM on are these now (at most 200 and 1 MiB), with the tail. RESET: the
/// change does not fit, or the epoch is new; the view reads its page again.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct AgentTalk {
    pub session: String,
    pub epoch: u64,
    #[serde(default)]
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<TalkBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<TalkTail>,
    #[serde(default)]
    pub reset: bool,
}

fn check_page(p: &PageParams) -> Result<(), Error> {
    if p.before.is_some() == p.after.is_some() {
        return Err(invalid("before", "one of before and after"));
    }
    Ok(())
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "agents/talk/open", AgentsTalkOpen(OpenParams) -> Talk,
            size: Small,
            classes: [User], writes: false, program: Never at "the window of the conversation",
            doc: "a view of this connection holds the session's conversation: its last blocks, and agent-talk for each change while it is held",
        ),
        method!(
            "agents/talk/page", AgentsTalkPage(PageParams) -> Talk,
            size: Small,
            classes: [User], writes: false, program: Never at "the window of the conversation",
            doc: "the blocks before or after one, at most 200 and 1 MiB",
            check: check_page,
        ),
        method!(
            "agents/talk/block", AgentsTalkBlock(BlockParams) -> Inside,
            size: Small,
            classes: [User], writes: false, program: Never at "the window of the conversation",
            doc: "what is inside a block: its steps, its comparisons, its whole text, or the tool call of its output",
        ),
        method!(
            "agents/talk/close", AgentsTalkClose(HolderParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never at "the window of the conversation",
            doc: "the view holds the conversation no more",
        ),
        method!(
            "agents/talk/focus", AgentsTalkFocus(HolderParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never at "the window of the conversation",
            doc: "the user's last key or click was in this view: an agent's first call to the editor goes to its window",
        ),
    ]
}
