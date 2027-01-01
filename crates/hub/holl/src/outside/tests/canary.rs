//! The canary of the records door: one record of each kind, tied to a file that the deny list keeps out, with a mark in
//! every text field. No read of an agent and no text that the hub puts into a prompt holds a mark, with a list that
//! denies the files and with a list that cannot be read. The reads come from the tool table: a new op that is neither
//! called nor listed with a reason fails the test.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use norn::deny::{DENY_FILE, Step};
use norn::lifecycle::finding;
use norn::write::decisions::{Decide, decide};
use norn::write::jobs::{NewJob, NewTask, job_create};
use norn::write::memory::{self as mem, Authority, MemType, MemoryFields, Scope as MemScope};
use norn::write::process as proc_;
use norn::write::research::{
    FindingFields, Grade, ReadHow, ResearchFields, finding_add, research_write,
};
use norn::write::tasks::{ClaimResult, claim};
use norn::write::work::{CommentNew, new_comment, new_reply};
use runstav::registry::Class;
use stjorn::host::Host as _;
use stjorn::records::mirror;
use stjorn::records::worker::Worker;
use urdr::graph::TxMeta;
use urdr::graph::entity::{self, Changes};
use urdr::graph::entity::{EntityNew, Origin};
use urdr::graph::link;
use verk::table::{TOOL_TABLE, ToolRow, Writes};

/// The job whose plan the list denies.
const JOB: &str = "canaryjob";

/// In every text field of every record of the fixture.
const MARK: &str = "CANARY7q";
/// What the history of a record holds when it is answered.
const VERSIONS: &str = "\"versions\":[{";

/// The kinds that [`seed`] makes with their own writers.
const WRITTEN: &[&str] = &[
    "task", "plan", "spec", "memory", "finding", "decision", "lane", "comment", "note",
];

/// The other kinds: each is made as a bare entity with the mark in its texts and a tie to the denied file.
const BARE: &[&str] = &[
    "agent",
    "session",
    "commit",
    "branch",
    "file",
    "symbol",
    "step",
    "ruling",
    "todo",
    "worktree",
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
    "anchor",
    "stream",
    "merge",
    "move",
    "flake",
    "review",
    "recap",
    "dead_end",
    "entity",
    "source",
    "research",
    "dispatch",
    "impl_report",
    "review_package",
    "review_finding",
];

/// The kinds that the fixture does not have, each with why.
const NOT_MADE: &[(&str, &str)] = &[
    (
        "grant",
        "its rule takes its own writer only; it holds no record text",
    ),
    ("option", "its rule takes its own writer only"),
    ("project", "its path is a root, not a file of a record"),
    (
        "binding",
        "the world's own `bind` makes them; they hold no record text",
    ),
    ("run", "a run holds results, no record text"),
];

/// The reads that this test does not call, each with why. `(body, verb)`, the keys of the tool table.
const NOT_CALLED: &[(&str, &str, &str)] = &[
    ("tx", "", "a job's checks, no record text"),
    ("list_agents", "", "agents and their roles, no record text"),
    ("ack", "", "answers an id"),
    ("queue_read", "", "merges carry no tie to a file"),
    ("flake_read", "", "test names, no tie to a file"),
    ("my_grants", "", "grants, not records"),
    ("settings_get", "", "settings, not records"),
    (
        "graph_read",
        "overlap",
        "compares branches in git: ids and paths",
    ),
    ("debug_read", "", "debugger sessions, not records"),
    ("procedure_get", "", "rule packs, not records"),
    ("read_file", "", "files: the stream door judges them"),
    (
        "report_read",
        "",
        "the manager's tool: its read is reports/get, called as `reports of the task`",
    ),
    (
        "transcript_slice",
        "",
        "transcripts carry no tie to a file (the guide says so)",
    ),
];

/// The ops that show a mark when no file is denied: without them a canary that shows nothing would prove nothing.
const SHOWS: &[&str] = &[
    "task_read get",
    "memory_read ",
    "memory_recall ",
    "read_decisions ",
    "research_recall ",
    "why ",
    "plan_read ",
    "records_read ",
    "record_conflict_read ",
    "read_inbox ",
    "lane_read ",
    "work_next ",
    "task_read find",
    "task_status ",
    "work_status ",
    "task_read ready",
    "task_read mine",
    "reports of the task",
];

/// The other called reads: each may answer with no mark when nothing is denied, with why.
const NO_MARK: &[(&str, &str)] = &[
    ("hello ", "a greeting, no record"),
    ("graph_read neighbors", "the walk of each id is asked below"),
    ("graph_read path", "names the ids on a path"),
    (
        "graph_read history",
        "a version names the fields that changed, no text; the walk of each id is asked below",
    ),
    (
        "graph_read who_touched",
        "names the ids that touched a file",
    ),
];

/// The writes of a tool that this test calls with a denied record in reach: each answers or refuses with no mark.
const WRITES_CALLED: &[(&str, &str)] = &[
    ("send_message", ""),
    ("record_decision", ""),
    ("memory_forget", ""),
    ("task_write", "claim"),
    ("task_write", "update"),
    ("task_write", "link"),
    ("record_conflict_resolve", ""),
];

/// The writes that this test does not call, each with what its answer holds. A write that quotes a record is in
/// [`WRITES_CALLED`] instead. A new write stands in neither list and fails the test.
const WRITES_NOT_CALLED: &[(&str, &str)] = &[
    (
        "ui_call",
        "no record: it gives what the editor attached to the session answers, and no editor of this tree answers \
         `ui-call`; the hub does not judge the answer (docs/develop/ui.md, \"The agent API\")",
    ),
    (
        "change",
        "a change of code files, not of records: the file doors judge them",
    ),
    (
        "tx",
        "a change of code files, not of records: the file doors judge them",
    ),
    (
        "edit_file",
        "a change of code files, not of records: the file doors judge them",
    ),
    (
        "write_file",
        "a change of code files, not of records: the file doors judge them",
    ),
    (
        "report_edit",
        "ids; a report that is held back for its rate is answered with a fixed text",
    ),
    (
        "report_test",
        "ids; a report that is held back for its rate is answered with a fixed text",
    ),
    (
        "ask_user",
        "ids; a report that is held back for its rate is answered with a fixed text",
    ),
    ("escalate", "the answer of send_message, which is called"),
    ("note_add", "the ids of the note and of what it is about"),
    ("access_request", "a card number"),
    ("settings_change", "settings, not records"),
    (
        "task_write",
        "its other verbs pass the judgement of the named task that claim, update and link pass, before the verb runs",
    ),
    (
        "claim_task",
        "ids, an agent's name, or decisions that are judged; an overlap names a path that both tasks own",
    ),
    (
        "update_task",
        "ids, an agent's name, or decisions that are judged; an overlap names a path that both tasks own",
    ),
    (
        "complete_task",
        "ids, an agent's name, or decisions that are judged; an overlap names a path that both tasks own",
    ),
    (
        "plan_write",
        "the ids of what was written, a path and a transaction",
    ),
    (
        "records_write",
        "the ids of what was written, a path and a transaction",
    ),
    (
        "queue_write",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "lane_write",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "recap_write",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "dead_end_add",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "source_add",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "research_write",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "finding_add",
        "the id of what was written; a refusal names the caller's own words and ids",
    ),
    (
        "memory_write",
        "its refusal quotes a memory: a_memory_refusal_does_not_quote_a_memory_of_a_denied_file calls it",
    ),
    (
        "entity_write",
        "the entity as written: the caller's own name, aliases and attributes, and the writer",
    ),
    ("dispatch", "ids and stage words"),
    ("impl_report", "ids and stage words"),
    ("review_finding_add", "ids and stage words"),
    ("review_done", "ids and stage words"),
    ("ruling_add", "ids and stage words"),
    (
        "debug_probe",
        "a debugger session's program state and its ids, not records",
    ),
    (
        "debug_fork",
        "a debugger session's program state and its ids, not records",
    ),
    (
        "debug_live",
        "a debugger session's program state and its ids, not records",
    ),
    (
        "debug_hypothesis",
        "a debugger session's program state and its ids, not records",
    ),
    (
        "debug_fix",
        "a debugger session's program state and its ids, not records",
    ),
    (
        "debug_start",
        "a debugger session's program state and its ids, not records",
    ),
    (
        "job_start",
        "a runner job's state and output: no record, and the guide says that the list does not cover it",
    ),
    (
        "job_result",
        "a runner job's state and output: no record, and the guide says that the list does not cover it",
    ),
    (
        "job_log",
        "a runner job's state and output: no record, and the guide says that the list does not cover it",
    ),
    (
        "job_stop",
        "a runner job's state and output: no record, and the guide says that the list does not cover it",
    ),
    (
        "report_submit",
        "the ids of the report and its follow-ups, and the caller's own lines that were not recorded",
    ),
    (
        "extensions_suggest",
        "the card that was made, from the catalog of extensions",
    ),
    ("huddle_reply", "the other session and a count"),
    ("comment_reply", "the id of the reply"),
    (
        "agent_start",
        "ids, a branch, a folder, a model and flags of the manager's own workers",
    ),
    (
        "agent_message",
        "ids, a branch, a folder, a model and flags of the manager's own workers",
    ),
    (
        "agent_pause",
        "ids, a branch, a folder, a model and flags of the manager's own workers",
    ),
    (
        "agent_stop",
        "ids, a branch, a folder, a model and flags of the manager's own workers",
    ),
    (
        "agent_move",
        "ids, a branch, a folder, a model and flags of the manager's own workers",
    ),
    (
        "trial_merge",
        "branch names, paths in conflict and git's words",
    ),
    ("merge", "branch names, paths in conflict and git's words"),
];

struct Ids {
    plan: String,
    task: String,
    spec: String,
    finding: String,
    lane: String,
    /// The record of a held mirror.
    conflict: String,
    memory: String,
    /// A task with no tie to a file, with a ruling and a finding that have one.
    open_task: String,
    /// Every record of the fixture: `graph_read history` is asked of each.
    every: Vec<String>,
    files: Vec<PathBuf>,
}

/// The arguments the op of ROW is called with; `None`: this test does not know the op.
fn args_of(row: &ToolRow, ids: &Ids) -> Option<Value> {
    Some(match (row.name, row.verb) {
        ("hello", "") | ("read_decisions", "") | ("memory_read", "") => json!({}),
        ("read_inbox", "") => json!({}),
        ("task_status", "") => json!({"job": JOB}),
        ("work_status", "") => json!({"status": "all"}),
        ("task_read", "get") => {
            json!({"op": "get", "id": ids.task, "include": ["links", "notes", "history"]})
        }
        ("task_read", "find") => json!({"op": "find", "query": MARK}),
        ("task_read", "ready") => json!({"op": "ready"}),
        ("task_read", "mine") => json!({"op": "mine"}),
        ("graph_read", "neighbors") => json!({"op": "neighbors", "id": ids.task}),
        ("graph_read", "path") => json!({"op": "path", "start": ids.plan, "end": ids.task}),
        ("graph_read", "history") => json!({"op": "history", "id": ids.task}),
        ("graph_read", "who_touched") => json!({"op": "who_touched", "path": ids.files[0]}),
        ("memory_recall", "") | ("research_recall", "") => json!({"query": MARK}),
        ("why", "") => json!({"id": ids.finding}),
        ("plan_read", "") => json!({"plan": ids.plan}),
        ("records_read", "") => json!({"record": ids.spec}),
        ("record_conflict_read", "") => json!({"id": ids.conflict}),
        ("lane_read", "") => json!({"lane": ids.lane}),
        ("work_next", "") => json!({"task": ids.task}),
        _ => return None,
    })
}

/// Every read of the table: an op with no role rule, and a manager's tool (its rule is for who, not for an effect).
fn reads() -> impl Iterator<Item = &'static ToolRow> {
    TOOL_TABLE.iter().filter(|r| {
        r.name != "code"
            && (r.writes == Writes::None || ["report_read", "transcript_slice"].contains(&r.name))
    })
}

#[test]
fn every_kind_of_record_has_its_fixture_or_its_reason() {
    let mut listed: Vec<&str> = WRITTEN.iter().chain(BARE).copied().collect();
    listed.extend(NOT_MADE.iter().map(|(kind, _)| *kind));
    listed.sort_unstable();
    let mut kinds = norn::kinds::ENTITY_KINDS.to_vec();
    kinds.sort_unstable();
    assert_eq!(
        listed, kinds,
        "a new kind of record needs its fixture here (WRITTEN or BARE), or its reason in NOT_MADE"
    );
}

#[test]
fn every_read_of_the_table_is_called_or_listed_with_its_reason() {
    let ids = Ids {
        plan: "plan:x".into(),
        task: "task:x".into(),
        spec: "spec:x".into(),
        finding: "finding:x".into(),
        lane: "lane:x".into(),
        conflict: "plan:y".into(),
        memory: "memory:x".into(),
        open_task: "task:y".into(),
        every: Vec::new(),
        files: vec![PathBuf::from("/x")],
    };
    for row in reads() {
        let listed = NOT_CALLED.iter().any(|(n, v, why)| {
            *n == row.name && (v.is_empty() || *v == row.verb) && !why.is_empty()
        });
        assert!(
            listed != args_of(row, &ids).is_some(),
            "{} {}: call it in `args_of`, or list it in NOT_CALLED with the reason (not both)",
            row.name,
            row.verb
        );
    }
    for row in TOOL_TABLE {
        if row.writes == Writes::None
            || row.name == "code"
            || row.name == "report_read"
            || row.name == "transcript_slice"
        {
            continue;
        }
        assert!(
            WRITES_CALLED.contains(&(row.name, row.verb))
                || WRITES_NOT_CALLED
                    .iter()
                    .any(|(n, why)| *n == row.name && !why.is_empty()),
            "{} {}: a new write is called (WRITES_CALLED) or listed (WRITES_NOT_CALLED)",
            row.name,
            row.verb
        );
    }
    // `graph/sql` gives rows that no judge can filter: no agent tool runs SQL, and one that comes fails here
    for row in TOOL_TABLE {
        assert!(
            !row.name.contains("sql") && !row.verb.contains("sql") && !row.op.contains("sql"),
            "{}: an agent tool for SQL needs its own rule for the deny list",
            row.name
        );
    }
}

/// One record of each kind, each tied to a file under the project: the plan and the spec by their own files, the
/// memory, the finding and the decision by `secret.md`.
async fn seed(w: &World) -> Ids {
    let plan_file = "docs/plans/org/canary.md";
    let p = serde_json::from_value(json!({"project": w.mine, "title": format!("{MARK} plan"),
        "path": plan_file, "tasks": [{"number": "1", "title": format!("{MARK} task"),
        "body": format!("{MARK} task body")}]}))
    .expect("seed: the params of plans/write");
    let plan = crate::runner::effects::plans_write(&*w.f, &user(), p)
        .await
        .expect("seed: plans/write of the plan")
        .plan;
    let spec_file = "docs/specs/org/canary.md";
    let p = serde_json::from_value(json!({"kind": "spec", "project": w.mine, "path": spec_file,
        "title": format!("{MARK} spec"),
        "sections": [{"heading": "Why", "body": format!("{MARK} because.\n")}], "base_version": 0}))
    .expect("seed: the params of records/write");
    let spec = crate::records::write::records_write(&*w.f, &user(), p)
        .await
        .expect("seed: records/write of the spec")
        .record;
    let secret = w.root.join("secret.md");
    eitri::fs::write_async(&secret, "kept out\n")
        .await
        .expect("seed: the secret file");
    let task: String =
        w.f.writer
            .db
            .read(|c| {
                Ok(c.query_row(
                    "select id from entity where kind = 'task' and retired_tx is null \
                     and coalesce(json_extract(data, '$.job'), '') = ''",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .expect("seed: the plan's task");
    let tied = secret.clone();
    let slug = w.mine.trim_start_matches("project:").to_owned();
    let (finding, lane, memory) =
        w.f.writer
            .db
            .write(TxMeta::new("user", urdr::graph::Class::User, "canary"), {
                let (task, plan) = (task.clone(), plan.clone());
                move |tx| {
                    let caller = norn::lifecycle::caller_of(tx);
                    let memory = mem::write(
                        tx,
                        MemoryFields {
                            name: "canary".into(),
                            mem_type: MemType::Project,
                            description: format!("{MARK} memory"),
                            body: format!("{MARK} memory body of the canary"),
                            why: Some(format!("{MARK} why")),
                            how: Some(format!("{MARK} how")),
                            source: mem::Source {
                                session: None,
                                actor: "user".into(),
                                words: None,
                            },
                            scope: MemScope::Org,
                            authority: Authority::Fact,
                            anchors: Vec::new(),
                            do_not_recall: false,
                            derived_from: Vec::new(),
                        },
                        None,
                        &caller,
                    )?
                    .id;
                    // a finding has its research's project: one with none is for every project, a stub to an agent
                    let (research, _) = research_write(
                        tx,
                        ResearchFields {
                            title: "canary research".into(),
                            question: None,
                            method: None,
                            head: String::new(),
                            sources: Vec::new(),
                            tail: String::new(),
                            no_final_newline: false,
                            scope: MemScope::Project(slug),
                            path: None,
                            for_ids: Vec::new(),
                            asked_words: None,
                            read_how: ReadHow::Extracted,
                        },
                        &caller,
                    )?;
                    let finding = finding_add(
                        tx,
                        FindingFields {
                            claim: format!("{MARK} finding of the canary"),
                            grade: Grade::Vendor,
                            evidence: Vec::new(),
                            research: Some(research),
                            number: None,
                            supports: Vec::new(),
                            contradicts: Vec::new(),
                            for_records: Vec::new(),
                            read_how: ReadHow::Extracted,
                        },
                        &caller,
                        false,
                    )?;
                    decide(
                        tx,
                        Decide {
                            kind: "decision".into(),
                            subject: format!("{MARK} decision"),
                            reason: Some(format!("{MARK} reason")),
                            paths: Some(tied.to_string_lossy().into_owned()),
                            author: "user".into(),
                            ..Decide::default()
                        },
                        1.0,
                    )?;
                    for id in [&memory, &finding] {
                        let e = entity::by_id(tx.sql(), id)?.expect("made above");
                        entity::update(
                            tx,
                            e.n,
                            None,
                            Changes {
                                data_patch: Some(json!({"records": {"file": tied}})),
                                ..Changes::default()
                            },
                        )?;
                    }
                    let lane = norn::write::lanes::put(
                        tx,
                        serde_json::from_value(json!({"plan": plan, "name": "canary",
                        "branch": "b", "worktree": "/w", "base": "main", "current": task,
                        "next_step": format!("{MARK} next step")}))
                        .expect("a lane"),
                    )?;
                    Ok((finding, lane, memory))
                }
            })
            .await
            .expect("seed: the memory, the finding, the decision, their ties and the lane");
    let (others, held, conflict) = seed_others(w, &secret, &spec, &task).await;
    let open_task = seed_open_task(w, &secret).await;
    let mut every = vec![
        plan.clone(),
        task.clone(),
        spec.clone(),
        finding.clone(),
        lane.clone(),
        conflict.clone(),
    ];
    every.extend(others);
    let (job_plan, of_job) = seed_job(w).await;
    every.extend(of_job);
    let files = vec![
        secret,
        w.root.join(plan_file),
        w.root.join(spec_file),
        held,
        job_plan,
    ];
    Ids {
        plan,
        task,
        spec,
        finding,
        lane,
        conflict,
        memory,
        open_task,
        every,
        files,
    }
}

/// A job whose plan is a file, with a decision, a ruling and a review finding of its first task, all made by the
/// product's own writers: none has a tie of its own, each names its task or its job. (The plan's file, their ids.)
async fn seed_job(w: &World) -> (PathBuf, Vec<String>) {
    let plan = w.root.join("docs/plans/org/job.md");
    let text = format!("# {MARK} job\n\n### Task 1: {MARK} job task\n");
    eitri::fs::write_async(&plan, &text)
        .await
        .expect("seed: the job's plan file");
    let id = w.mine.clone();
    let project: i64 =
        w.f.writer
            .db
            .read(move |c| Ok(entity::by_id(c, &id)?.expect("the project").n))
            .await
            .expect("seed: the project of the job");
    let (file, repo) = (
        plan.to_string_lossy().into_owned(),
        w.root.to_string_lossy().into_owned(),
    );
    let meta = move || {
        let mut meta = TxMeta::new("user", urdr::graph::Class::User, "canary");
        meta.project = Some(project);
        meta
    };
    w.f.writer
        .db
        .write(meta(), move |tx| {
            let task = |n| NewTask {
                n,
                title: format!("{MARK} job task {n}"),
                role: None,
                deps: Vec::new(),
            };
            job_create(
                tx,
                NewJob {
                    id: JOB.to_owned(),
                    title: format!("{MARK} job"),
                    plan: Some(file),
                    repo: Some(repo),
                    tasks: vec![task(1), task(2)],
                    data: None,
                },
                1.0,
            )?;
            decide(
                tx,
                Decide {
                    kind: "build".into(),
                    subject: format!("{MARK} job decision"),
                    reason: Some(format!("{MARK} reason")),
                    task: Some(format!("{JOB}#1")),
                    job: Some(JOB.to_owned()),
                    author: "user".into(),
                    ..Decide::default()
                },
                1.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed: the job, its tasks and its decision");
    // the finding first: it starts the task's stage, and a ruling is refused on a task with none
    let task = format!("task:{JOB}#1");
    let of_task = task.clone();
    let found =
        w.f.writer
            .db
            .write(meta(), move |tx| {
                let caller = norn::lifecycle::caller_of(tx);
                let (found, _) = proc_::finding_added(
                    tx,
                    finding::New {
                        task: of_task,
                        severity: finding::Severity::Important,
                        at: "a.rs:1".into(),
                        verdict: finding::Verdict::Confirmed,
                        evidence: format!("{MARK} evidence"),
                        text: format!("{MARK} job finding"),
                    },
                    &caller,
                    1.0,
                )?;
                Ok(found)
            })
            .await
            .expect("seed: the job's review finding");
    let of_task = task.clone();
    let ruling =
        w.f.writer
            .db
            .write(meta(), move |tx| {
                let caller = norn::lifecycle::caller_of(tx);
                let (ruling, _) = proc_::ruling(
                    tx,
                    proc_::RulingIn {
                        plan: None,
                        task: Some(of_task),
                        what: format!("{MARK} job ruling"),
                        why: format!("{MARK} why"),
                        cost_if_wrong: format!("{MARK} cost"),
                    },
                    &caller,
                    1.0,
                )?;
                Ok(ruling)
            })
            .await
            .expect("seed: the job's ruling");
    let decision: String =
        w.f.writer
            .db
            .read(|c| {
                Ok(c.query_row(
                    "select id from entity where kind = 'decision' and title like '%job decision'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .expect("seed: the id of the job's decision");
    let ids = vec![task, decision, ruling, found];
    (plan, ids)
}

/// The job's second task is claimed by WHO: its ready task is the first, its own the second.
async fn claim_second(w: &World, who: &Identity) {
    let agent = who.id().expect("an identity").to_owned();
    let claimed =
        w.f.writer
            .db
            .write(
                TxMeta::new("hub", urdr::graph::Class::System, "canary"),
                move |tx| claim(tx, &format!("{JOB}#2"), &agent, None, 1.0),
            )
            .await
            .expect("seed: the claim of the job's second task");
    assert_eq!(
        claimed,
        ClaimResult::Ok,
        "seed: the claim of the job's second task"
    );
}

/// A task with no tie, and under it a ruling and an open review finding of the denied file.
async fn seed_open_task(w: &World, secret: &Path) -> String {
    let id = "task:O#1".to_owned();
    let (task, tied) = (id.clone(), secret.to_path_buf());
    w.f.writer
        .db
        .write(
            TxMeta::new("hub", urdr::graph::Class::System, "canary"),
            move |tx| {
                let records = [
                    (
                        task.clone(),
                        "task",
                        "open task",
                        None,
                        json!({"kind": "feature", "stage": {"word": "build"}}),
                    ),
                    (
                        "ruling:open".to_owned(),
                        "ruling",
                        MARK,
                        None,
                        json!({"task": task, "records": {"file": tied}}),
                    ),
                    (
                        "review_finding:open".to_owned(),
                        "review_finding",
                        MARK,
                        Some("open"),
                        json!({"task": task, "records": {"file": tied}}),
                    ),
                ];
                for (id, kind, title, status, data) in records {
                    entity::create(
                        tx,
                        EntityNew {
                            id,
                            kind: kind.to_owned(),
                            home: Home::found(None, "a fixture"),
                            title: Some(title.to_owned()),
                            status: status.map(str::to_owned),
                            body: Some(title.to_owned()),
                            priority: None,
                            assignee: None,
                            data,
                            origin: Origin::Recorded,
                            source: None,
                        },
                    )?;
                }
                Ok(())
            },
        )
        .await
        .expect("seed: the open task with its ruling and finding");
    id
}

/// A notice of the tracker about the fixture's task, for WHO: a read of the inbox takes it.
async fn notice(w: &World, who: &Identity, ids: &Ids) {
    let (task, to) = (ids.task.clone(), who.id().expect("an identity").to_owned());
    w.f.writer
        .db
        .write(
            TxMeta::new("hub", urdr::graph::Class::System, "canary"),
            move |tx| {
                let e = entity::by_id(tx.sql(), &task)?.expect("the task");
                norn::write::notices::notice(
                    tx,
                    norn::write::notices::InboxRow {
                        recipient: to,
                        entity: e.n,
                        task: e.id,
                        title: e.title,
                        ..Default::default()
                    },
                    1.0,
                )?;
                Ok(())
            },
        )
        .await
        .expect("seed: a notice of the tracker");
}

/// What each write of [`WRITES_CALLED`] answers WHO.
async fn writes(w: &World, who: &Identity, ids: &Ids) -> Vec<(String, String)> {
    let tools = verk::outside_tools_for_tier(verk::ToolTier::Full);
    let mut out = Vec::new();
    for (name, verb) in WRITES_CALLED {
        // the one write that returns a record's text: it goes through the records' door, as its read does
        if *name == "record_conflict_resolve" {
            let text =
                w.f.mcp
                    .coord()
                    .hub()
                    .proposal(
                        ids.conflict.clone(),
                        Some(false),
                        who.id().map(str::to_owned),
                    )
                    .await
                    .unwrap_or_else(|fail| fail.to_string());
            out.push((format!("{name} {verb}"), text));
            continue;
        }
        let args = match (*name, *verb) {
            ("send_message", _) => json!({"to": "user", "text": "x", "seen_version": 0}),
            ("record_decision", _) => {
                json!({"kind": "build", "subject": "x", "reason": "x", "seen_version": 0})
            }
            ("memory_forget", _) => json!({"id": ids.memory, "reason": "x"}),
            (_, "claim") => json!({"op": "claim", "id": ids.task}),
            (_, "update") => json!({"op": "update", "id": ids.task, "title": "x"}),
            _ => json!({"op": "link", "kind": "relates", "src": ids.open_task, "dst": ids.task}),
        };
        let tool = tools
            .iter()
            .find(|t| t.name() == *name)
            .unwrap_or_else(|| panic!("no body {name}"));
        let text = match tool.call(&(w.f.mcp.coord(), who.clone()), args).await {
            mimir::ToolResult::Ok { text, structured } => {
                format!("{text} {}", structured.unwrap_or(Value::Null))
            }
            mimir::ToolResult::Rich {
                text,
                structured,
                content,
                ..
            } => format!(
                "{text} {} {}",
                structured.unwrap_or(Value::Null),
                json!(content)
            ),
            mimir::ToolResult::Err(fail) => fail.to_string(),
        };
        out.push((format!("{name} {verb}"), text));
    }
    out
}

/// A record of KIND in PROJECT with the mark in its texts and a tie to the file TIED; its id.
fn bare(
    tx: &mut urdr::graph::Tx<'_>,
    kind: &str,
    project: i64,
    tied: &Path,
) -> Result<String, norn::store::CoordError> {
    let id = format!("{kind}:canary-{kind}");
    entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: kind.to_owned(),
            home: Home::project(project),
            title: Some(format!("{MARK} {kind}")),
            status: None,
            body: Some(format!("{MARK} {kind} body")),
            priority: None,
            assignee: None,
            data: json!({"records": {"file": tied}, "text": MARK}),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    Ok(id)
}

/// A comment and a reply on the spec, a note about the task, a bare record of each kind of [`BARE`], and a plan whose
/// mirror is held: (their ids, the held file, the record of the held mirror).
async fn seed_others(
    w: &World,
    secret: &Path,
    spec: &str,
    task: &str,
) -> (Vec<String>, PathBuf, String) {
    let project: i64 = {
        let id = w.mine.clone();
        w.f.writer
            .db
            .read(move |c| Ok(entity::by_id(c, &id)?.expect("the project").n))
            .await
            .expect("seed: the project of the other records")
    };
    let (tied, on, about) = (secret.to_path_buf(), spec.to_owned(), task.to_owned());
    // a note has its writer's project
    let mut meta = TxMeta::new("hub", urdr::graph::Class::System, "canary");
    meta.project = Some(project);
    let others =
        w.f.writer
            .db
            .write(meta, move |tx| {
                let words = |text: &str| CommentNew {
                    text: format!("{MARK} {text}"),
                    author: "user".into(),
                    at: 1.0,
                };
                let comment = new_comment(tx, words("comment"), &on, json!({}))?;
                let reply = new_reply(tx, words("reply"), &comment)?;
                let caller = norn::lifecycle::caller_of(tx);
                let (note, _) = norn::write::notes::add(
                    tx,
                    &caller,
                    norn::write::notes::NewNote {
                        about: &about,
                        kind: "progress",
                        text: &format!("{MARK} note"),
                        sources: None,
                        at: None,
                    },
                )?;
                // a report of the denied task with no tie of its own: it goes with its task
                let report = "report:canary-of-the-task".to_owned();
                let n = entity::create(
                    tx,
                    EntityNew {
                        id: report.clone(),
                        kind: "report".to_owned(),
                        home: Home::project(project),
                        title: Some(format!("{MARK} report")),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({"differences": format!("{MARK} differences")}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                let task_n = entity::by_id(tx.sql(), &about)?.expect("the task").n;
                link::add(tx, n.n, "report_of", task_n, None, Origin::Recorded, None)?;
                let mut made = vec![comment, reply, note, report];
                // a stream's record is written by the streams' own methods alone: it has its own write below
                for kind in BARE.iter().filter(|k| **k != "stream") {
                    made.push(bare(tx, kind, project, &tied)?);
                }
                Ok(made)
            })
            .await
            .expect("seed: the comment, the reply, the note, the report and the bare records");
    let mut others = others;
    let tied = secret.to_path_buf();
    let stream =
        w.f.writer
            .db
            .write(
                TxMeta::new("hub", urdr::graph::Class::System, "proto:streams/open"),
                move |tx| bare(tx, "stream", project, &tied),
            )
            .await
            .expect("seed: the stream's record");
    others.push(stream);

    let held = w.root.join("docs/plans/org/held.md");
    let text = format!("# {MARK} held\n\n### Task 1: {MARK} held task\n\n- [ ] x\n");
    eitri::fs::write_async(&held, &text)
        .await
        .expect("seed: the held plan file");
    let (db, records) = (w.f.writer.db.clone(), w.f.records().clone());
    let one = std::slice::from_ref(&held);
    let report = stjorn::records::adopt::adopt(records.lane(), &db, &w.root, one, false, false)
        .await
        .expect("seed: its adoption");
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    let worker = Worker::start(
        records.clone(),
        db.clone(),
        w.dir.path().join("hub"),
        Arc::new(|_: &str, _| {}),
    );
    // a text that does not parse is held
    let unknown = text.replace("- [ ] x", "**Status:** wibble\n\n- [ ] x");
    eitri::fs::write_async(&held, &unknown)
        .await
        .expect("seed: the text that does not parse");
    let author = mirror::author_of(&db, &held)
        .await
        .expect("seed: the file's author");
    let state = worker
        .send(&held, mirror::Event::FileSeen { author })
        .await
        .expect("seed: the mirror holds the file");
    assert_eq!(state.reason(), Some("parse"), "{state:?}");
    let file = held.to_string_lossy().into_owned();
    let conflict: String = db
        .read(move |c| {
            Ok(c.query_row(
                "select id from entity where kind = 'plan' and retired_tx is null \
                 and json_extract(data, '$.records.file') = ?1",
                [file],
                |r| r.get(0),
            )?)
        })
        .await
        .expect("seed: the id of the held plan");
    (others, held, conflict)
}

/// Write TEXT as the user's deny list.
async fn deny_list(w: &World, text: String) {
    let config = w.dir.path().join("config");
    crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &config).unwrap();
        eitri::replace_file(b, &config.join(DENY_FILE), text.as_bytes()).unwrap();
    })
    .await
    .unwrap();
}

/// What each read of the table answers WHO, and each text that the hub puts into a prompt: (its name, the text).
async fn answers(w: &World, who: &Identity, ids: &Ids) -> Vec<(String, String)> {
    let mut tools = verk::outside_tools_for_tier(verk::ToolTier::Full);
    tools.extend(verk::manager_tools());
    let mut out = Vec::new();
    for row in reads() {
        let Some(args) = args_of(row, ids) else {
            continue;
        };
        // the conflict tool's body goes through the hub's door to the records
        if row.name == "record_conflict_read" {
            let text =
                w.f.tool_hub
                    .proposal(ids.conflict.clone(), None, who.id().map(str::to_owned))
                    .await;
            let text = text.unwrap_or_else(|fail| fail.to_string());
            out.push((format!("{} {}", row.name, row.verb), text));
            continue;
        }
        let tool = tools
            .iter()
            .find(|t| t.name() == row.name)
            .unwrap_or_else(|| panic!("no body {}", row.name));
        let text = match tool.call(&(w.f.mcp.coord(), who.clone()), args).await {
            mimir::ToolResult::Ok { text, structured } => {
                format!("{text} {}", structured.unwrap_or(Value::Null))
            }
            mimir::ToolResult::Rich {
                text,
                structured,
                content,
                ..
            } => format!(
                "{text} {} {}",
                structured.unwrap_or(Value::Null),
                json!(content)
            ),
            mimir::ToolResult::Err(fail) => fail.to_string(),
        };
        out.push((format!("{} {}", row.name, row.verb), text));
    }
    let graph = tools
        .iter()
        .find(|t| t.name() == "graph_read")
        .expect("the graph tool");
    let walks = ids
        .every
        .iter()
        .map(|id| ("history", id))
        .chain([("neighbors", &ids.spec), ("neighbors", &ids.task)]);
    for (op, id) in walks {
        let args = json!({"op": op, "id": id});
        let text = match graph.call(&(w.f.mcp.coord(), who.clone()), args).await {
            mimir::ToolResult::Ok { text, structured }
            | mimir::ToolResult::Rich {
                text, structured, ..
            } => format!("{text} {}", structured.unwrap_or(Value::Null)),
            mimir::ToolResult::Err(fail) => fail.to_string(),
        };
        out.push((format!("{op} of {id}"), text));
    }
    let next = tools
        .iter()
        .find(|t| t.name() == "work_next")
        .expect("the next task's tool");
    let args = json!({"task": ids.open_task});
    let text = match next.call(&(w.f.mcp.coord(), who.clone()), args).await {
        mimir::ToolResult::Ok { text, structured }
        | mimir::ToolResult::Rich {
            text, structured, ..
        } => format!("{text} {}", structured.unwrap_or(Value::Null)),
        mimir::ToolResult::Err(fail) => fail.to_string(),
    };
    out.push(("work_next of the open task".into(), text));
    let sid = who.id().expect("an outside identity").to_owned();
    let brief = stjorn::brief::for_dispatch(&*w.f, &ids.task, None).await;
    out.push((
        "prompt: task brief".into(),
        brief.unwrap_or_else(|why| why.to_string()),
    ));
    for (name, op, args) in [
        ("prompt: session brief", "brief", json!({"task": ids.task})),
        (
            "prompt: recall",
            "recall",
            json!({"query": MARK, "task": ids.task}),
        ),
    ] {
        let text = crate::memory::op(&w.f, Class::Agent, op, args, Some(w.root.clone())).await;
        out.push((name.into(), text.unwrap_or_else(|e| e.to_string())));
    }
    let digest = stjorn::manager::outside_digest(&*w.f, &sid).await;
    out.push(("prompt: manager digest".into(), digest.unwrap_or_default()));
    let caller = Caller {
        class: Class::Agent,
        sid: Some(sid.clone()),
        job: None,
        conn_id: 0,
    };
    let ask = serde_json::from_value(json!({"task": ids.task})).expect("the params of reports/get");
    let reports = stjorn::runner::effects::reports_get(&*w.f, &caller, ask).await;
    out.push((
        "reports of the task".into(),
        reports.map_or_else(|e| e.message, |r| json!(r).to_string()),
    ));
    let asked = json!({"task": ids.task});
    let told = stjorn::manager::tool(&*w.f, &sid, "report_read", asked).await;
    out.push((
        "reports, as the manager tool answers".into(),
        told.unwrap_or_else(|e| e.to_string()),
    ));
    let (summary, _) =
        einherjar::handoff::summary(&*w.f, &sid, &w.root, Some(&ids.task), None).await;
    out.push(("prompt: hand-over summary".into(), summary));
    out
}

#[test]
fn no_read_and_no_prompt_text_of_an_agent_holds_a_record_of_a_denied_file() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let ids = seed(&w).await;
            // the records' door the conflict tools go through (the hub opens it at start)
            let host: Arc<dyn stjorn::host::Host> = w.f.clone();
            stjorn::records::install_tool(&host);
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;

            claim_second(&w, &a.who).await;

            // with nothing denied the marks are there: the canary can see them
            notice(&w, &a.who, &ids).await;
            let open = answers(&w, &a.who, &ids).await;
            for row in reads().filter(|row| args_of(row, &ids).is_some()) {
                let name = format!("{} {}", row.name, row.verb);
                assert!(
                    SHOWS.contains(&name.as_str()) || NO_MARK.iter().any(|(n, _)| *n == name),
                    "{name}: a called read shows a mark (SHOWS) or has its reason (NO_MARK)"
                );
            }
            let of_open = open.iter().find(|(n, _)| n == "work_next of the open task");
            assert!(
                of_open.is_some_and(|(_, t)| t.contains(MARK)),
                "the open task's sub-records show with nothing denied: {of_open:?}"
            );
            for name in SHOWS {
                let shown = open.iter().any(|(n, t)| n == name && t.contains(MARK));
                assert!(shown, "{name}: no mark with nothing denied: {open:?}");
            }
            for id in &ids.every {
                let name = format!("history of {id}");
                let shown = open.iter().any(|(n, t)| *n == name && t.contains(VERSIONS));
                assert!(shown, "{name}: no version with nothing denied: {open:?}");
            }

            let entries: Vec<Value> = ids
                .files
                .iter()
                .map(|f| json!({"kind": "file", "path": f}))
                .collect();
            let lists = [
                (
                    "a list that denies",
                    json!({"version": 1, "entries": entries}).to_string(),
                ),
                ("a list that cannot be read", "{ not json".to_owned()),
            ];
            for (state, list) in lists {
                deny_list(&w, list).await;
                notice(&w, &a.who, &ids).await;
                let mut said = answers(&w, &a.who, &ids).await;
                said.extend(writes(&w, &a.who, &ids).await);
                // a version names no text, so the walk of a denied record is judged by its answer
                for id in &ids.every {
                    let name = format!("history of {id}");
                    let walked = said.iter().find(|(n, _)| *n == name);
                    assert!(
                        walked.is_some_and(|(_, t)| !t.contains(VERSIONS)),
                        "with {state}: {walked:?}"
                    );
                }
                // the open task is not hidden by what is under it
                let of_open = said.iter().find(|(n, _)| n == "work_next of the open task");
                assert!(
                    of_open.is_some_and(|(_, t)| t.contains("open task")),
                    "with {state}: {of_open:?}"
                );
                // a report that the list keeps out is counted in the manager's answer
                if state == "a list that denies" {
                    let told = said
                        .iter()
                        .find(|(n, _)| n == "reports, as the manager tool answers");
                    assert!(
                        told.is_some_and(|(_, t)| t.contains("report(s) are kept out")),
                        "{told:?}"
                    );
                }
                let held: Vec<String> = said
                    .into_iter()
                    .filter(|(_, text)| text.contains(MARK))
                    .map(|(name, text)| format!("{name}: {text}"))
                    .collect();
                assert!(held.is_empty(), "with {state}:\n{}", held.join("\n"));
            }
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// What each answer says that the hub judges and then looks at the list again for, by name.
async fn asked_twice(w: &World, sid: &str, ids: &Ids) -> Vec<(&'static str, String)> {
    let caller = Caller {
        class: Class::Agent,
        sid: Some(sid.to_owned()),
        job: None,
        conn_id: 0,
    };
    let recall = json!({"query": "x", "task": ids.task});
    let recall =
        crate::memory::op(&w.f, Class::Agent, "recall", recall, Some(w.root.clone())).await;
    let record = serde_json::from_value(json!({"record": ids.spec})).expect("records/read");
    let record = stjorn::records::read::records_read(&*w.f, &caller, record).await;
    let plan = serde_json::from_value(json!({"plan": ids.plan})).expect("plans/get");
    let plan = stjorn::runner::effects::plans_get(&*w.f, &caller, plan).await;
    let brief = stjorn::brief::build(&*w.f, &ids.task, None, true).await;
    let (hand_over, _) =
        einherjar::handoff::summary(&*w.f, sid, &w.root, Some(&ids.task), None).await;
    vec![
        ("memory", recall.unwrap_or_else(|e| e.to_string())),
        (
            "records/read",
            record.map_or_else(|e| e.message, |v| json!(v).to_string()),
        ),
        (
            "plans/get",
            plan.map_or_else(|e| e.message, |v| json!(v).to_string()),
        ),
        ("brief", brief.map_or_else(|e| e.message, |v| v.text)),
        ("hand-over", hand_over),
    ]
}

/// Another list comes in force between the check of a task and its brief: that is no refusal. Who starts the worker waits
/// for the list's word, asks again and has the brief.
#[test]
fn a_brief_that_a_list_moved_under_is_asked_again_on_the_lists_word() {
    saman::entry(|_b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let ids = seed(&w).await;
            deny_list(&w, json!({"version": 1, "entries": []}).to_string()).await;
            let file = w.dir.path().join("config").join(DENY_FILE);
            let looks = Arc::new(AtomicUsize::new(0));
            // the look at which the list moves; none at first
            let moves_at = Arc::new(AtomicUsize::new(usize::MAX));
            let (seen, at) = (looks.clone(), moves_at.clone());
            let graph = w.f.tools().graph().expect("the graph store");
            graph.deny.at_each_step(move |b, step| {
                if step == Step::Stamps
                    && seen.fetch_add(1, Ordering::SeqCst) == at.load(Ordering::SeqCst)
                {
                    let list =
                        json!({"version": 1, "entries": [{"kind": "folder", "path": "/nowhere"}]});
                    eitri::replace_file(b, &file, list.to_string().as_bytes()).unwrap();
                }
            });
            // how many looks the check of the task takes: the next one is the brief's own
            let checked = stjorn::brief::task_asked(&*w.f, &ids.task).await;
            assert_eq!(checked, stjorn::brief::Asked::Yes(()));
            moves_at.store(2 * looks.load(Ordering::SeqCst), Ordering::SeqCst);

            let mut steps = stjorn::runner::Steps::of(&*w.f);
            let first = stjorn::brief::dispatched(&*w.f, &ids.task, None).await;
            let stjorn::brief::Asked::NotNow(why) = first else {
                panic!("a list that moved is no refusal: {first:?}");
            };
            assert_eq!(why, norn::deny::LIST_MOVED);
            // the bound is only for the red: the list's word is there already
            stund::real::timeout(
                std::time::Duration::from_secs(30),
                steps.next(&ids.task, &why),
            )
            .await
            .expect("the word of the list wakes the start");
            let again = stjorn::brief::dispatched(&*w.f, &ids.task, None).await;
            assert!(matches!(again, stjorn::brief::Asked::Yes(_)), "{again:?}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// Another list comes in force between the judgement and the answer: no answer leaves, and the manager's digest is not
/// marked as looked at. Each look at the files finds a new list here, so every judgement is of an older one.
#[test]
fn no_answer_of_an_agent_leaves_under_a_list_that_moved() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let ids = seed(&w).await;
            let host: Arc<dyn stjorn::host::Host> = w.f.clone();
            stjorn::records::install_tool(&host);
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let sid = a.who.id().expect("an outside identity").to_owned();
            deny_list(&w, json!({"version": 1, "entries": []}).to_string()).await;
            // the manager's first look marks where its digest starts; the plan is a change after it
            stjorn::manager::outside_digest(&*w.f, &sid).await;
            let project = w.project(&w.root).await;
            w.user_plan(&project, "docs/plans/x/p.md").await;

            let moving = Arc::new(AtomicBool::new(true));
            let on = Arc::clone(&moving);
            let file = w.dir.path().join("config").join(DENY_FILE);
            let looks = AtomicUsize::new(0);
            let graph = w.f.tools().graph().expect("the graph store");
            graph.deny.at_each_step(move |b, step| {
                if step == Step::Stamps && on.load(Ordering::SeqCst) {
                    let n = looks.fetch_add(1, Ordering::SeqCst);
                    let other = format!("/nowhere/{n}");
                    let list =
                        json!({"version": 1, "entries": [{"kind": "folder", "path": other}]});
                    eitri::replace_file(b, &file, list.to_string().as_bytes()).unwrap();
                }
            });
            for (name, said) in asked_twice(&w, &sid, &ids).await {
                assert!(said.contains(norn::deny::LIST_MOVED), "{name}: {said}");
            }
            let digest = stjorn::manager::outside_digest(&*w.f, &sid).await;
            assert_eq!(digest, None, "the digest left");

            moving.store(false, Ordering::SeqCst);
            for (name, said) in asked_twice(&w, &sid, &ids).await {
                assert!(!said.contains(norn::deny::LIST_MOVED), "{name}: {said}");
            }
            let digest = stjorn::manager::outside_digest(&*w.f, &sid).await;
            // the digest names the plan's task; the words before it are the inbox's and the wake's
            assert!(
                digest
                    .as_ref()
                    .is_some_and(|d| d.contains("task ") && d.contains("one")),
                "the change is still to be told: {digest:?}"
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The past sessions are the user's alone: a mark in one reaches no read and no prompt text of an agent, the agent is
/// told why, and the user's own search finds it.
#[test]
fn no_agent_reads_a_past_session() {
    use runstav::methods::past::{PastRef, PastSearch};
    const SID: &str = "5f0c1e2a-0000-4000-8000-0000000000cc";
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let home = w.dir.path().join("home");
            annall::done(
                w.f.dirs.set(crate::graph::StoreDirs {
                    home: home.clone(),
                    config: w.dir.path().join("config"),
                    hub: w.dir.path().join("hub"),
                    checkpoints: laekr::snapshot::Checkpoints::unguarded(
                        w.dir.path().join("hub").join("checkpoints"),
                    ),
                }),
                "canary",
            );
            let folder = home.join(".claude").join("projects").join("-org");
            eitri::fs::create_dir_all_async(&folder).await.unwrap();
            let cwd = w.root.to_str().unwrap();
            eitri::fs::write_async(
                &folder.join(format!("{SID}.jsonl")),
                fylgja::past::fixture::claude_lines(SID, cwd, &format!("{MARK} apples")),
            )
            .await
            .unwrap();
            w.f.refresh_settings().await;
            assert_eq!(crate::agents::past::scan_now(&*w.f).await.unwrap(), 1);
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;

            // the user's own search, by the editor and by recall
            let query =
                || -> PastSearch { serde_json::from_value(json!({"query": MARK})).unwrap() };
            let found = crate::agents::past::search(&*w.f, &user(), query())
                .await
                .unwrap();
            assert_eq!(found.hits.len(), 1);
            let ask = json!({"query": MARK, "tier": "episodic"});
            let own = crate::memory::op(&w.f, Class::User, "recall", ask, Some(w.root.clone()))
                .await
                .unwrap();
            assert!(own.contains(MARK), "the user's recall: {own}");

            // an agent: each method refuses it by itself
            let agent = Caller {
                class: Class::Agent,
                ..user()
            };
            let why = "for the user only";
            let search = crate::agents::past::search(&*w.f, &agent, query()).await;
            let e = search.expect_err("an agent's search").message;
            assert!(e.contains(why), "{e}");
            let session = PastRef {
                program: runstav::types::Bounded("claude".into()),
                id: runstav::types::Bounded(SID.into()),
            };
            let opened = crate::agents::past::open(&*w.f, &agent, session).await;
            let e = opened.expect_err("an agent's open").message;
            assert!(e.contains(why), "{e}");
            // the tool: a refusal in words, not an empty answer
            let tools = verk::outside_tools_for_tier(verk::ToolTier::Full);
            let recall = tools
                .iter()
                .find(|t| t.name() == "memory_recall")
                .expect("the recall tool");
            let ask = json!({"query": MARK, "tier": "episodic"});
            match recall.call(&(w.f.mcp.coord(), a.who.clone()), ask).await {
                mimir::ToolResult::Err(fail) => {
                    let e = fail.to_string();
                    assert!(e.contains(why) && !e.contains(MARK), "{e}");
                }
                _ => panic!("an agent's recall of past sessions was answered"),
            }
            assert!(
                !recall.input_schema().to_string().contains("tier"),
                "the tool does not offer the tier"
            );
            // and no text of a prompt has a line of them
            let sid = a.who.id().expect("an outside identity").to_owned();
            let mut texts = vec![
                stjorn::manager::outside_digest(&*w.f, &sid)
                    .await
                    .unwrap_or_default(),
            ];
            for (op, args) in [("brief", json!({})), ("recall", json!({"query": MARK}))] {
                let text =
                    crate::memory::op(&w.f, Class::Agent, op, args, Some(w.root.clone())).await;
                texts.push(text.unwrap());
            }
            assert!(texts.iter().all(|t| !t.contains("apples")), "{texts:?}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}
