//! drgnx's closed lists (Task 10; storage §5.3, §5.4): the entity kinds and the link kinds with their ends. Adding
//! one is a code change with a test.

/// A link kind: which entity kinds it joins, and whether it changes readiness (beads's `AffectsReadyWork`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkKind {
    pub name: &'static str,
    /// Entity kinds at the source (`["*"]`: any).
    pub from: &'static [&'static str],
    /// Entity kinds at the target (`["*"]`: any).
    pub to: &'static [&'static str],
    pub affects_ready: bool,
}

/// The entity kinds of storage §5.3 (its table, plus `worktree`, the end of `in_worktree`), plus `project`, plus
/// `option` (a setting's history: Urdr Task 10b, unified-settings design §12), plus schema 8's `exec` (a job: a
/// command the hub runs), `report` (what an agent ends a task with) and `proposal` (a generated view's edit, as a
/// proposal the user decides: agent system part 1, Tasks 4 and 14b), `huddle` (two agents' positions on a clash,
/// for the user to decide: agent system part 3), `always` (an Always the user gave a session: part 3), and the
/// orchestration records: `evidence` (one fact a gate reads), `rule_pack` (a project's gate rules), `batch` (a merge
/// batch) and `followup` (a held line's DEFERRED row), `debug_run` (a recorded debug run: graphical debugging D1) and
/// `debug_hypothesis` (a partner agent's hypothesis about a bug: D4), and `comment` (a thread on a paragraph of a spec,
/// plan, decision or task: the frontend flow's paragraph comments), and `anchor` (a fold or pinned region the editor
/// keeps for a file: the minimap and folding design, F7).
pub const ENTITY_KINDS: &[&str] = &[
    "task",
    "decision",
    "note",
    "grant",
    "agent",
    "session",
    "commit",
    "branch",
    "file",
    "symbol",
    "spec",
    "plan",
    "step",
    "ruling",
    "todo",
    "worktree",
    "project",
    "option",
    "exec",
    "report",
    "proposal",
    "ask",
    "runner",
    "cloud_spend",
    "key_sent",
    "key_use",
    "key_lease",
    "huddle",
    "always",
    "evidence",
    "rule_pack",
    "batch",
    "followup",
    "debug_run",
    "debug_hypothesis",
    "comment",
    "anchor",
    // the user's binding of outside agents of a kind in a folder to a role (`crate::bindings`)
    "binding",
    // a recorded run: a merge-gate check (urdr), a live recording (urdr); later agent or training runs. Written
    // only by the hub (`Class::System`, `crate::grants::register`)
    "run",
    // B1: id `stream:<n>`, data `{store_id, branch?, task?}`
    "stream",
    // work tracking §5.3: one branch the manager means to land, in the merge queue (`crate::write::merges`)
    "merge",
    // work tracking §5.4: a file a ledger's moved-file map moved (`stjorn::records::moves`)
    "move",
    // work tracking §5.5: one builder's lane of a plan (`crate::write::lanes`)
    "lane",
    // work tracking §5.6: a test that failed where nothing touched it (`crate::write::flakes`)
    "flake",
    // work tracking §5.10: a review of a spec or plan, `data {of, by, findings, settled}`, linked `reviews` to it
    "review",
    // work tracking §5.12, §5.15: memory and research as records. A `memory` is a rule, fact or observation with a
    // validity (`crate::lifecycle::validity`); a `recap` is a session's summary of a segment; a `dead_end` is an
    // approach tried and rejected; an `entity` is a crate, service or machine with aliases; a `source` is one URL,
    // paper or file read; a `research` is one piece of work; a `finding` is one claim with its evidence and grade
    "memory",
    "recap",
    "dead_end",
    "entity",
    "source",
    "research",
    "finding",
    // work tracking §5.13: the loop as records. A `dispatch` sends a task to an implementer's session with its model
    // tier and fix round, an `impl_report` is that implementer's report, a `review_package` is what a reviewer is
    // given (the diff, the brief, the runs and the test-file edits), a `review_finding` is one thing the review found
    // (`crate::lifecycle::finding`)
    "dispatch",
    "impl_report",
    "review_package",
    "review_finding",
];

const ANY: &[&str] = &["*"];
const TASK: &[&str] = &["task"];

const fn link(
    name: &'static str,
    from: &'static [&'static str],
    to: &'static [&'static str],
    affects_ready: bool,
) -> LinkKind {
    LinkKind {
        name,
        from,
        to,
        affects_ready,
    }
}

/// The link kinds of storage §5.4.
pub const LINKS: &[LinkKind] = &[
    link("blocks", TASK, TASK, true),
    link("parent_of", &["task", "plan"], &["task", "step"], true),
    link("split_from", TASK, TASK, false),
    link("discovered_from", TASK, TASK, false),
    link("relates", ANY, ANY, false),
    link("duplicates", ANY, ANY, false),
    link("derives", &["plan"], &["spec"], false),
    link(
        "implements",
        &["commit"],
        &["task", "step", "todo", "decision"],
        false,
    ),
    link(
        "on_branch",
        &["commit", "plan", "session"],
        &["branch"],
        false,
    ),
    link(
        "in_project",
        &["commit", "plan", "session"],
        &["project"],
        false,
    ),
    link(
        "in_worktree",
        &["commit", "plan", "session"],
        &["worktree"],
        false,
    ),
    link("works_on", &["session"], TASK, false),
    link("run_by", &["session"], &["agent"], false),
    // a session's edits, and a lane's or task's (work tracking §5.7: `report_edit`, `records/edited`)
    link("touched", &["session", "lane", "task"], &["file"], false),
    link("authored", &["session"], &["commit"], false),
    link("decided", &["session"], &["decision"], false),
    link("about", &["decision", "note"], ANY, false),
    link(
        "supersedes",
        &["decision", "task", "memory", "source", "finding"],
        &["decision", "task", "memory", "source", "finding"],
        false,
    ),
    link("renamed_to", &["file"], &["file"], false),
    link("defines", &["file", "symbol"], &["symbol"], false),
    link("references", &["file", "symbol"], &["symbol"], false),
    link("imports", &["file", "symbol"], &["symbol"], false),
    link("calls", &["file", "symbol"], &["symbol"], false),
    // schema 8
    link("waits_on", &["session", "task"], &["exec"], false),
    link("report_of", &["report"], TASK, false),
    link(
        "proposes",
        &["proposal"],
        &["plan", "task", "note", "report"],
        false,
    ),
    link("narrows", &["grant"], &["grant"], false),
    // schema 9: what the user asked, and the work it led to
    link(
        "asked",
        &["ask"],
        &["spec", "plan", "task", "session"],
        false,
    ),
    // schema 12: a session forked from another one's conversation
    link("forked_from", &["session"], &["session"], false),
    // a paragraph comment on a record (its anchor in the link's data), and a reply in its thread
    link(
        "comments_on",
        &["comment"],
        &["spec", "plan", "decision", "task"],
        false,
    ),
    link("replies_to", &["comment"], &["comment"], false),
    // a run is for a task, a commit or a plan; a stream follows a task
    link("ran_for", &["run"], &["task", "commit", "plan"], false),
    link("stream_of", &["stream"], TASK, false),
    // a spec moves to proposed with a review linked to it (work tracking §5.10)
    link("reviews", &["review"], &["spec", "plan"], false),
    // memory and research (§5.12, §5.15). A `[[name]]` with no memory yet is not a link: it waits in the memory's
    // `data.wanted` until the memory is written
    link(
        "anchors",
        &["memory", "finding", "recap", "dead_end"],
        &["file", "symbol", "commit"],
        false,
    ),
    link(
        "rests_on",
        &["spec", "decision", "ruling", "memory"],
        &["finding"],
        false,
    ),
    link("cites", &["finding"], &["source"], false),
    link("supports", &["finding"], &["finding"], false),
    link("contradicts", &["finding"], &["finding"], false),
    link("derived_from", &["memory"], &["memory", "finding"], false),
    link("mentions", &["memory", "finding"], &["entity"], false),
    link("found_in", &["finding"], &["research"], false),
    link("recap_of", &["recap"], TASK, false),
    link("dead_end_of", &["dead_end"], TASK, false),
    // the loop's records belong to a task (§5.13)
    link("dispatch_of", &["dispatch"], TASK, false),
    link("impl_report_of", &["impl_report"], TASK, false),
    link("package_of", &["review_package"], TASK, false),
    link("finding_of", &["review_finding"], TASK, false),
];

/// Whether KIND is one of [`ENTITY_KINDS`].
pub fn is_entity_kind(kind: &str) -> bool {
    ENTITY_KINDS.contains(&kind)
}

/// The link kind NAME, if it is on the list.
pub fn link_kind(name: &str) -> Option<&'static LinkKind> {
    LINKS.iter().find(|l| l.name == name)
}

/// Whether a link NAME may join an entity of kind FROM to one of kind TO.
pub fn link_allowed(name: &str, from: &str, to: &str) -> bool {
    fn ends(list: &[&str], kind: &str) -> bool {
        list.iter().any(|k| *k == "*" || *k == kind)
    }
    link_kind(name).is_some_and(|l| ends(l.from, from) && ends(l.to, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The design's lists, written out again: a change to either list is a change to this test.
    #[test]
    fn the_list_is_the_designs() {
        assert_eq!(
            ENTITY_KINDS,
            [
                "task",
                "decision",
                "note",
                "grant",
                "agent",
                "session",
                "commit",
                "branch",
                "file",
                "symbol",
                "spec",
                "plan",
                "step",
                "ruling",
                "todo",
                "worktree",
                "project",
                "option",
                "exec",
                "report",
                "proposal",
                "ask",
                "runner",
                "cloud_spend",
                "key_sent",
                "key_use",
                "key_lease",
                "huddle",
                "always",
                "evidence",
                "rule_pack",
                "batch",
                "followup",
                "debug_run",
                "debug_hypothesis",
                "comment",
                "anchor",
                "binding",
                "run",
                "stream",
                "merge",
                "move",
                "lane",
                "flake",
                "review",
                "memory",
                "recap",
                "dead_end",
                "entity",
                "source",
                "research",
                "finding",
                "dispatch",
                "impl_report",
                "review_package",
                "review_finding"
            ]
        );
        let rows: Vec<(&str, Vec<&str>, Vec<&str>, bool)> = LINKS
            .iter()
            .map(|l| (l.name, l.from.to_vec(), l.to.to_vec(), l.affects_ready))
            .collect();
        let expect: Vec<(&str, Vec<&str>, Vec<&str>, bool)> = vec![
            ("blocks", vec!["task"], vec!["task"], true),
            (
                "parent_of",
                vec!["task", "plan"],
                vec!["task", "step"],
                true,
            ),
            ("split_from", vec!["task"], vec!["task"], false),
            ("discovered_from", vec!["task"], vec!["task"], false),
            ("relates", vec!["*"], vec!["*"], false),
            ("duplicates", vec!["*"], vec!["*"], false),
            ("derives", vec!["plan"], vec!["spec"], false),
            (
                "implements",
                vec!["commit"],
                vec!["task", "step", "todo", "decision"],
                false,
            ),
            (
                "on_branch",
                vec!["commit", "plan", "session"],
                vec!["branch"],
                false,
            ),
            (
                "in_project",
                vec!["commit", "plan", "session"],
                vec!["project"],
                false,
            ),
            (
                "in_worktree",
                vec!["commit", "plan", "session"],
                vec!["worktree"],
                false,
            ),
            ("works_on", vec!["session"], vec!["task"], false),
            ("run_by", vec!["session"], vec!["agent"], false),
            (
                "touched",
                vec!["session", "lane", "task"],
                vec!["file"],
                false,
            ),
            ("authored", vec!["session"], vec!["commit"], false),
            ("decided", vec!["session"], vec!["decision"], false),
            ("about", vec!["decision", "note"], vec!["*"], false),
            (
                "supersedes",
                vec!["decision", "task", "memory", "source", "finding"],
                vec!["decision", "task", "memory", "source", "finding"],
                false,
            ),
            ("renamed_to", vec!["file"], vec!["file"], false),
            ("defines", vec!["file", "symbol"], vec!["symbol"], false),
            ("references", vec!["file", "symbol"], vec!["symbol"], false),
            ("imports", vec!["file", "symbol"], vec!["symbol"], false),
            ("calls", vec!["file", "symbol"], vec!["symbol"], false),
            ("waits_on", vec!["session", "task"], vec!["exec"], false),
            ("report_of", vec!["report"], vec!["task"], false),
            (
                "proposes",
                vec!["proposal"],
                vec!["plan", "task", "note", "report"],
                false,
            ),
            ("narrows", vec!["grant"], vec!["grant"], false),
            (
                "asked",
                vec!["ask"],
                vec!["spec", "plan", "task", "session"],
                false,
            ),
            ("forked_from", vec!["session"], vec!["session"], false),
            (
                "comments_on",
                vec!["comment"],
                vec!["spec", "plan", "decision", "task"],
                false,
            ),
            ("replies_to", vec!["comment"], vec!["comment"], false),
            (
                "ran_for",
                vec!["run"],
                vec!["task", "commit", "plan"],
                false,
            ),
            ("stream_of", vec!["stream"], vec!["task"], false),
            ("reviews", vec!["review"], vec!["spec", "plan"], false),
            (
                "anchors",
                vec!["memory", "finding", "recap", "dead_end"],
                vec!["file", "symbol", "commit"],
                false,
            ),
            (
                "rests_on",
                vec!["spec", "decision", "ruling", "memory"],
                vec!["finding"],
                false,
            ),
            ("cites", vec!["finding"], vec!["source"], false),
            ("supports", vec!["finding"], vec!["finding"], false),
            ("contradicts", vec!["finding"], vec!["finding"], false),
            (
                "derived_from",
                vec!["memory"],
                vec!["memory", "finding"],
                false,
            ),
            ("mentions", vec!["memory", "finding"], vec!["entity"], false),
            ("found_in", vec!["finding"], vec!["research"], false),
            ("recap_of", vec!["recap"], vec!["task"], false),
            ("dead_end_of", vec!["dead_end"], vec!["task"], false),
            ("dispatch_of", vec!["dispatch"], vec!["task"], false),
            ("impl_report_of", vec!["impl_report"], vec!["task"], false),
            ("package_of", vec!["review_package"], vec!["task"], false),
            ("finding_of", vec!["review_finding"], vec!["task"], false),
        ];
        assert_eq!(rows, expect);
        // Every named end is an entity kind, and only the two readiness links affect ready.
        for l in LINKS {
            for k in l.from.iter().chain(l.to) {
                assert!(*k == "*" || is_entity_kind(k), "{}: {k}", l.name);
            }
        }
        let ready: Vec<&str> = LINKS
            .iter()
            .filter(|l| l.affects_ready)
            .map(|l| l.name)
            .collect();
        assert_eq!(ready, ["blocks", "parent_of"]);
    }

    #[test]
    fn run_and_stream_are_known_kinds_with_their_links() {
        assert!(is_entity_kind("run") && is_entity_kind("stream"));
        for to in ["task", "commit", "plan"] {
            assert!(link_allowed("ran_for", "run", to), "{to}");
        }
        assert!(!link_allowed("ran_for", "run", "spec"));
        assert!(!link_allowed("ran_for", "task", "task"));
        assert!(link_allowed("stream_of", "stream", "task"));
        assert!(!link_allowed("stream_of", "stream", "plan"));
        assert!(!link_allowed("stream_of", "run", "task"));
        // neither joins the readiness graph
        assert!(!link_kind("ran_for").unwrap().affects_ready);
        assert!(!link_kind("stream_of").unwrap().affects_ready);
    }

    #[test]
    fn implements_reaches_a_decision() {
        assert!(link_allowed("implements", "commit", "decision"));
        assert!(!link_allowed("implements", "task", "decision"));
        assert!(link_allowed("narrows", "grant", "grant"));
        assert!(link_allowed("proposes", "proposal", "report"));
        assert!(!link_allowed("report_of", "report", "plan"));
        assert!(link_allowed("asked", "ask", "session"));
        assert!(!link_allowed("asked", "task", "ask"));
    }

    #[test]
    fn link_ends_are_checked() {
        assert!(link_allowed("blocks", "task", "task"));
        assert!(!link_allowed("blocks", "note", "task"));
        assert!(link_allowed("about", "note", "file"));
        assert!(!link_allowed("about", "task", "file"));
        assert!(link_allowed("relates", "grant", "project"));
        assert!(!link_allowed("owns", "task", "task"));
    }
}
