//! The one owner of "which tool, which tier, who may write" for the tools the hub serves (the coordination server): one
//! row per tool ([`TOOL_TABLE`]). The tiers ([`super::tools_for_tier`]), the hub-only list ([`hub_only_tools`]) and the
//! guard's role check ([`super::guard`]) are read from it, and `docs/guide/outside-agents.md` has its table. The
//! bridge's own tools ([`super::BRIDGE_TOOLS`]) and the search server's tools are other servers with their own lists.
//!
//! The role changes what a call may do, never which tools are listed: the list depends on the tier only.

use super::ToolTier;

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

/// One tool of the coordination server.
#[derive(Clone, Copy, Debug)]
pub struct ToolRow {
    pub name: &'static str,
    /// The lowest outside tier that serves it; `None`: hub sessions only (the reason is `why`).
    pub tier: Option<ToolTier>,
    /// Who may call it with an effect.
    pub writes: Writes,
    /// One line: why this tier and this rule.
    pub why: &'static str,
}

const fn row(
    name: &'static str,
    tier: Option<ToolTier>,
    writes: Writes,
    why: &'static str,
) -> ToolRow {
    ToolRow {
        name,
        tier,
        writes,
        why,
    }
}

const CORE: Option<ToolTier> = Some(ToolTier::Core);
const PROCESS: Option<ToolTier> = Some(ToolTier::Process);
const FULL: Option<ToolTier> = Some(ToolTier::Full);
const HUB: Option<ToolTier> = None;

/// Every tool the hub serves, one row each.
pub const TOOL_TABLE: &[ToolRow] = &[
    // core: reads, reports, asks, messages and the task tools
    row(
        "hello",
        CORE,
        Writes::None,
        "registers the caller and reads its brief",
    ),
    row(
        "list_agents",
        CORE,
        Writes::None,
        "every agent sees who works",
    ),
    row(
        "read_inbox",
        CORE,
        Writes::None,
        "the caller's own messages",
    ),
    row(
        "ack",
        CORE,
        Writes::None,
        "marks the caller's own inbox only",
    ),
    row(
        "read_decisions",
        CORE,
        Writes::None,
        "the decisions that touch the work",
    ),
    row("task_status", CORE, Writes::None, "a task's state"),
    row(
        "work_status",
        CORE,
        Writes::None,
        "the plans and their progress",
    ),
    row("task_read", CORE, Writes::None, "the tracker's tasks"),
    row("graph_read", CORE, Writes::None, "the work graph"),
    row("my_grants", CORE, Writes::None, "the caller's own grants"),
    row("settings_get", CORE, Writes::None, "the settings in force"),
    row(
        "report_edit",
        CORE,
        Writes::Any,
        "a claim about the caller's own work; the rate guard limits it",
    ),
    row(
        "report_test",
        CORE,
        Writes::Any,
        "a claim about the caller's own run; the rate guard limits it",
    ),
    row("ask_user", CORE, Writes::Any, "asking changes no record"),
    row(
        "send_message",
        CORE,
        Writes::Any,
        "telling changes no record",
    ),
    row("escalate", CORE, Writes::Any, "telling changes no record"),
    row(
        "note_add",
        CORE,
        Writes::Any,
        "a note is the caller's own words",
    ),
    row(
        "access_request",
        CORE,
        Writes::Any,
        "asks the user for a grant: a card, never a change",
    ),
    row(
        "settings_change",
        CORE,
        Writes::Bound,
        "always a card; the deny-list is refused outright",
    ),
    row(
        "task_write",
        CORE,
        Writes::BoundNotChat,
        "a task change is graph.change",
    ),
    row(
        "claim_task",
        CORE,
        Writes::BoundNotChat,
        "graph.change, and the claim overlap check",
    ),
    row("update_task", CORE, Writes::BoundNotChat, "graph.change"),
    row(
        "complete_task",
        CORE,
        Writes::BoundNotChat,
        "task.done is an ask at most: a card",
    ),
    row(
        "record_decision",
        CORE,
        Writes::BoundNotChat,
        "a proposal; only a manager records the user's words",
    ),
    // process: plans, records, the queue, lanes, memory, the loop, streams
    row(
        "plan_read",
        PROCESS,
        Writes::None,
        "the plans of the caller's project",
    ),
    row(
        "plan_write",
        PROCESS,
        Writes::BoundNotChat,
        "graph.change; another's plan is an ask",
    ),
    row(
        "records_read",
        PROCESS,
        Writes::None,
        "the records of the caller's project",
    ),
    row(
        "records_write",
        PROCESS,
        Writes::BoundNotChat,
        "graph.change; another's record is an ask",
    ),
    row(
        "queue_read",
        PROCESS,
        Writes::None,
        "the merge queue is shared work state",
    ),
    row(
        "queue_write",
        PROCESS,
        Writes::Manager,
        "the queue's order is the manager's",
    ),
    row("lane_read", PROCESS, Writes::None, "resume briefs"),
    row(
        "lane_write",
        PROCESS,
        Writes::BoundNotChat,
        "a lane is the caller's own branch state",
    ),
    row("flake_read", PROCESS, Writes::None, "the flake register"),
    row(
        "memory_write",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    row(
        "memory_forget",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    row("memory_read", PROCESS, Writes::None, "recall"),
    row(
        "recap_write",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    row(
        "dead_end_add",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    row(
        "entity_write",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's memory",
    ),
    row("memory_recall", PROCESS, Writes::None, "recall in layers"),
    row("research_recall", PROCESS, Writes::None, "recall in layers"),
    row("why", PROCESS, Writes::None, "why a record is what it is"),
    row(
        "source_add",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's research",
    ),
    row(
        "research_write",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's research",
    ),
    row(
        "finding_add",
        PROCESS,
        Writes::BoundNotChat,
        "a record of the project's research",
    ),
    row(
        "work_next",
        PROCESS,
        Writes::None,
        "the next step of the loop",
    ),
    row(
        "dispatch",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records; a stage moves only through its owner",
    ),
    row(
        "impl_report",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    row(
        "review_finding_add",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    row(
        "review_done",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    row(
        "ruling_add",
        PROCESS,
        Writes::BoundNotChat,
        "the loop as records",
    ),
    row(
        "stream_read",
        PROCESS,
        Writes::None,
        "a file of the caller's stream",
    ),
    row(
        "stream_edit",
        PROCESS,
        Writes::BoundNotChat,
        "the caller's own writer on its task's paths",
    ),
    row(
        "stream_write",
        PROCESS,
        Writes::BoundNotChat,
        "the caller's own writer on its task's paths",
    ),
    // full: the debugger and the record conflicts (large schemas). A debugger call changes no record of the project:
    // the matrix's `debug.*` cells decide for every role, a chat too (the partner agent of the user's own debug
    // session, graphical debugging spec D4)
    row(
        "debug_read",
        FULL,
        Writes::None,
        "listed only where there is something to debug",
    ),
    row("debug_probe", FULL, Writes::Bound, "an ask at most: a card"),
    row("debug_fork", FULL, Writes::Bound, "an ask at most: a card"),
    row("debug_live", FULL, Writes::Bound, "an ask at most: a card"),
    row(
        "debug_hypothesis",
        FULL,
        Writes::Bound,
        "an ask at most: a card",
    ),
    row("debug_fix", FULL, Writes::Bound, "an ask at most: a card"),
    row(
        "record_conflict_read",
        FULL,
        Writes::None,
        "a conflicted record's two texts",
    ),
    row(
        "record_conflict_resolve",
        FULL,
        Writes::BoundNotChat,
        "graph.change on another's record is an ask",
    ),
    // hub sessions only
    row(
        "job_start",
        HUB,
        Writes::Any,
        "a job ends the session's turn and wakes it with the result",
    ),
    row("job_result", HUB, Writes::Any, "a job of a hub session"),
    row("job_log", HUB, Writes::Any, "a job of a hub session"),
    row("job_stop", HUB, Writes::Any, "a job of a hub session"),
    row("report_submit", HUB, Writes::Any, "it ends a job's task"),
    row(
        "procedure_get",
        HUB,
        Writes::None,
        "the rule pack frozen with a job",
    ),
    row(
        "extensions_suggest",
        HUB,
        Writes::Any,
        "its card ends with the suggesting session",
    ),
    row(
        "huddle_reply",
        HUB,
        Writes::Any,
        "the hub opens huddles between sessions it runs",
    ),
    row(
        "comment_reply",
        HUB,
        Writes::Any,
        "the hub steers a comment to the session that wrote the record",
    ),
    row(
        "agent_start",
        HUB,
        Writes::Manager,
        "the manager owns hub-run workers by its session",
    ),
    row(
        "agent_message",
        HUB,
        Writes::Manager,
        "the manager owns hub-run workers by its session",
    ),
    row(
        "agent_pause",
        HUB,
        Writes::Manager,
        "the manager owns hub-run workers by its session",
    ),
    row(
        "agent_stop",
        HUB,
        Writes::Manager,
        "the manager owns hub-run workers by its session",
    ),
    row(
        "agent_move",
        HUB,
        Writes::Manager,
        "the manager owns hub-run workers by its session",
    ),
    row(
        "report_read",
        HUB,
        Writes::Manager,
        "the manager reads its workers' reports",
    ),
    row(
        "transcript_slice",
        HUB,
        Writes::Manager,
        "the manager reads its workers' transcripts",
    ),
    row(
        "trial_merge",
        HUB,
        Writes::Manager,
        "merges go to the manager session's branch",
    ),
    row(
        "merge",
        HUB,
        Writes::Manager,
        "merges go to the manager session's branch",
    ),
    row(
        "read_file",
        HUB,
        Writes::None,
        "a pair chat reads through its session's editor port",
    ),
    row(
        "edit_file",
        HUB,
        Writes::Any,
        "a pair chat writes through its session's editor port",
    ),
    row(
        "write_file",
        HUB,
        Writes::Any,
        "a pair chat writes through its session's editor port",
    ),
];

/// The row of the tool NAME.
pub fn row_of(name: &str) -> Option<&'static ToolRow> {
    TOOL_TABLE.iter().find(|r| r.name == name)
}

/// Whether tier A is at most tier B.
fn at_most(a: ToolTier, b: ToolTier) -> bool {
    let rank = |t: ToolTier| match t {
        ToolTier::Core => 0,
        ToolTier::Process => 1,
        ToolTier::Full => 2,
    };
    rank(a) <= rank(b)
}

/// The names of the rows whose tier is at most TIER, in table order.
pub fn names_at(tier: ToolTier) -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tier.is_some_and(|t| at_most(t, tier)))
        .map(|r| r.name)
        .collect()
}

/// The names of the rows of exactly TIER, in table order.
pub fn names_of(tier: ToolTier) -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tier == Some(tier))
        .map(|r| r.name)
        .collect()
}

/// The rows without a tier: the tools of hub sessions only (the role's own among them).
pub fn tierless() -> Vec<&'static str> {
    TOOL_TABLE
        .iter()
        .filter(|r| r.tier.is_none())
        .map(|r| r.name)
        .collect()
}

#[cfg(test)]
mod tests;
