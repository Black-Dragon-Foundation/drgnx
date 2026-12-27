//! The canary of the records door: one record of each kind, tied to a file that the deny list keeps out, with a mark in
//! every text field. No read of an agent and no text that the hub puts into a prompt holds a mark, with a list that
//! denies the files and with a list that cannot be read. The reads come from the tool table: a new op that is neither
//! called nor listed with a reason fails the test.

use super::*;
use norn::deny::DENY_FILE;
use norn::write::decisions::{Decide, decide};
use norn::write::memory::{self as mem, Authority, MemType, MemoryFields, Scope as MemScope};
use norn::write::research::{FindingFields, Grade, ReadHow, finding_add};
use norn::write::work::{CommentNew, new_comment, new_reply};
use runstav::registry::Class;
use stjorn::host::Host as _;
use stjorn::records::mirror;
use stjorn::records::worker::Worker;
use urdr::graph::TxMeta;
use urdr::graph::entity::{self, Changes};
use urdr::graph::entity::{EntityNew, Origin};
use verk::table::{TOOL_TABLE, ToolRow, Writes};

/// In every text field of every record of the fixture.
const MARK: &str = "CANARY7q";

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
        "reports carry no tie to a file (the guide says so)",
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
    "task_read find",
];

/// The other called reads: each may answer with no mark when nothing is denied, with why.
const NO_MARK: &[(&str, &str)] = &[
    ("hello ", "a greeting, no record"),
    ("task_status ", "a job's tasks; the fixture has no job"),
    ("work_status ", "jobs; the fixture has none"),
    (
        "task_read ready",
        "only a task that is ready, which the fixture's is not said to be",
    ),
    ("task_read mine", "no task of the fixture is the caller's"),
    ("graph_read neighbors", "the walk of each id is asked below"),
    ("graph_read path", "names the ids on a path"),
    ("graph_read history", "the walk of each id is asked below"),
    (
        "graph_read who_touched",
        "names the ids that touched a file",
    ),
    (
        "work_next ",
        "a task with no stage; the open task below has one",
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
];

/// The writes that this test does not call. Their answers were not read for record text one by one: a write that quotes
/// a record moves from here to [`WRITES_CALLED`]. A new write stands in neither list and fails the test.
const WRITES_NOT_CALLED: &[&str] = &[
    "change",
    "tx",
    "report_edit",
    "report_test",
    "ask_user",
    "escalate",
    "note_add",
    "access_request",
    "settings_change",
    "task_write",
    "claim_task",
    "update_task",
    "complete_task",
    "plan_write",
    "records_write",
    "queue_write",
    "lane_write",
    "memory_write",
    "recap_write",
    "dead_end_add",
    "entity_write",
    "source_add",
    "research_write",
    "finding_add",
    "dispatch",
    "impl_report",
    "review_finding_add",
    "review_done",
    "ruling_add",
    "debug_probe",
    "debug_fork",
    "debug_live",
    "debug_hypothesis",
    "debug_fix",
    "record_conflict_resolve",
    "job_start",
    "job_result",
    "job_log",
    "job_stop",
    "report_submit",
    "extensions_suggest",
    "huddle_reply",
    "comment_reply",
    "agent_start",
    "agent_message",
    "agent_pause",
    "agent_stop",
    "agent_move",
    "report_read",
    "transcript_slice",
    "trial_merge",
    "merge",
    "edit_file",
    "write_file",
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
        ("task_status", "") => json!({}),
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
            WRITES_CALLED.contains(&(row.name, row.verb)) || WRITES_NOT_CALLED.contains(&row.name),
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
    .unwrap();
    let plan = crate::runner::effects::plans_write(&*w.f, &user(), p)
        .await
        .unwrap()
        .plan;
    let spec_file = "docs/specs/org/canary.md";
    let p = serde_json::from_value(json!({"kind": "spec", "project": w.mine, "path": spec_file,
        "title": format!("{MARK} spec"),
        "sections": [{"heading": "Why", "body": format!("{MARK} because.\n")}], "base_version": 0}))
    .unwrap();
    let spec = crate::records::write::records_write(&*w.f, &user(), p)
        .await
        .unwrap()
        .record;
    let secret = w.root.join("secret.md");
    eitri::fs::write_async(&secret, "kept out\n").await.unwrap();
    let task: String =
        w.f.writer
            .db
            .read(|c| {
                Ok(c.query_row(
                    "select id from entity where kind = 'task' and retired_tx is null",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
    let tied = secret.clone();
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
                            body: format!("{MARK} memory body"),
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
                    let finding = finding_add(
                        tx,
                        FindingFields {
                            claim: format!("{MARK} finding of the canary"),
                            grade: Grade::Vendor,
                            evidence: Vec::new(),
                            research: None,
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
            .unwrap();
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
    let files = vec![secret, w.root.join(plan_file), w.root.join(spec_file), held];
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
                        json!({"stage": {"word": "build"}}),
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
        .unwrap();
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
        .unwrap();
}

/// What each write of [`WRITES_CALLED`] answers WHO.
async fn writes(w: &World, who: &Identity, ids: &Ids) -> Vec<(String, String)> {
    let tools = verk::outside_tools_for_tier(verk::ToolTier::Full);
    let mut out = Vec::new();
    for (name, verb) in WRITES_CALLED {
        let args = match (*name, *verb) {
            ("send_message", _) => json!({"to": "s2", "text": "x", "seen_version": 0}),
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
            .unwrap()
    };
    let (tied, on, about) = (secret.to_path_buf(), spec.to_owned(), task.to_owned());
    let others =
        w.f.writer
            .db
            .write(
                TxMeta::new("hub", urdr::graph::Class::System, "canary"),
                move |tx| {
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
                    let mut made = vec![comment, reply, note];
                    for kind in BARE {
                        let id = format!("{kind}:canary-{kind}");
                        entity::create(
                            tx,
                            EntityNew {
                                id: id.clone(),
                                kind: (*kind).to_owned(),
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
                        made.push(id);
                    }
                    Ok(made)
                },
            )
            .await
            .unwrap();

    let held = w.root.join("docs/plans/org/held.md");
    let text = format!("# {MARK} held\n\n### Task 1: {MARK} held task\n\n- [ ] x\n");
    eitri::fs::write_async(&held, &text).await.unwrap();
    let (db, records) = (w.f.writer.db.clone(), w.f.records().clone());
    let one = std::slice::from_ref(&held);
    let report = stjorn::records::adopt::adopt(records.lane(), &db, &w.root, one, false, false)
        .await
        .unwrap();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    let worker = Worker::start(
        records.clone(),
        db.clone(),
        w.dir.path().join("hub"),
        Arc::new(|_: &str, _| {}),
    );
    // a text that does not parse is held
    let unknown = text.replace("- [ ] x", "**Status:** wibble\n\n- [ ] x");
    eitri::fs::write_async(&held, &unknown).await.unwrap();
    let author = mirror::author_of(&db, &held).await.unwrap();
    let state = worker
        .send(&held, mirror::Event::FileSeen { author })
        .await
        .unwrap();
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
        .unwrap();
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
    let summary = einherjar::handoff::summary(&*w.f, &sid, &w.root, Some(&ids.task), None).await;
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
                let shown = open.iter().any(|(n, t)| *n == name && t.contains(MARK));
                assert!(shown, "{name}: no mark with nothing denied: {open:?}");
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
                // the open task is not hidden by what is under it
                let of_open = said.iter().find(|(n, _)| n == "work_next of the open task");
                assert!(
                    of_open.is_some_and(|(_, t)| t.contains("open task")),
                    "with {state}: {of_open:?}"
                );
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

/// The past sessions are the user's alone: a mark in one reaches no read and no prompt text of an agent, the agent is
/// told why, and the user's own search finds it.
#[test]
fn no_agent_reads_a_past_session() {
    use runstav::methods::past::{PastProvider, PastRef, PastSearch};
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
                provider: PastProvider::Claude,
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
        })
    })
    .unwrap();
}
