//! Paragraph comments (docs/develop/hub.md, "Paragraph comments"): a thread on one paragraph of a spec, plan, decision
//! or task, kept as a `comment` record with a `comments_on` link whose data is its [`Anchor`].  The hub steers a new
//! comment to the record's writer (never cancelling its turn), and that agent answers with the `comment_reply` tool.

use super::method;
use crate::registry::Method;
use crate::types::Cursor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a thread sits: the paragraph under the headings HEADING, found by KEY (a digest of its text, whitespace
/// folded) and shown by QUOTE.  `state`: `here` (the paragraph is as it was), `moved` (it was rewritten: the thread
/// follows the paragraph that replaced it) or `removed` (gone: the quote is kept).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    /// The headings above the paragraph, outermost first; at most 32 (a document nests far less).
    #[serde(default)]
    #[schemars(length(max = 32))]
    pub heading: Vec<String>,
    /// 16 hex digits; on `comments/add`, empty: the paragraph is found by `quote`.
    #[serde(default)]
    pub key: String,
    /// The paragraph's text, at most 200 characters.
    #[serde(default)]
    pub quote: String,
    #[serde(default = "here")]
    pub state: String,
}

fn here() -> String {
    "here".into()
}

/// `comments/add`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddParams {
    /// The record commented on: `spec:ID`, `plan:ID`, `decision:N` or `task:ID`.
    pub record: String,
    /// The paragraph: its key, or its text as `quote` (the hub finds it and fills the rest).
    pub anchor: Anchor,
    pub text: String,
}

/// `comments/add`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Added {
    pub comment: String,
    /// The session it was steered to; none: no agent is writing the record, and the thread waits for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_to: Option<String>,
    pub anchor: Anchor,
}

/// `comments/reply`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyParams {
    /// Any comment of the thread.
    pub comment: String,
    pub text: String,
}

/// `comments/list`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub record: String,
    /// How many threads at most: 1 to [`LIST_MAX_LIMIT`]; [`LIST_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `record` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many threads `comments/list` answers when `limit` is not given.
pub const LIST_DEFAULT_LIMIT: u32 = 50;

/// The most threads `limit` of `comments/list` may ask for.
pub const LIST_MAX_LIMIT: u32 = 200;

/// `comments/resolve`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveParams {
    /// Any comment of the thread.
    pub comment: String,
}

/// One comment.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub id: String,
    pub text: String,
    /// `user` or the session that answered.
    pub author: String,
    pub at: f64,
}

/// A thread: its first comment, where it sits, and the replies in order.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Thread {
    pub root: Comment,
    pub anchor: Anchor,
    /// At most 256: a thread of a paragraph is a short talk.
    #[schemars(length(max = 256))]
    pub replies: Vec<Comment>,
    /// The session it was steered to; none: it waits ("no agent is writing it").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_to: Option<String>,
    #[serde(default)]
    pub resolved: bool,
}

/// Every thread of a record, oldest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Threads {
    pub threads: Vec<Thread>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many threads follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "comments/add", CommentsAdd(AddParams) -> Added,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "a comment on a paragraph of a spec, plan, decision or task: a new thread, steered to the agent writing the record (never cancelling its turn); with none, it waits",
        ),
        method!(
            "comments/reply", CommentsReply(ReplyParams) -> Comment,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "the user's reply in a comment's thread, steered to the agent it was sent to",
        ),
        method!(
            "comments/list", CommentsList(ListParams) -> Threads,
            size: Paged { default: LIST_DEFAULT_LIMIT, max: LIST_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "a record's comment threads, a page at a time (limit, cursor; next and remaining in the answer): each one's anchor (here, moved or removed), replies, and the agent it went to",
        ),
        method!(
            "comments/resolve", CommentsResolve(ResolveParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "a comment's thread marked resolved",
        ),
    ]
}
