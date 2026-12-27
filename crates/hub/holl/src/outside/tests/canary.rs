//! The canary of the records door: one record of each kind, tied to a file that the deny list keeps out, with a mark in
//! every text field. No read of an agent and no text that the hub puts into a prompt holds a mark, with a list that
//! denies the files and with a list that cannot be read. The reads come from the tool table: a new op that is neither
//! called nor listed with a reason fails the test.

use super::*;
use norn::deny::DENY_FILE;
use norn::write::decisions::{Decide, decide};
use norn::write::memory::{self as mem, Authority, MemType, MemoryFields, Scope as MemScope};
use norn::write::research::{FindingFields, Grade, ReadHow, finding_add};
use urdr::graph::TxMeta;
use urdr::graph::entity::{self, Changes};
use verk::table::{TOOL_TABLE, ToolRow, Writes};

/// In every text field of every record of the fixture.
const MARK: &str = "CANARY7q";

/// The reads that this test does not call, each with why. `(body, verb)`, the keys of the tool table.
const NOT_CALLED: &[(&str, &str, &str)] = &[
    ("tx", "", "a job's checks, no record text"),
    ("list_agents", "", "agents and their roles, no record text"),
    (
        "read_inbox",
        "",
        "messages carry no tie to a file (the guide says so)",
    ),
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
    (
        "record_conflict_read",
        "",
        "needs a held mirror; its door is `records::read::refuse_kept`",
    ),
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
];

struct Ids {
    plan: String,
    task: String,
    spec: String,
    finding: String,
    lane: String,
    files: Vec<PathBuf>,
}

/// The arguments the op of ROW is called with; `None`: this test does not know the op.
fn args_of(row: &ToolRow, ids: &Ids) -> Option<Value> {
    Some(match (row.name, row.verb) {
        ("hello", "") | ("read_decisions", "") | ("memory_read", "") => json!({}),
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
fn every_read_of_the_table_is_called_or_listed_with_its_reason() {
    let ids = Ids {
        plan: "plan:x".into(),
        task: "task:x".into(),
        spec: "spec:x".into(),
        finding: "finding:x".into(),
        lane: "lane:x".into(),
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
    let plan = crate::runner::effects::plans_write(&w.f, &user(), p)
        .await
        .unwrap()
        .plan;
    let spec_file = "docs/specs/org/canary.md";
    let p = serde_json::from_value(json!({"kind": "spec", "project": w.mine, "path": spec_file,
        "title": format!("{MARK} spec"),
        "sections": [{"heading": "Why", "body": format!("{MARK} because.\n")}], "base_version": 0}))
    .unwrap();
    let spec = crate::records::write::records_write(&w.f, &user(), p)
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
    let (finding, lane) =
        w.f.writer
            .db
            .write(TxMeta::new("user", Class::User, "canary"), {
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
                    Ok((finding, lane))
                }
            })
            .await
            .unwrap();
    let files = vec![secret, w.root.join(plan_file), w.root.join(spec_file)];
    Ids {
        plan,
        task,
        spec,
        finding,
        lane,
        files,
    }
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
    let sid = who.id().expect("an outside identity").to_owned();
    let brief = stjorn::brief::for_dispatch(&*w.f, &ids.task, None).await;
    out.push(("prompt: task brief".into(), brief.unwrap_or_default()));
    for (name, op, args) in [
        ("prompt: session brief", "brief", json!({"task": ids.task})),
        (
            "prompt: recall",
            "recall",
            json!({"query": MARK, "task": ids.task}),
        ),
    ] {
        let text = crate::memory::op(&w.f, op, args, Some(w.root.clone())).await;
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
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;

            // with nothing denied the marks are there: the canary can see them
            let open = answers(&w, &a.who, &ids).await;
            for name in SHOWS {
                let shown = open.iter().any(|(n, t)| n == name && t.contains(MARK));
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
                let held: Vec<String> = answers(&w, &a.who, &ids)
                    .await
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
