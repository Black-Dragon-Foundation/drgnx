//! The events a hub sends unasked, `{event, data}`: the nine the old Lisp backend broadcast and the front's own `challenge`, `notice`,
//! `gateway/need-keys`, `gateway/keys-changed`, `settings/proposed` and `settings/explain` (the agents' settings tools, to the editor),
//! and the agent core's `agent-step`, `exec-done`, `supervisor` and `records-notice` (agent system part 1), and
//! the mirrors' `mirror-state`.  The hub sends them all; `card` and `lease-released` were the Lisp backend's, and no one sends them now.

use crate::cap::Caps;
use crate::methods::agents::{Entry, Snapshot};
use crate::methods::gateway::KeysHeld;
use crate::methods::hub::EventsPage;
use crate::registry::{check_as, schema_of};
use crate::types::{Nonce, null_as_empty};
use crate::wire::Error;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{LazyLock, OnceLock};

/// One event: its name, a line of doc, the JSON Schema of its `data` and its check (decode, then re-encode).
pub struct EventType {
    pub name: &'static str,
    pub doc: &'static str,
    pub data: fn() -> Schema,
    pub check: fn(&Value) -> Result<Value, Error>,
}

/// A session's snapshot changed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentEvent {
    pub id: String,
    pub seq: u64,
    pub session: Snapshot,
}

/// Entries new or changed since the last time, `[index, Entry]` each.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentEntries {
    pub id: String,
    pub seq: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub entries: Vec<(u64, Entry)>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseReleased {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
}

/// A request or a task moved to the next provider or profile: the gateway's `{agent, from, to, why}`, a job's with
/// `job` and `task` too.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Card {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A card that lists its answers (a browser row's matrix card): the ids `cards/settle` takes, with their labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<CardChoice>>,
    /// What the user should know before answering, in one line (the hub's text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// One answer a card lists.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CardChoice {
    pub id: String,
    pub label: String,
}

/// A job's status, tasks or open cards changed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobChanged {
    pub id: String,
    /// The job's status as of this change: a subscriber waits for `done` on the event, not on a clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<f64>,
}

/// One request the gateway forwarded, and what it cost.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

/// Providers whose key the hub does not hold, though a registration needs it: an editor hands its keys over.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NeedKeys {
    /// At most 64: the provider table of a hub is far smaller.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 64))]
    pub providers: Vec<String>,
}

/// The front's nonce, sent on accept: the client's proof covers it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    pub nonce: Nonce,
}

/// A message for the user from the hub itself: tidindi's one notice model, on the wire as in the editor's list.
pub use tidindi::Notice;

macro_rules! event {
    ($name:literal, $ty:ty, $doc:literal) => {
        EventType {
            name: $name,
            doc: $doc,
            data: schema_of::<$ty>,
            check: check_as::<$ty>,
        }
    };
}

static EVENTS: LazyLock<Vec<EventType>> = LazyLock::new(|| {
    let mut v = vec![
        event!(
            "agent",
            AgentEvent,
            "a session's snapshot changed (at most one per session per 50 ms)"
        ),
        event!(
            "agent-entries",
            AgentEntries,
            "a session's entries new or changed since the last time, without `rawInput`, only to the connections that subscribed to the session (`agents/entries/subscribe`)"
        ),
        event!(
            "agent-talk",
            crate::methods::agent_talk::AgentTalk,
            "a held conversation's blocks and tail changed, only to the connections with a view of the session (`agents/talk/open`)"
        ),
        event!(
            "events",
            EventsPage,
            "the event log's new rows (at most 200 a time, every 0.25 s at most)"
        ),
        event!("lease-released", LeaseReleased, "a task's claim ran out"),
        event!(
            "fallback",
            Fallback,
            "a request or a task moved to the next provider or profile"
        ),
        event!("card", Card, "a job's card needs the user"),
        event!(
            "job",
            JobChanged,
            "a job's status, tasks or open cards changed"
        ),
        event!("budget", Budget, "a job's spend reached its budget"),
        event!(
            "request",
            Request,
            "the gateway forwarded a request: its tokens and cost"
        ),
        event!(
            "gateway/need-keys",
            NeedKeys,
            "a registration needs keys the hub does not hold (to user connections)"
        ),
        event!(
            "gateway/keys-changed",
            KeysHeld,
            "the providers whose key the hub holds changed: their ids, never a key (to user connections)"
        ),
        event!("challenge", Challenge, "the hub's nonce, sent on accept"),
        event!(
            "notice",
            Notice,
            "a message for the user from the hub itself"
        ),
        event!(
            "settings/proposed",
            crate::methods::settings::Proposed,
            "an agent's granted settings change, as a proposed tx: the editor checks it, writes the file and answers settings/confirm"
        ),
        event!(
            "settings/explain",
            crate::methods::settings::Explain,
            "an agent's settings_get: the editor answers settings/explained with the same req"
        ),
        event!(
            "agent-step",
            crate::methods::timeline::AgentStep,
            "a session's step opened or closed, with its class, stamps and anchors (to subscribers that asked)"
        ),
        event!(
            "runners-telemetry",
            crate::methods::runners::TelemetryBatch,
            "a runner's resource samples and markers for a stream the connection subscribed to (runners/telemetry/subscribe), batched per 16 ms of the runner's clock"
        ),
        event!(
            "runners/need-keys",
            crate::methods::runners::KeyNames,
            "a job needs keys the hub does not hold (names only; to user connections): answered only by a command the user runs"
        ),
        event!(
            "runners/check-ended",
            crate::methods::runners::CheckEnded,
            "a check ended, once every stage's row is final: its verdict (the worst stage), the stages with their verdicts, machines and logs, and the artifact keys they used; it can come more than once for one check"
        ),
        event!(
            "runners/health-ended",
            crate::methods::runners::HealthEnded,
            "a runner's health check ended (to user connections): the runner's name, the verdict (pass, unknown or fail) and the reason in words"
        ),
        event!(
            "agent-buffer",
            crate::methods::editor::BufferFrame,
            "a watched buffer view's frame changed: the agents in it and the gutter, at most once per view per 50 ms of the hub's clock, to the watching connection only (agents/buffer/watch)"
        ),
        event!(
            "agent-presence",
            crate::methods::work::FilePresence,
            "who is in a file now changed: its entries, at most once per file per 100 ms, to the connections that asked (agents/presence/subscribe)"
        ),
        event!(
            "exec-done",
            crate::methods::exec::ExecDone,
            "a job ended: its status, exit and summary"
        ),
        event!(
            "supervisor",
            crate::methods::timeline::SupervisorEvent,
            "the supervisor paused an agent by a rule, with its card"
        ),
        event!(
            "mirror-state",
            crate::methods::records::MirrorState,
            "a mirror moved: its path, its state (rendering, clean, applying, held, detached) and, when held, why; one per move, the file never committed"
        ),
        event!(
            "records-notice",
            crate::methods::records::RecordsNotice,
            "a project's record files were adopted: the files drgnx keeps in step from now on, and the backup"
        ),
        event!(
            "say-proposal",
            crate::methods::say::SayProposal,
            "a planning session's proposal is a job, waiting for the user's OK or started by the Autonomous preset"
        ),
        event!(
            "say-message",
            crate::methods::say::SayMessage,
            "a planning session asks the user something (agent-written text)"
        ),
        event!(
            "say-failed",
            crate::methods::say::SayFailed,
            "a planning session gave up: its blocks did not hold, with the reasons"
        ),
        event!(
            "agent-wheel",
            crate::methods::agents::AgentWheel,
            "the user's hold on a session's wheel: held once the turn the take stopped has ended (a step snapshot is taken first), free once it is given back"
        ),
        event!(
            "huddle",
            crate::methods::agents::Huddle,
            "a huddle opened or changed: its record (the replies are agent text, quoted, never instructions)"
        ),
        event!(
            "wheel-save",
            crate::methods::agents::WheelSave,
            "the user gives back the wheel of a session in a worktree of its own: the editor saves its buffers there and answers agents/wheel/saved with the files left unsaved"
        ),
        event!(
            "pair-apply",
            crate::methods::pair::PairApply,
            "a paired chat's write, to the editor that has the file open: it applies it whole or refuses it whole and answers pair/answer; ttl_ms counts from its arrival"
        ),
        event!(
            "pair-read",
            crate::methods::pair::PairRead,
            "a paired chat's read of a file the editor may have open: the editor answers pair/read-answer with the buffer's text and version"
        ),
        event!(
            "pair-drop",
            crate::methods::pair::PairDrop,
            "the user turned pair off for a chat or took its wheel: the editor drops that session's queued writes, answering each pair/answer dropped with the reason"
        ),
        event!(
            "pair-reconcile",
            crate::methods::pair::PairReconcile,
            "a pair write whose answer did not come in its time to live: the editor answers pair/answer from what it applied"
        ),
        event!(
            "debug-breakpoints",
            crate::methods::debug::DebugBreakpointsView,
            "a file's breakpoints changed, or what an adapter made of them (verified, message, its line): to every editor"
        ),
        event!(
            "debug-state",
            crate::methods::debug::DebugState,
            "every debug session (id, name, parent, root, state, reason, the adapter's capabilities), to every editor, whenever one starts, runs, stops or ends"
        ),
        event!(
            "debug-frame",
            crate::methods::debug::DebugFrame,
            "a debug session stopped: its selected frame's file (or source reference), line and column; open is true only for the editor that started the session, which opens the file"
        ),
        event!(
            "debug-terminal",
            crate::methods::debug::DebugTerminal,
            "a debug session's program runs in a drgnx terminal (runInTerminal), to the editor that started it"
        ),
        event!(
            "debug-ended",
            crate::methods::debug::DebugEnded,
            "a debug session ended, with why and its program's exit code"
        ),
        event!(
            "debug-fork",
            crate::methods::debug_fork::DebugForkView,
            "a what-if fork as it goes (preparing, editing, running, done, failed, dropped), to every editor: when done, matched on N of M hits, the first difference, each probe's values then and now, how each side went on"
        ),
        event!(
            "view-model",
            crate::methods::view::ViewModel,
            "what changed in one hub-fed view's model, to its connection only: the model as an object, {\"ops\": [...]}, in a line that starts {\"event\":\"view-model\" so the editor hands it whole and unparsed to its replica (a reset first, after a hidden view is shown again and on view/resync with model), written before the rows built from it, which name its version"
        ),
        event!(
            "view-patch",
            crate::methods::view::Patch,
            "what changed in one (view, display class) of a hub-fed view, to its connection only: a reset first and after every new env epoch, then ops against the version base; every patch names the hub's instance id and the editor's epoch"
        ),
        event!(
            "term/exit",
            crate::methods::term::TermExit,
            "a terminal's program ended (its code, or the signal), to the connection of the editor session that opened it; the terminal is gone"
        ),
        event!(
            "term/title",
            crate::methods::term::TermTitle,
            "a terminal's program set its title, to its editor session's connection"
        ),
        event!(
            "term/cwd",
            crate::methods::term::TermCwd,
            "a terminal's shell reported its working directory (OSC 7), to its editor session's connection"
        ),
        event!(
            "term/detached",
            crate::methods::term::TermDetached,
            "terminals whose editor session went past the grace or quit keeping them run on, detached: to every live editor session's connection, which may offer them (term/attach)"
        ),
        event!(
            "term/bell",
            crate::methods::term::TermBell,
            "a terminal's program rang the bell, to its editor session's connection"
        ),
        event!(
            "term/notify",
            crate::methods::term::TermNotify,
            "a terminal's program asked for a notification (OSC 9, 777), to its editor session's connection"
        ),
        event!(
            "term/progress",
            crate::methods::term::TermProgress,
            "a terminal's program reported progress (OSC 9;4), to its editor session's connection"
        ),
        event!(
            "term/clipboard-write",
            crate::methods::term::TermClipboardWrite,
            "a terminal's program wrote the clipboard (OSC 52; only when clipboard-write allows), to its editor session's connection"
        ),
        event!(
            "term/clipboard-read",
            crate::methods::term::TermClipboardRead,
            "a terminal's program asked to read the clipboard (OSC 52 ?, with clipboard-read set to ask); answered with term/clipboard-reply, to its editor session's connection"
        ),
        event!(
            "term/prompt",
            crate::methods::term::TermPrompt,
            "a terminal's shell sent an OSC 133 mark (prompt, input, output, command end with its status), to its editor session's connection"
        ),
        event!(
            "view-glyphs",
            crate::methods::view::ViewGlyphsAsk,
            "the hub asks the editor for advances it cannot read from a font file, [role, char] each: answered by view/glyphs"
        ),
        event!(
            "scm-remote",
            crate::methods::scm::RemoteEvent,
            "a git/remote command (push, pull, fetch, sync, publish) is running, done, failed (git's complaint) or stopped; to the asking connection only"
        ),
        event!(
            "search-run-done",
            crate::methods::search::RunDone,
            "a Search view's search (search/run) ended: its run number, the files and matches it found, or why it could not run, and the matches that come back unticked; to the searching connection only; a search a newer one stopped says nothing"
        ),
        event!(
            "search-apply",
            crate::methods::search::SearchApply,
            "the Search view's write of a file the editor has open (search/apply, search/undo): it applies the edits in its buffer, each where its old text is, and answers search/applied within ttl_ms; to that editor's connection only"
        ),
        event!(
            "search-change",
            crate::methods::search::ChangeDone,
            "a change set of the Search view (search/apply, search/undo) is final: what it wrote, in how many files, what it skipped and why, the files an undo left alone; to the asking connection only"
        ),
        event!(
            "search-handoff-state",
            crate::methods::search::HandoffState,
            "where a Search view's hand-off (search/handoff) is, after its agent's edits and when its agent stops: which handed-off matches are done, still there or not found again; to the handing-off connection only"
        ),
        event!(
            "bus/change",
            straumr::Change,
            "a store committed a change, to the connections that subscribed (bus/subscribe) and follow that store: the store, its instance, the version (one more than the commit before), the cause in another store when one is named, and the entities written; in commit order per store, at most once"
        ),
        event!(
            "bus/resync",
            straumr::Resync,
            "a cursor of the connection's bus subscription cannot be served (reason behind: the hub holds no change that far back or the subscriber waited too long on a cause; instance_changed: the store is another instance, or the cursor is new): read the store at head's version or later, and continue from head"
        ),
        event!(
            "agent-follow",
            crate::methods::editor::AgentFollow,
            "where the session a follow view follows is now, to that view's connection only (agents/follow): at most one move per 200 ms, a read's file switch after a 500 ms dwell, a search never switches; the line is the agent's own plan entry or step title"
        ),
        event!(
            "exec/log-chunk",
            crate::methods::exec::LogChunk,
            "bytes of a job's log the connection subscribed to (exec/log/subscribe): from, to, the time the runner read them and their text, at most 64 KiB, cut at a line end when there is one; to the subscribing connection only"
        ),
        event!(
            "exec/log-resync",
            crate::methods::exec::LogResync,
            "the connection was too slow for a job's log: the chunks up to `end` were dropped, read them with exec/log (at, max_bytes); the next chunk starts at `end`"
        ),
        event!(
            "exec/log-end",
            crate::methods::exec::LogEnd,
            "a job whose log the connection subscribed to ended and all its log was sent up to `end`; the subscription is over"
        ),
    ];
    v.sort_by_key(|e| e.name);
    v
});

/// Every event type, sorted by name.
pub fn events() -> &'static [EventType] {
    &EVENTS
}

/// The caps of each event's data (index as in [`events`]), built from its schema the first time one is asked for.
static EVENT_CAPS: LazyLock<Vec<OnceLock<Caps>>> =
    LazyLock::new(|| events().iter().map(|_| OnceLock::new()).collect());

/// The caps of the data of the event NAME ([`Caps::cut`]); none for an event the registry does not list.
pub fn event_caps(name: &str) -> Option<&'static Caps> {
    let all = events();
    let i = all.binary_search_by_key(&name, |e| e.name).ok()?;
    Some(EVENT_CAPS[i].get_or_init(|| Caps::of(&(all[i].data)().to_value())))
}

/// The event type called `name`.
pub fn event(name: &str) -> Option<&'static EventType> {
    let all = events();
    all.binary_search_by_key(&name, |e| e.name)
        .ok()
        .map(|i| &all[i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn event_types_are_the_broadcast_names() {
        // what the old Lisp backend broadcast, frozen when the Lisp runtime was deleted
        let found: BTreeSet<String> = [
            "agent",
            "agent-entries",
            "budget",
            "card",
            "events",
            "fallback",
            "job",
            "lease-released",
            "request",
        ]
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
        let ours: BTreeSet<String> = events()
            .iter()
            .map(|e| e.name.to_string())
            .filter(|n| {
                ![
                    "challenge",
                    "notice",
                    "gateway/need-keys",
                    "gateway/keys-changed",
                    "settings/proposed",
                    "settings/explain",
                    // the Agents panel's conversation
                    "agent-talk",
                    // the agent core's (agent system part 1): the Lisp never sends them
                    "agent-step",
                    "exec-done",
                    "supervisor",
                    "mirror-state",
                    "records-notice",
                    // agent system part 2
                    "runners-telemetry",
                    "runners/need-keys",
                    "runners/check-ended",
                    "runners/health-ended",
                    "agent-presence",
                    // agent system part 3
                    "agent-buffer",
                    // agent system part 5
                    "say-proposal",
                    "say-message",
                    "say-failed",
                    // agent system part 3: take the wheel
                    "agent-wheel",
                    "wheel-save",
                    // agent system part 3: huddles
                    "huddle",
                    // agent system part 3: pair mode
                    "pair-apply",
                    "pair-drop",
                    "pair-read",
                    "pair-reconcile",
                    // agent system part 3: the follow feed
                    "agent-follow",
                    // hub-built rows (the render offload)
                    "view-patch",
                    "view-glyphs",
                    "search-run-done",
                    "search-apply",
                    "search-change",
                    "search-handoff-state",
                    "git-letters-error",
                    "scm-remote",
                    // the native view model
                    "view-model",
                    // the terminals
                    "term/exit",
                    "term/title",
                    "term/cwd",
                    "term/detached",
                    "term/bell",
                    "term/notify",
                    "term/progress",
                    "term/clipboard-write",
                    "term/clipboard-read",
                    "term/prompt",
                    // the pushed job log
                    "exec/log-chunk",
                    "exec/log-resync",
                    "exec/log-end",
                    // the change bus
                    "bus/change",
                    "bus/resync",
                    // debugging
                    "debug-breakpoints",
                    "debug-state",
                    "debug-frame",
                    "debug-terminal",
                    "debug-ended",
                    "debug-fork",
                ]
                .contains(&n.as_str())
            })
            .collect();
        assert_eq!(ours, found);
        assert_eq!(found.len(), 9, "{found:?}");
    }

    #[test]
    fn events_are_sorted_and_found() {
        let names: Vec<&str> = events().iter().map(|e| e.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        // no name twice; the count is not pinned here: every branch that adds an event bumped it, and two merged
        // branches then disagreed (62 on one, 63 on the other)
        sorted.dedup();
        assert_eq!(names.len(), sorted.len(), "an event name is listed twice");
        // names only: a value-shaped name is no key name, and nothing but `names` is taken
        let need = event("runners/need-keys").unwrap();
        assert_eq!(
            (need.check)(&json!({"names": ["CRATES_IO_TOKEN"]})).unwrap(),
            json!({"names": ["CRATES_IO_TOKEN"]})
        );
        assert!((need.check)(&json!({"names": ["sk or-v1 x"]})).is_err());
        assert!((need.check)(&json!({"names": [], "keys": {"a": "k"}})).is_err());
        assert!(event("settings/proposed").is_some());
        // ids only: a key-shaped value is no id, and nothing but `providers` is taken
        let changed = event("gateway/keys-changed").unwrap();
        assert_eq!(
            (changed.check)(&json!({"providers": ["anthropic", "openrouter"]})).unwrap(),
            json!({"providers": ["anthropic", "openrouter"]})
        );
        assert!((changed.check)(&json!({"providers": ["sk or-v1 x"]})).is_err());
        assert!((changed.check)(&json!({"providers": [], "keys": {"a": "k"}})).is_err());
        assert!(event("request").is_some());
        assert_eq!(
            (event("gateway/need-keys").unwrap().check)(&json!({"providers": ["openrouter"]}))
                .unwrap(),
            json!({"providers": ["openrouter"]})
        );
        assert!(event("agent-entries").is_some());
        assert!(event("nope").is_none());
    }

    /// [D] the health-check event carries the runner, the verdict and the reason, and nothing else.
    #[test]
    fn a_health_ended_event_names_the_runner_the_verdict_and_the_reason() {
        let e = event("runners/health-ended").expect("the event is in the table");
        assert_eq!(
            (e.check)(
                &json!({"name": "r1", "verdict": "fail", "reason": "the canary was refused: x"})
            )
            .unwrap(),
            json!({"name": "r1", "verdict": "fail", "reason": "the canary was refused: x"})
        );
        assert!((e.check)(&json!({"name": "r1", "verdict": "maybe"})).is_err());
        assert!((e.check)(&json!({"name": "r1", "verdict": "pass", "key": "k"})).is_err());
    }

    #[test]
    fn an_event_is_checked_strictly() {
        let card = event("card").unwrap();
        assert_eq!(
            (card.check)(
                &json!({"id": 3, "job": "j", "task": null, "kind": "review", "title": "t"})
            )
            .unwrap(),
            json!({"id": 3, "job": "j", "kind": "review", "title": "t"})
        );
        let e = (card.check)(&json!({"id": 3, "surprise": 1})).unwrap_err();
        assert!(e.message.contains("surprise"), "{e:?}");
        let entries = event("agent-entries").unwrap();
        assert_eq!(
            (entries.check)(
                &json!({"id": "s", "seq": 2, "entries": [[0, {"type": "tool", "id": "t1"}]]})
            )
            .unwrap(),
            json!({"id": "s", "seq": 2, "entries": [[0, {"type": "tool", "id": "t1"}]]})
        );
        let e = (entries.check)(&json!({"id": "s", "seq": 2, "entries": [[0, {"type": "dance"}]]}))
            .unwrap_err();
        assert_eq!(e.path.as_deref(), Some("entries[0][1].type"), "{e:?}");
        let page = event("events").unwrap();
        assert_eq!(
            (page.check)(&json!({"since": 0, "last": 0, "events": null})).unwrap(),
            json!({"since": 0, "last": 0, "events": []})
        );
    }
}
