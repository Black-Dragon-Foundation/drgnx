//! A canary: a task tied to a file that the deny list keeps out is in no answer of a tool that reads tasks, and each
//! of those answers says that a record is missing. The files are fixtures under a temp HOME; nothing reads `~`.

use std::path::PathBuf;
use std::sync::Arc;

use mimir::{BoxFuture, ToolResult};
use norn::deny::{DENY_FILE, DenyList, SharedDeny};
use norn::write::memory::{self as mem, Authority, MemType, MemoryFields, Scope};
use serde_json::{Value, json};
use urdr::graph::entity::{self, EntityNew, Home, Origin};
use urdr::graph::{Class, ReadPool, TxMeta};

use crate::{Coord, GraphStore, Hub, Identity, SessionRow};

const CANARY: &str = "CANARY-kept-7f3q";

struct NoHub;

impl Hub for NoHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
}

async fn world() -> (tempfile::TempDir, Arc<Coord>, Identity) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    let work = dir.path().join("work");
    for d in [&home, &config, &work] {
        eitri::fs::create_dir_all_async(d).await.unwrap();
    }
    let secret = eitri::fs::canonicalize_async(&work)
        .await
        .unwrap()
        .join("secret.md");
    let file = dir.path().join("work.db");
    let db = norn::scope::testkit::coord_at(file.clone()).await;
    let tied = secret.clone();
    db.write(TxMeta::new("user", Class::User, "test"), move |tx| {
        entity::create(
            tx,
            EntityNew {
                id: "task:J#1".into(),
                kind: "task".into(),
                home: Home::found(None, "a fixture"),
                title: Some(CANARY.into()),
                status: Some("open".into()),
                body: Some(CANARY.into()),
                priority: None,
                assignee: None,
                data: json!({"records": {"file": tied}}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let list = saman::blocking::FS
        .run("test-kept-list", {
            let (home, config, secret): (PathBuf, PathBuf, PathBuf) =
                (home.clone(), config.clone(), secret.clone());
            move |b| {
                let text = json!({"version": 1, "entries": [{"kind": "file", "path": secret}]});
                eitri::replace_file(b, &config.join(DENY_FILE), text.to_string().as_bytes())
                    .unwrap();
                DenyList::load(b, &home, &config)
            }
        })
        .await
        .unwrap();
    let graph = GraphStore {
        writer: db.graph_writer().unwrap().clone(),
        pool: ReadPool::open(&file, 2),
        deny: SharedDeny::new(list),
    };
    let coord = Arc::new(Coord::new(db, Arc::new(NoHub)).with_graph(graph));
    let who = Identity::Session {
        agent: "s1".into(),
        sid: "s1".into(),
        profile: Some("p".into()),
        job: None,
        task: None,
        home,
    };
    (dir, coord, who)
}

#[test]
fn a_task_of_a_denied_file_is_in_no_answer_of_the_task_tools() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, coord, who) = world().await;
        let mut tools = crate::tracker::tools();
        tools.extend(crate::graph::tools());
        for (tool, args) in [
            ("task_read", json!({"op": "find", "query": "CANARY"})),
            ("task_read", json!({"op": "get", "id": "task:J#1"})),
            ("graph_read", json!({"op": "history", "id": "task:J#1"})),
            ("graph_read", json!({"op": "neighbors", "id": "task:J#1"})),
        ] {
            let found = tools.iter().find(|t| t.name() == tool).unwrap();
            let text = match found
                .call(&(coord.clone(), who.clone()), args.clone())
                .await
            {
                ToolResult::Ok { text, structured }
                | ToolResult::Rich {
                    text, structured, ..
                } => {
                    format!("{text} {}", structured.unwrap_or(Value::Null))
                }
                ToolResult::Err(fail) => fail.to_string(),
            };
            assert!(!text.contains(CANARY), "{tool} {args}: {text}");
            assert!(
                text.contains("kept out by your deny list"),
                "{tool} {args}: {text}"
            );
        }
    })
}

/// The answers that are no read of a task: a held write, a change that names the task by another word, the inbox with
/// a notice about it, and the forgetting of a memory of the file.
#[test]
fn a_write_and_the_inbox_hold_nothing_of_a_denied_file() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (d, coord, who) = world().await;
        let secret = eitri::fs::canonicalize_async(d.path().join("work"))
            .await
            .unwrap()
            .join("secret.md");
        coord
            .db()
            .write(TxMeta::new("user", Class::User, "test"), move |tx| {
                // `decision` is a view of the entity: its row is the entity's data
                let v = norn::write::meta::bump_version(tx)?;
                let memory = json!({"records": {"file": secret}});
                let decision = json!({"records": {"file": secret}, "n": 1, "kind": "build", "at": 1.0, "ver": v});
                for (id, kind, status, data) in [
                    ("decision:1", "decision", Some("current"), decision),
                    ("memory:m1", "memory", None, memory),
                ] {
                    entity::create(
                        tx,
                        EntityNew {
                            id: id.into(),
                            kind: kind.into(),
                            home: Home::found(None, "a fixture"),
                            title: Some(CANARY.into()),
                            status: status.map(Into::into),
                            body: None,
                            priority: None,
                            assignee: None,
                            data,
                            origin: Origin::Recorded,
                            source: None,
                        },
                    )?;
                }
                let task = entity::by_id(tx.sql(), "task:J#1")?.unwrap();
                norn::write::notices::notice(
                    tx,
                    norn::write::notices::InboxRow {
                        recipient: "s1".into(),
                        entity: task.n,
                        task: task.id,
                        title: Some(CANARY.into()),
                        ..Default::default()
                    },
                    1.0,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let tools = crate::outside_tools_for_tier(crate::ToolTier::Full);
        // each case is its own rule: every failure is said, so that one does not hide the next
        let mut wrong = Vec::new();
        for (tool, args, says) in [
            (
                "send_message",
                json!({"to": "user", "text": "x", "seen_version": 0}),
                "kept out by your deny list",
            ),
            ("read_inbox", json!({}), "kept out by your deny list"),
            (
                "task_write",
                json!({"op": "link", "kind": "relates", "src": "task:J#2", "dst": "task:J#1"}),
                "this task is not open to an agent",
            ),
            (
                "memory_forget",
                json!({"id": "memory:m1", "reason": "x"}),
                "this memory is not open to an agent",
            ),
        ] {
            let found = tools.iter().find(|t| t.name() == tool).unwrap();
            let text = match found
                .call(&(coord.clone(), who.clone()), args.clone())
                .await
            {
                ToolResult::Ok { text, structured }
                | ToolResult::Rich {
                    text, structured, ..
                } => {
                    format!("{text} {}", structured.unwrap_or(Value::Null))
                }
                ToolResult::Err(fail) => fail.to_string(),
            };
            if text.contains(CANARY) || !text.contains(says) {
                wrong.push(format!("{tool} {args}: {text}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // the held notice was not shown, so it was not read: it waits for a list that lets it go
        let state: String = coord
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "select state from message where recipient = 's1'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(state, "queued");
    })
}

/// A refusal of a second memory quotes the first one: not when the first one is of a denied file.
#[test]
fn a_memory_refusal_does_not_quote_a_memory_of_a_denied_file() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (d, coord, who) = world().await;
        let secret = eitri::fs::canonicalize_async(d.path().join("work"))
            .await
            .unwrap()
            .join("secret.md");
        let said = "the build of this project uses the nightly toolchain";
        coord
            .db()
            .write(TxMeta::new("user", Class::User, "test"), move |tx| {
                let caller = norn::lifecycle::caller_of(tx);
                let id = mem::write(
                    tx,
                    MemoryFields {
                        name: "toolchain-kept".into(),
                        mem_type: MemType::Project,
                        description: said.into(),
                        body: said.into(),
                        why: None,
                        how: None,
                        source: mem::Source {
                            session: None,
                            actor: "user".into(),
                            words: None,
                        },
                        scope: Scope::Org,
                        authority: Authority::Fact,
                        anchors: Vec::new(),
                        do_not_recall: false,
                        derived_from: Vec::new(),
                    },
                    None,
                    &caller,
                )?
                .id;
                let e = entity::by_id(tx.sql(), &id)?.expect("made above");
                entity::update(
                    tx,
                    e.n,
                    None,
                    entity::Changes {
                        data_patch: Some(json!({"records": {"file": secret}})),
                        ..entity::Changes::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let tools = crate::outside_tools_for_tier(crate::ToolTier::Full);
        let write = tools.iter().find(|t| t.name() == "memory_write").unwrap();
        let args = json!({"name": "toolchain-kept-again", "description": said, "body": said, "scope": "org"});
        let ToolResult::Err(fail) = write.call(&(coord.clone(), who.clone()), args).await else {
            panic!("a second copy was written");
        };
        let text = fail.to_string();
        assert!(text.contains("keeps from agents"), "{text}");
        assert!(!text.contains("nightly"), "{text}");
    })
}

/// An answer does not leave when another list came in force while it was made.
#[test]
fn an_answer_does_not_leave_under_a_list_that_moved() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (_d, coord, _who) = world().await;
        let stays = super::judged(async { super::of_answer(&coord).await.map(|_| ()) }).await;
        assert!(stays.is_ok());
        let moved = super::judged(async {
            super::of_answer(&coord).await.unwrap();
            let graph = coord.graph().expect("the graph store");
            graph.deny.set(SharedDeny::empty().held().now());
        })
        .await;
        let fail = moved.expect_err("the answer left");
        assert!(fail.to_string().contains(norn::deny::LIST_MOVED), "{fail}");
    })
}

/// A decision that is not shown holds up no call: the version is seen. The user gets one word of a held decision of the
/// caller's own job, and none of another job's.
#[test]
fn a_read_of_the_decisions_is_seen_past_a_held_one() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (d, coord, mut who) = world().await;
        if let Identity::Session { job, .. } = &mut who {
            *job = Some("J".into());
        }
        let secret = eitri::fs::canonicalize_async(d.path().join("work"))
            .await
            .unwrap()
            .join("secret.md");
        // decision N of JOB, of the denied file when TIED
        let decide = async |n: i64, job: &'static str, tied: Option<PathBuf>| {
            coord
                .db()
                .write(TxMeta::new("user", Class::User, "test"), move |tx| {
                    let v = norn::write::meta::bump_version(tx)?;
                    // `decision` is a view of the entity: its row is the entity's data
                    let mut data =
                        json!({"n": n, "kind": "build", "at": 1.0, "ver": v, "job": job});
                    if let Some(file) = tied {
                        data["records"] = json!({"file": file});
                    }
                    let subject = if n == 2 { "the parser" } else { CANARY };
                    entity::create(
                        tx,
                        EntityNew {
                            id: format!("decision:{n}"),
                            kind: "decision".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some(subject.into()),
                            status: Some("current".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data,
                            origin: Origin::Recorded,
                            source: None,
                        },
                    )?;
                    Ok(v)
                })
                .await
                .unwrap()
        };
        let tools = crate::tools();
        let read = tools.iter().find(|t| t.name() == "read_decisions").unwrap();
        let answer = async || {
            let got = read.call(&(coord.clone(), who.clone()), json!({})).await;
            let ToolResult::Ok { text, .. } = got else {
                panic!("no decisions");
            };
            text
        };
        let seen_and_cards = async || {
            coord
                .db()
                .read(|c| {
                    let cards: i64 = c.query_row(
                        "select count(*) from card where title like '%was not shown%'",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok((norn::write::meta::seen(c, "s1")?, cards))
                })
                .await
                .unwrap()
        };

        decide(1, "K", Some(secret.clone())).await;
        let v = decide(2, "J", None).await;
        let text = answer().await;
        assert!(
            text.contains("the parser") && !text.contains(CANARY),
            "{text}"
        );
        assert_eq!(seen_and_cards().await, (v, 0));

        let v = decide(3, "J", Some(secret)).await;
        let text = answer().await;
        assert!(!text.contains(CANARY), "{text}");
        assert_eq!(seen_and_cards().await, (v, 1));
        answer().await;
        assert_eq!(seen_and_cards().await, (v, 1));
    })
}

/// The refusal of an overlap names neither the task nor the path when the list keeps the other task from agents.
#[test]
fn a_claim_over_a_denied_task_names_neither_it_nor_its_path() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let (d, coord, who) = world().await;
        let secret = eitri::fs::canonicalize_async(d.path().join("work"))
            .await
            .unwrap()
            .join("secret.md");
        coord
            .db()
            .write(TxMeta::new("user", Class::User, "test"), move |tx| {
                let mine = json!({"wave": 1, "owned": ["src/a.rs"]});
                let theirs = json!({"wave": 1, "owned": ["src/a.rs"], "records": {"file": secret}});
                for (id, status, data) in
                    [("task:J#2", "open", mine), ("task:J#3", "claimed", theirs)]
                {
                    entity::create(
                        tx,
                        EntityNew {
                            id: id.into(),
                            kind: "task".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some("t".into()),
                            status: Some(status.into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data,
                            origin: Origin::Recorded,
                            source: None,
                        },
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let tools = crate::tools();
        let claim = tools.iter().find(|t| t.name() == "claim_task").unwrap();
        let args = json!({"task": "task:J#2", "seen_version": 0});
        let got = claim.call(&(coord.clone(), who.clone()), args).await;
        let ToolResult::Err(refused) = got else {
            panic!("the claim went");
        };
        let said = format!("{refused:?}");
        assert!(said.contains("deny list keeps"), "{said}");
        assert!(
            !said.contains("J#3") && !said.contains("src/a.rs"),
            "{said}"
        );
    })
}
