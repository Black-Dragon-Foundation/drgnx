//! Other agent CLIs' past sessions (Claude Code, Codex): listed, searched, opened read-only as transcripts
//! and resumed (`docs/guide/agents.md`, "Past sessions").  The hub reads the CLIs' own files read-only and indexes
//! them in `history.db`; these methods are the user's alone, and no agent tool reaches them.

use super::method;
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Cursor, null_as_empty};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The program that wrote a conversation.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Program {
    /// Its word in ids and requests: `codex`.
    pub word: String,
    /// Its name for the user: "Codex".
    pub name: String,
    /// The letters of its disc.
    pub sign: String,
}

/// One past session as its row shows it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastSession {
    pub program: Program,
    /// The CLI's own session id (what its resume command takes).
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
    pub turns: u64,
    /// A program started it with no person at it: counted apart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_program: bool,
    /// A drgnx session resumed from it, when one runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
}

/// `agents/history/subscribe`: the caller's VIEW shows the past sessions as rows, the workspace's first, narrowed by
/// QUERY (titles and the whole transcripts' text).  With LIMIT the rows are a section of another list (the Agents
/// list's): a header, at most LIMIT sessions, and a last row that says how many more Past Sessions shows.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PastSubscribe {
    pub view: Bounded<String, 256>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<Bounded<String, 512>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PastSearch {
    pub query: Bounded<String, 512>,
    /// How many hits at most: 1 to [`PAST_MAX_LIMIT`]; [`PAST_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `query` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many hits `agents/history/search` answers in a page when `limit` is not given.
pub const PAST_DEFAULT_LIMIT: u32 = 50;

/// The most hits that `limit` of `agents/history/search` may ask for.
pub const PAST_MAX_LIMIT: u32 = 200;

/// One search hit: its session and a piece of the text that matched.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastHit {
    pub session: PastSession,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct PastHits {
    /// A page of the hits, best first.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 200))]
    pub hits: Vec<PastHit>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many hits follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PastRef {
    /// The program's word.
    pub program: Bounded<String, 32>,
    pub id: Bounded<String, 256>,
}

/// `agents/history/open`'s answer: the view that shows the transcript (`agent-history/PROVIDER:ID`) and the session.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct PastOpened {
    pub view: String,
    pub session: PastSession,
    /// The command that resumes it in a terminal, as argv (never a shell string), run in the session's cwd.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub argv: Vec<String>,
    /// Whether Resume here can run: an agent profile for the provider exists.
    pub resume_here: bool,
}

/// The user's yes to a conversation that another service reads from now on.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastYes {
    /// The agent profile that the question named.
    pub profile: Bounded<String, 128>,
    /// The service that the question named.
    pub to: Bounded<String, 128>,
}

/// The conversation goes on as a drgnx agent, on a copy of it in the session's own folder.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PastResume {
    /// The program's word.
    pub program: Bounded<String, 32>,
    pub id: Bounded<String, 256>,
    /// The folder it goes on in (default: the one it worked in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yes: Option<PastYes>,
    /// The agent profile (default: the program's own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Bounded<String, 128>>,
}

/// Nothing was started: the service that reads the conversation would be another one, or is not known.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastNeedsYes {
    /// Who the file says answered; empty when it names none.
    pub from: String,
    /// Who would read it.
    pub to: String,
    pub profile: String,
}

/// Either the session that now runs, or the question to ask first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastResumed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_yes: Option<PastNeedsYes>,
    /// The folder the conversation worked in is gone: nothing started; the same call with `folder` goes on elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_gone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastScanned {
    /// The sessions indexed now.
    pub sessions: u64,
}

/// One CLI whose session files read with many lines this build does not know.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PastDrift {
    pub program: Program,
    /// Files at 20% unknown lines or more, over at least 10 lines.
    pub files: u64,
    /// The share of unknown lines over those files, in percent.
    pub unknown_pct: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct PastStatus {
    pub on: bool,
    pub sessions: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub drift: Vec<PastDrift>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "agents/history/search", PastSearch(PastSearch) -> PastHits,
            size: Paged { default: PAST_DEFAULT_LIMIT, max: PAST_MAX_LIMIT },
            classes: [User], writes: false, program: Never at "the Agents panel, \"Earlier conversations\"",
            doc: "past sessions whose title or transcript holds every word of the query, best first, with a snippet, a page at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "agents/history/open", PastOpen(PastRef) -> PastOpened,
            size: Small,
            classes: [User], writes: false, program: Never at "the Agents panel, \"Earlier conversations\"",
            doc: "a past session's transcript as a read-only view, and how it resumes",
        ),
        method!(
            "agents/history/resume", PastResume(PastResume) -> PastResumed,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "a past session continued as a drgnx agent through its program's ACP adapter, on a copy; it starts nothing and asks when another service would read it",
        ),
        method!(
            "agents/history/rescan", PastRescan(super::Empty) -> PastScanned,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the CLIs' folders read again for past sessions (read-only)",
        ),
        method!(
            "agents/history/status", PastStatus(super::Empty) -> PastStatus,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "whether past sessions are on, how many are indexed, and the CLIs whose files read with many unknown lines (format drift)",
        ),
    ]
}
