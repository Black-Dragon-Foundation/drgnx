//! The one owner of "which tool, which op, which tier, who may write" for the tools the hub serves (the coordination
//! server): one row per op ([`TOOL_TABLE`]). The tiers ([`super::tools_for_tier`]), the hub-only list
//! ([`hub_only_tools`]) and the guard's role check ([`super::guard`]) are read from it, and
//! `docs/guide/outside-agents.md` has its table. The bridge's own tools ([`super::BRIDGE_TOOLS`]) are another list.
//!
//! A row has the name of the body that runs it (`name`, the key of the guard and the pools) and the place an agent
//! sees it: a served tool (`work`, `memory`, `queue`, …) and one of its ops. A hub-only tool is served by its own
//! name and has no op.
//!
//! The role changes what a call may do, never which tools are listed: the list depends on the tier only.

use super::ToolTier;
use mimir::Code;

/// Who may call a tool with an effect. A read is open to every caller that has the tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writes {
    /// A read: no role rule.
    None,
    /// Every caller, an unbound outside agent too (a report, a question, a message: no record of the project changes).
    Any,
    /// A hub session, or an outside agent the user bound in any role.
    Bound,
    /// A hub session or a bound outside agent whose role is not `chat`: a chat changes no record of the project.
    BoundNotChat,
    /// The manager only.
    Manager,
}

impl Writes {
    /// The rule's words in the guide's table.
    pub fn word(self) -> &'static str {
        match self {
            Writes::None => "-",
            Writes::Any => "any",
            Writes::Bound => "bound",
            Writes::BoundNotChat => "bound, not chat",
            Writes::Manager => "manager",
        }
    }
}

/// What a client may do with an old result of a tool when its context is full: a read of the code is cheap to ask again
/// (`Disposable`), an answer of a record tool is the state of the work (`Keep`). It is a constant of the tool, no state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultMark {
    /// The client may clear or mask the result: the same call gives it again.
    Disposable,
    /// The result stays in the context.
    Keep,
}

impl ResultMark {
    /// The mark's word in a result's `_meta` ([`RESULT_META`]).
    pub fn word(self) -> &'static str {
        match self {
            ResultMark::Disposable => "disposable",
            ResultMark::Keep => "keep",
        }
    }
}

/// The key of a result's `_meta` that holds the mark's word.
pub const RESULT_META: &str = "drgnx/result";

/// The tools whose results are [`ResultMark::Disposable`]; every other served tool is [`ResultMark::Keep`] (`tx` keeps its
/// result when it comes).
const DISPOSABLE_TOOLS: [&str; 3] = ["code", "change", "tools"];

/// The mark of the served tool TOOL: the one owner of the rule, so every op of a tool agrees.
pub fn result_mark(tool: &str) -> ResultMark {
    if DISPOSABLE_TOOLS.contains(&tool) {
        ResultMark::Disposable
    } else {
        ResultMark::Keep
    }
}

/// One op of a served tool, or one hub-only tool.
#[derive(Clone, Copy, Debug)]
pub struct ToolRow {
    /// The name of the body that runs the op (the guard's and the pools' key).
    pub name: &'static str,
    /// The tool an agent calls (`work`, `memory`, …); a hub-only tool's own name.
    pub tool: &'static str,
    /// The op an agent names in that tool; empty for a hub-only tool.
    pub op: &'static str,
    /// The lowest outside tier that serves it; `None`: hub sessions only (the reason is `why`).
    pub tier: Option<ToolTier>,
    /// Who may call it with an effect.
    pub writes: Writes,
    /// One line: why this tier and this rule.
    pub why: &'static str,
    /// For a body that does several things: the one this op asks for (the body's own `op` argument). Empty for the others.
    pub verb: &'static str,
    /// With a verb: the arguments the op takes, the required ones marked with `*`.
    pub args: &'static [&'static str],
    /// The error codes the op can give.
    pub codes: &'static [Code],
}

/// The codes of an op that writes nothing: it changes no record, so it meets no conflict.
pub const READ_CODES: &[Code] = &[
    Code::InvalidArguments,
    Code::NotFound,
    Code::NeedsUser,
    Code::Retry,
    Code::Refused,
    Code::Failed,
];

/// The codes of an op that writes.
pub const WRITE_CODES: &[Code] = &Code::ALL;

impl ToolRow {
    /// The mark of the row's results (the tool's: [`result_mark`]).
    pub fn result(&self) -> ResultMark {
        result_mark(self.tool)
    }

    /// How an agent names the row: `work op=plan_write`; a hub-only tool: its own name.
    pub fn served_as(&self) -> String {
        if self.op.is_empty() {
            self.tool.to_owned()
        } else {
            format!("{} op={}", self.tool, self.op)
        }
    }
}

/// A row of the op OP of the served tool TOOL, run by the body NAME.
const fn op(
    name: &'static str,
    tool: &'static str,
    op: &'static str,
    tier: Option<ToolTier>,
    writes: Writes,
    why: &'static str,
) -> ToolRow {
    ToolRow {
        name,
        tool,
        op,
        tier,
        writes,
        why,
        verb: "",
        args: &[],
        codes: if matches!(writes, Writes::None) {
            READ_CODES
        } else {
            WRITE_CODES
        },
    }
}

/// A core row of `work` for the verb VERB of the body NAME, which takes ARGS; a read.
const fn read_verb(
    name: &'static str,
    op_name: &'static str,
    verb: &'static str,
    args: &'static [&'static str],
    why: &'static str,
) -> ToolRow {
    ToolRow {
        verb,
        args,
        ..op(name, "work", op_name, CORE, Writes::None, why)
    }
}

/// [`read_verb`] for a verb that writes: a task change, which a chat does not make.
const fn write_verb(
    name: &'static str,
    op_name: &'static str,
    verb: &'static str,
    args: &'static [&'static str],
    why: &'static str,
) -> ToolRow {
    ToolRow {
        verb,
        args,
        ..op(name, "work", op_name, CORE, Writes::BoundNotChat, why)
    }
}

/// A row of a hub-only tool, served by its own name.
const fn hub(name: &'static str, writes: Writes, why: &'static str) -> ToolRow {
    op(name, name, "", HUB, writes, why)
}

/// A row of one of the manager's nine tools: no tier (a manager session has them; so has a bridge bound as a manager
/// while the setting `agents.outside-manager` is on, whatever its tier), and the manager's alone to call with an effect.
const fn manager_tool(name: &'static str, why: &'static str) -> ToolRow {
    op(name, name, "", HUB, Writes::Manager, why)
}

/// A row of the op OP of `code`: a read of the project's index, in every tier. The body is the tool `code` itself.
const fn code_op(op_name: &'static str, why: &'static str) -> ToolRow {
    op("code", "code", op_name, CORE, Writes::None, why)
}

const CORE: Option<ToolTier> = Some(ToolTier::Core);
const PROCESS: Option<ToolTier> = Some(ToolTier::Process);
const FULL: Option<ToolTier> = Some(ToolTier::Full);
const HUB: Option<ToolTier> = None;

/// The bodies of the loop's records. With the setting `work.loop-records-need-manager` on, their rule is
/// [`Writes::Manager`]; off, the row's own (`BoundNotChat`). The guard asks the hub for the setting at each call.
pub const LOOP_RECORDS: [&str; 2] = ["dispatch", "ruling_add"];

/// Every op the hub serves, one row each, and every hub-only tool.
pub const TOOL_TABLE: &[ToolRow] = &[
    // code: the questions about the project's code (one tool, `code`, is the body of every op)
    code_op("search", "ranked answers from the index"),
    code_op("files", "file names ranked for words"),
    code_op("symbols", "where a name is defined"),
    code_op("outline", "a file's definitions"),
    code_op(
        "read",
        "a range of a file, with its handle; what the session was sent before is not sent again",
    ),
    code_op("map", "the project's map"),
    code_op("usages", "where a name is used"),
    code_op("commits", "the project's history"),
    code_op("commit", "one commit"),
    code_op("index", "the indexes and their state"),
    code_op("status", "one index's state and what lags"),
    code_op("why", "why a file is or is not indexed"),
    code_op("at", "the definition around a line"),
    code_op("bases", "the bases of the branch scope"),
    code_op("searches", "the recent and saved searches"),
    code_op("type", "the type of a name"),
    // change and tx: the caller's overlay of its worktree (the body of every op is the tool itself)
    op(
        "change",
        "change",
        "edit",
        CORE,
        Writes::BoundNotChat,
        "changes by handle go into the caller's overlay, never to the disk; a chat changes no file",
    ),
    op(
        "change",
        "change",
        "patch",
        CORE,
        Writes::BoundNotChat,
        "a patch becomes changes by handle in the overlay; a chat changes no file",
    ),
    op(
        "change",
        "change",
        "replace",
        CORE,
        Writes::BoundNotChat,
        "replaces in the named places in the caller's overlay; a chat changes no file",
    ),
    op(
        "change",
        "change",
        "rename",
        CORE,
        Writes::BoundNotChat,
        "renames a definition and its proven uses in the caller's overlay; a chat changes no file",
    ),
    op(
        "change",
        "change",
        "imports",
        CORE,
        Writes::BoundNotChat,
        "adds, removes and prunes imports in the caller's overlay; a chat changes no file",
    ),
    op(
        "change",
        "change",
        "signature",
        CORE,
        Writes::BoundNotChat,
        "changes a function's parameters and its proven calls in the caller's overlay; a chat changes no file",
    ),
    op(
        "change",
        "change",
        "move",
        CORE,
        Writes::BoundNotChat,
        "moves an item and its proven uses to another file in the caller's overlay; a chat changes no file",
    ),
    op(
        "tx",
        "tx",
        "check",
        CORE,
        Writes::None,
        "the parse errors and other problems, and the token; no compiler; the overlay is not changed",
    ),
    op(
        "tx",
        "tx",
        "commit",
        CORE,
        Writes::BoundNotChat,
        "writes the overlay's files to the disk when the token is the one check gave",
    ),
    op(
        "tx",
        "tx",
        "discard",
        CORE,
        Writes::BoundNotChat,
        "ends the caller's overlay and drops its texts",
    ),
    op(
        "tx",
        "tx",
        "rebase",
        CORE,
        Writes::BoundNotChat,
        "applies the overlay again on the disk's text now",
    ),
    op(
        "tx",
        "tx",
        "status",
        CORE,
        Writes::None,
        "the overlay's state and files",
    ),
    // core: reads, reports, asks, messages, the task tools and the memory reads
    op(
        "hello",
        "work",
        "hello",
        CORE,
        Writes::None,
        "registers the caller and reads its brief",
    ),
    op(
        "list_agents",
        "work",
        "agents",
        CORE,
        Writes::None,
        "every agent sees who works",
    ),
    op(
        "read_inbox",
        "work",
        "inbox",
        CORE,
        Writes::None,
        "the caller's own messages",
    ),
    op(
        "ack",
        "work",
        "ack",
        CORE,
        Writes::None,
        "marks the caller's own inbox only",
    ),
    op(
        "read_decisions",
        "work",
        "decisions",
        CORE,
        Writes::None,
        "the decisions that touch the work",
    ),
    op(
        "task_status",
        "work",
        "task_status",
        CORE,
        Writes::None,
        "a task's state",
    ),
    op(
        "work_status",
        "work",
        "status",
        CORE,
        Writes::None,
        "the plans and their progress",
    ),
    read_verb(
        "task_read",
        "task_get",
        "get",
        &["id*", "include", "detail", "links"],
        "the tracker's tasks",
    ),
    read_verb(
        "task_read",
        "task_find",
        "find",
        &[
            "kind", "query", "status", "assignee", "labels", "type", "cursor", "detail", "links",
        ],
        "the tracker's tasks",
    ),
    read_verb(
        "task_read",
        "task_ready",
        "ready",
        &["labels", "limit", "cursor", "detail", "links"],
        "the tracker's tasks",
    ),
    read_verb(
        "task_read",
        "task_mine",
        "mine",
        &["cursor", "detail", "links"],
        "the tracker's tasks",
    ),
    read_verb(
        "graph_read",
        "graph_neighbors",
        "neighbors",
        &["id*", "kinds", "direction", "depth", "as_of", "links"],
        "the work graph",
    ),
    read_verb(
        "graph_read",
        "graph_path",
        "path",
        &["start*", "end*", "kinds", "max_depth", "as_of", "links"],
        "the work graph",
    ),
    read_verb(
        "graph_read",
        "graph_history",
        "history",
        &["id*", "since", "links"],
        "the work graph",
    ),
    read_verb(
        "graph_read",
        "graph_who_touched",
        "who_touched",
        &["path*", "since", "links"],
        "the work graph",
    ),
    read_verb(
        "graph_read",
        "graph_overlap",
        "overlap",
        &["start*", "end*", "path", "links"],
        "the work graph",
    ),
    op(
        "my_grants",
        "work",
        "grants",
        CORE,
        Writes::None,
        "the caller's own grants",
    ),
    op(
        "settings_get",
        "work",
        "setting",
        CORE,
        Writes::None,
        "the settings in force",
    ),
    op(
        "report_edit",
        "work",
        "report_edit",
        CORE,
        Writes::Any,
        "a claim about the caller's own work; the rate guard limits it",
    ),
    op(
        "report_test",
        "work",
        "report_test",
        CORE,
        Writes::Any,
        "a claim about the caller's own run; the rate guard limits it",
    ),
    op(
        "ask_user",
        "work",
        "ask",
        CORE,
        Writes::Any,
        "asking changes no record",
    ),
    op(
        "send_message",
        "work",
        "send",
        CORE,
        Writes::Any,
        "telling changes no record",
    ),
    op(
        "escalate",
        "work",
        "escalate",
        CORE,
        Writes::Any,
        "telling changes no record",
    ),
    op(
        "note_add",
        "work",
        "note",
        CORE,
        Writes::Any,
        "a note is the caller's own words",
    ),
    op(
        "access_request",
        "work",
        "access",
        CORE,
        Writes::Any,
        "asks the user for a grant: a card, never a change",
    ),
    op(
        "settings_change",
        "work",
        "setting_change",
        CORE,
        Writes::Bound,
        "always a card; the deny-list is refused outright",
    ),
    op(
        "ui_call",
        "work",
        "ui_call",
        CORE,
        Writes::Bound,
        "read and run the editor's UI",
    ),
    write_verb(
        "task_write",
        "task_create",
        "create",
        &[
            "title*",
            "body",
            "priority",
            "labels",
            "acceptance",
            "parent",
            "type",
            "req",
            "links",
        ],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_update",
        "update",
        &[
            "id*",
            "ver*",
            "title",
            "body",
            "priority",
            "acceptance",
            "status",
            "type",
            "req",
            "links",
        ],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_claim",
        "claim",
        &["id*", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_heartbeat",
        "heartbeat",
        &["id*", "lease*", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_release",
        "release",
        &["id*", "lease*", "note", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_handoff",
        "handoff",
        &["id*", "lease*", "to", "note", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_reassign",
        "reassign",
        &["id*", "ver*", "to", "note", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_split",
        "split",
        &["id*", "ver*", "parts*", "mode", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_complete",
        "complete",
        &["id*", "lease*", "note", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_link",
        "link",
        &["src*", "kind*", "dst*", "wait", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_unlink",
        "unlink",
        &["src*", "kind*", "dst*", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_label",
        "label",
        &["id*", "add", "remove", "req", "links"],
        "a task change is graph.change",
    ),
    write_verb(
        "task_write",
        "task_move",
        "move",
        &["ids*", "parent", "req", "links"],
        "a task change is graph.change",
    ),
    op(
        "claim_task",
        "work",
        "job_claim",
        CORE,
        Writes::BoundNotChat,
        "graph.change, and the claim overlap check",
    ),
    op(
        "update_task",
        "work",
        "job_update",
        CORE,
        Writes::BoundNotChat,
        "graph.change",
    ),
    op(
        "complete_task",
        "work",
        "job_complete",
        CORE,
        Writes::BoundNotChat,
        "task.done is an ask at most: a card",
    ),
    op(
        "record_decision",
        "work",
        "decide",
        CORE,
        Writes::BoundNotChat,
        "a proposal; only a manager records the user's words",
    ),
    // process: plans, records, the queue, lanes, the memory, the loop, streams
    op(
        "memory_recall",
        "memory",
        "recall",
        PROCESS,
        Writes::None,
        "recall in layers",
    ),
    op(
        "memory_read",
        "memory",
        "read",
        PROCESS,
        Writes::None,
        "recall",
    ),
    op(
        "research_recall",
        "memory",
        "research",
        PROCESS,
        Writes::None,
        "recall in layers",
    ),
    op(
        "why",
        "memory",
        "why",
        PROCESS,
        Writes::None,
        "why a record is what it is",
    ),
    op(
        "plan_read",
        "work",
        "plan",
        PROCESS,
        Writes::None,
        "the plans of the caller's project",
    ),
    op(
        "plan_write",
        "work",
        "plan_write",
        PROCESS,
        Writes::BoundNotChat,
        "graph.change; another's plan is an ask",
    ),
    op(
        "records_read",
        "work",
        "records",
        PROCESS,
        Writes::None,
        "the records of the caller's project",
    ),
    op(
        "records_write",
        "work",
        "records_write",
        PROCESS,
        Writes::BoundNotChat,
        "graph.change; another's record is an ask",
    ),
    op(
        "queue_read",
        "queue",
        "read",
        PROCESS,
        Writes::None,
        "the merge queue is shared work state",
    ),
    op(
        "queue_write",
        "queue",
        "write",
        PROCESS,
        Writes::Manager,
        "the queue's order is the manager's",
    ),
    op(
        "lane_read",
        "lane",
        "read",
        PROCESS,
        Writes::None,
        "resume briefs",
    ),
    op(
        "lane_write",
        "lane",
        "write",
        PROCESS,
        Writes::BoundNotChat,
        "a lane is the caller's own branch state",
    ),
    op(
        "flake_read",
        "lane",
        "flake",
        PROCESS,
        Writes::None,
        "the flake register",
    ),
    op(
        "memory_write",
        "memory",
        "write",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    op(
        "memory_forget",
        "memory",
        "forget",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    op(
        "recap_write",
        "memory",
        "recap",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    op(
        "dead_end_add",
        "memory",
        "dead_end",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    op(
        "entity_write",
        "memory",
        "entity",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    op(
        "source_add",
        "memory",
        "source",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's research",
    ),
    op(
        "research_write",
        "memory",
        "research_write",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's research",
    ),
    op(
        "finding_add",
        "memory",
        "research_finding",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's research",
    ),
    op(
        "work_next",
        "work",
        "next",
        PROCESS,
        Writes::None,
        "the next step of the loop",
    ),
    op(
        "dispatch",
        "work",
        "dispatch",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records; a stage moves only through its owner",
    ),
    op(
        "impl_report",
        "work",
        "impl_report",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    op(
        "review_finding_add",
        "work",
        "review_finding",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    op(
        "review_done",
        "work",
        "review_done",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    op(
        "ruling_add",
        "work",
        "ruling",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    // full: the debugger and the record conflicts (large schemas). A debugger call changes no record of the project:
    // the matrix's `debug.*` cells decide for every role, a chat too (the partner agent of the user's own debug
    // session, graphical debugging spec D4)
    op(
        "debug_read",
        "debug",
        "read",
        FULL,
        Writes::None,
        "listed only where there is something to debug",
    ),
    op(
        "debug_probe",
        "debug",
        "probe",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    op(
        "debug_fork",
        "debug",
        "fork",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    op(
        "debug_live",
        "debug",
        "live",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    op(
        "debug_hypothesis",
        "debug",
        "hypothesis",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    op(
        "debug_fix",
        "debug",
        "fix",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    op(
        "debug_start",
        "debug",
        "start",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    op(
        "record_conflict_read",
        "conflict",
        "read",
        FULL,
        Writes::None,
        "a conflicted record's two texts",
    ),
    op(
        "record_conflict_resolve",
        "conflict",
        "resolve",
        FULL,
        Writes::BoundNotChat,
        "graph.change on another's record is an ask",
    ),
    // hub sessions only
    hub(
        "job_start",
        Writes::Any,
        "a job ends the session's turn and wakes it with the result",
    ),
    hub("job_result", Writes::Any, "a job of a hub session"),
    hub("job_log", Writes::Any, "a job of a hub session"),
    hub("job_stop", Writes::Any, "a job of a hub session"),
    hub("report_submit", Writes::Any, "it ends a job's task"),
    hub(
        "procedure_get",
        Writes::None,
        "the rule pack frozen with a job",
    ),
    hub(
        "extensions_suggest",
        Writes::Any,
        "its card ends with the suggesting session",
    ),
    hub(
        "huddle_reply",
        Writes::Any,
        "the hub opens huddles between sessions it runs",
    ),
    hub(
        "comment_reply",
        Writes::Any,
        "the hub steers a comment to the session that wrote the record",
    ),
    manager_tool(
        "agent_start",
        "a bound manager owns hub-run workers (setting agents.outside-manager)",
    ),
    manager_tool(
        "agent_message",
        "a bound manager owns hub-run workers (setting agents.outside-manager)",
    ),
    manager_tool(
        "agent_pause",
        "a bound manager owns hub-run workers (setting agents.outside-manager)",
    ),
    manager_tool(
        "agent_stop",
        "a bound manager owns hub-run workers (setting agents.outside-manager)",
    ),
    manager_tool(
        "agent_move",
        "a bound manager owns hub-run workers (setting agents.outside-manager)",
    ),
    manager_tool(
        "report_read",
        "a bound manager reads its workers' reports (setting agents.outside-manager)",
    ),
    manager_tool(
        "transcript_slice",
        "a bound manager reads its workers' transcripts (setting agents.outside-manager)",
    ),
    manager_tool(
        "trial_merge",
        "merges go to the manager's own branch (setting agents.outside-manager)",
    ),
    manager_tool(
        "merge",
        "merges go to the manager's own branch (setting agents.outside-manager)",
    ),
    hub(
        "read_file",
        Writes::None,
        "a pair chat reads through its session's editor port",
    ),
    hub(
        "edit_file",
        Writes::Any,
        "a pair chat writes through its session's editor port",
    ),
    hub(
        "write_file",
        Writes::Any,
        "a pair chat writes through its session's editor port",
    ),
];

/// The row of the body NAME.
pub fn row_of(name: &str) -> Option<&'static ToolRow> {
    TOOL_TABLE.iter().find(|r| r.name == name)
}

/// The row of the op OP of the served tool TOOL.
pub fn op_row(tool: &str, op: &str) -> Option<&'static ToolRow> {
    TOOL_TABLE
        .iter()
        .find(|r| r.tool == tool && !r.op.is_empty() && r.op == op)
}

/// The names the hub served as tools before its tools had ops: the bodies of the ops (the ones with an `_`; a body that
/// is its own tool keeps its name) and the retired search, stream and hub-status tools. A text that tells an agent
/// what to call says `tool op=NAME` and never one of these.
pub fn retired_names() -> std::collections::BTreeSet<String> {
    let mut names: std::collections::BTreeSet<String> = TOOL_TABLE
        .iter()
        .filter(|r| !r.op.is_empty() && r.name != r.tool && r.name.contains('_'))
        .map(|r| r.name.to_owned())
        .collect();
    for n in [
        "find_usages",
        "repo_map",
        "symbol_at",
        "index_list",
        "index_status",
        "scope_bases",
        "stream_read",
        "stream_edit",
        "stream_write",
        "hub_status",
        "hub_stacks",
    ] {
        names.insert(n.to_owned());
    }
    names
}

/// How an agent names the body NAME: `work op=plan_write`; a hub-only tool: its own name; no row: NAME.
pub fn served_as(name: &str) -> String {
    row_of(name).map_or_else(|| name.to_owned(), ToolRow::served_as)
}

/// Whether tier A is at most tier B.
pub(crate) fn at_most(a: ToolTier, b: ToolTier) -> bool {
    let rank = |t: ToolTier| match t {
        ToolTier::Core => 0,
        ToolTier::Process => 1,
        ToolTier::Full => 2,
    };
    rank(a) <= rank(b)
}

/// The words of a tier, as the guide's table and a refusal say them.
pub fn tier_word(tier: Option<ToolTier>) -> &'static str {
    match tier {
        Some(ToolTier::Core) => "core",
        Some(ToolTier::Process) => "process",
        Some(ToolTier::Full) => "full",
        None => "hub",
    }
}

/// Why a bridge of TIER may not call the op OP of TOOL, or the row it may call. An op the tier lacks is refused with
/// the op's name and its tier (`plan_write is in the process tier`); an op that is none is refused with the ops there are.
pub fn op_at(tier: ToolTier, tool: &str, op: &str) -> villa::Result<&'static ToolRow> {
    match op_row(tool, op) {
        Some(r) if r.tier.is_some_and(|t| at_most(t, tier)) => Ok(r),
        Some(r) => Err(villa::Error::refused(format!(
            "{op} is in the {} tier; this bridge serves the {} tier (`drgnx outside bind`, `mcp-bridge --tier`)",
            tier_word(r.tier),
            tier_word(Some(tier)),
        ))),
        None => Err(villa::Error::invalid(format!(
            "{tool} has no op {op}; its ops are {}",
            ops_at(tier, tool).join(", ")
        ))),
    }
}

/// The bodies of the rows whose tier is at most TIER, in table order.
pub fn names_at(tier: ToolTier) -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tier.is_some_and(|t| at_most(t, tier)))
        .map(|r| r.name)
        .fold(Vec::new(), once)
}

/// The bodies of the rows of exactly TIER, in table order.
pub fn names_of(tier: ToolTier) -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tier == Some(tier))
        .map(|r| r.name)
        .fold(Vec::new(), once)
}

/// NAME added to NAMES unless it is there (a body that serves many ops has many rows).
fn once(mut names: Vec<&'static str>, name: &'static str) -> Vec<&'static str> {
    if !names.contains(&name) {
        names.push(name);
    }
    names
}

/// The rows without a tier: the tools of hub sessions only (the role's own among them).
pub fn tierless() -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tier.is_none())
        .map(|r| r.name)
        .collect()
}

/// The ops of the served tool TOOL that a bridge of TIER has, in table order.
pub fn ops_at(tier: ToolTier, tool: &str) -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tool == tool && !r.op.is_empty())
        .filter(|r| r.tier.is_some_and(|t| at_most(t, tier)))
        .map(|r| r.op)
        .collect()
}

/// The served tools that have an op at TIER, in table order, each once.
pub fn tools_at(tier: ToolTier) -> Vec<&'static str> {
    let mut seen: Vec<&'static str> = Vec::new();
    for r in TOOL_TABLE.iter().filter(|r| !r.op.is_empty()) {
        if r.tier.is_some_and(|t| at_most(t, tier)) && !seen.contains(&r.tool) {
            seen.push(r.tool);
        }
    }
    seen
}

#[cfg(test)]
mod tests;
