//! The tracker and graph tools (Urdr Task 14): `task_read`, `task_write`, `note_add`, `graph_read`,
//! `access_request`, `hello`'s brief and `record_decision`'s `about`, against a schema-7 store.

mod tools {
    mod many;

    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use urdr::graph::entity::Home;

    use mimir::{BoxFuture, ToolResult};
    use norn::deny::{DenyList, SharedDeny};
    use norn::grants::{self, Access, What, Who};
    use norn::identity::Identity;
    use norn::project::ProjectRef;
    use norn::store::CoordDb;
    use serde_json::{Value, json};
    use urdr::Connection;
    use urdr::graph::entity::{self, EntityNew, Origin};
    use urdr::graph::{Class, ReadPool, TxMeta, link};
    use verk::{Coord, GraphStore, Hub, SessionRow, ToolSets, tools, tools_for};

    #[derive(Default)]
    struct QuietHub {
        told: AtomicUsize,
    }

    impl Hub for QuietHub {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None::<Vec<SessionRow>> })
        }
        fn notify(&self) {
            self.told.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    struct World {
        dir: tempfile::TempDir,
        file: PathBuf,
        db: CoordDb,
        coord: Arc<Coord>,
        hub: Arc<QuietHub>,
    }

    struct Out {
        err: bool,
        text: String,
        structured: Value,
        meta: Value,
        content: Vec<Value>,
    }

    impl World {
        async fn new(b: &saman::Blocking) -> World {
            World::with_closes(b, None).await
        }

        /// A world whose tools ask SOURCE whether only the user closes tasks (none: the default, the user closes).
        async fn with_closes(
            b: &saman::Blocking,
            source: Option<norn::tracker::CloseSource>,
        ) -> World {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            let db = CoordDb::spawn(b, &file);
            // the writer makes the file at its first request
            db.write(TxMeta::new("hub", Class::System, "test"), |_| Ok(()))
                .await
                .unwrap();
            let graph = GraphStore {
                writer: db.graph_writer().unwrap().clone(),
                pool: ReadPool::open(&file, 2),
                deny: SharedDeny::new(DenyList::load(
                    b,
                    &dir.path().join("home"),
                    &dir.path().join("config"),
                )),
            };
            let hub = Arc::new(QuietHub::default());
            let coord = Coord::new(db.clone(), hub.clone()).with_graph(graph);
            let coord = Arc::new(match source {
                Some(s) => coord.with_closes(s),
                None => coord,
            });
            World {
                dir,
                file,
                db,
                coord,
                hub,
            }
        }

        /// A folder that is a project of its own (a made-up root commit, no git needed).
        fn place(&self, b: &saman::Blocking, slug: &str) -> PathBuf {
            let root = self.dir.path().join(slug);
            eitri::fs::create_dir_all(b, &root).unwrap();
            let sha = format!(
                "{:040x}",
                slug.bytes().fold(7u128, |a, b| a * 131 + u128::from(b))
            );
            saman::lock(self.coord.projects()).insert(
                root.clone(),
                Some(ProjectRef::fixture(root.to_str().unwrap(), slug, &[&sha])),
            );
            root
        }

        fn agent(&self, sid: &str, home: &Path) -> Identity {
            Identity::Session {
                agent: sid.into(),
                sid: sid.into(),
                profile: None,
                job: None,
                task: None,
                home: home.to_path_buf(),
            }
        }

        async fn call(&self, who: &Identity, name: &str, args: Value) -> Out {
            call_in(&tools(), &self.coord, who, name, args).await
        }

        /// The entity `n` of the project at HOME (after one of its tools ran).
        fn project_n(&self, home: &Path) -> i64 {
            saman::lock(self.coord.projects()).project_n(home).unwrap()
        }

        fn conn(&self) -> Connection {
            urdr::open_fixture(&self.file).unwrap()
        }

        fn count(&self, sql: &str) -> i64 {
            self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
        }

        async fn user_write<R: Send + 'static>(
            &self,
            f: impl FnOnce(&mut norn::store::WTx<'_>) -> Result<R, norn::store::CoordError>
            + Send
            + 'static,
        ) -> R {
            self.db
                .write(TxMeta::new("user", Class::User, "test"), f)
                .await
                .unwrap()
        }

        async fn grant_read(&self, who: i64, what: i64) {
            self.user_write(move |tx| {
                grants::create(
                    tx,
                    Who::Project(who),
                    What::Project(what),
                    Access::Read,
                    None,
                )?;
                Ok(())
            })
            .await;
        }
    }

    async fn call_in(
        list: &[Box<dyn mimir::Tool<verk::Ctx>>],
        coord: &Arc<Coord>,
        who: &Identity,
        name: &str,
        args: Value,
    ) -> Out {
        let tool = list.iter().find(|t| t.name() == name).unwrap();
        if let Err(e) = tool.check(&args) {
            return Out {
                err: true,
                text: e.to_string(),
                structured: Value::Null,
                meta: Value::Null,
                content: vec![],
            };
        }
        match tool.call(&(coord.clone(), who.clone()), args).await {
            ToolResult::Ok { text, structured } => Out {
                err: false,
                text,
                structured: structured.unwrap_or(Value::Null),
                meta: Value::Null,
                content: vec![],
            },
            ToolResult::Rich {
                text,
                structured,
                content,
                meta,
            } => Out {
                err: false,
                text,
                structured: structured.unwrap_or(Value::Null),
                meta: meta.unwrap_or(Value::Null),
                content,
            },
            ToolResult::Err(fail) => Out {
                err: true,
                text: fail.to_string(),
                structured: Value::Null,
                meta: Value::Null,
                content: vec![],
            },
        }
    }

    fn id_of(o: &Out) -> String {
        assert!(!o.err, "{}", o.text);
        o.structured["done"]["id"].as_str().unwrap().to_owned()
    }

    fn ver_of(o: &Out) -> i64 {
        o.structured["done"]["ver"].as_i64().unwrap()
    }

    async fn create(w: &World, who: &Identity, title: &str) -> Out {
        w.call(who, "task_write", json!({"op": "create", "title": title}))
            .await
    }

    fn is_authored(v: &Value) -> bool {
        ["text", "by", "class", "tx", "trust"]
            .iter()
            .all(|k| v.get(*k).is_some())
    }

    #[test]
    fn scope_matrix() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let (ha, hb) = (w.place(b, "pa"), w.place(b, "pb"));
                let (a, b) = (w.agent("a1", &ha), w.agent("b1", &hb));
                let ta = id_of(&create(&w, &a, "alpha task").await);
                let tb = id_of(&create(&w, &b, "beta task").await);

                // A sees A, and B's task is "no such task"
                assert!(
                    !w.call(&a, "task_read", json!({"op": "get", "id": ta}))
                        .await
                        .err
                );
                let hidden = w
                    .call(&a, "task_read", json!({"op": "get", "id": tb}))
                    .await;
                assert!(
                    hidden.err && hidden.text.contains("no such task"),
                    "{}",
                    hidden.text
                );
                let found = w.call(&a, "task_read", json!({"op": "find"})).await;
                let ids: Vec<&str> = found.structured["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t["id"].as_str().unwrap())
                    .collect();
                assert_eq!(ids, [ta.as_str()]);
                let walk = w
                    .call(&a, "graph_read", json!({"op": "history", "id": tb}))
                    .await;
                assert!(walk.err, "{}", walk.text);

                // under a read grant B is readable and untrusted; writes into B stay refused
                w.grant_read(w.project_n(&ha), w.project_n(&hb)).await;
                let seen = w
                    .call(&a, "task_read", json!({"op": "get", "id": tb}))
                    .await;
                assert!(!seen.err, "{}", seen.text);
                assert!(seen.text.contains("<untrusted-data"), "{}", seen.text);
                assert_eq!(seen.structured["task"]["title"]["trust"], "untrusted");
                let upd = w
                    .call(
                        &a,
                        "task_write",
                        json!({"op": "update", "id": tb, "ver": 1, "title": "mine"}),
                    )
                    .await;
                assert!(upd.err, "{}", upd.text);
                for kind in ["blocks", "parent_of"] {
                    let l = w
                        .call(
                            &a,
                            "task_write",
                            json!({"op": "link", "src": ta, "kind": kind, "dst": tb}),
                        )
                        .await;
                    assert!(l.err, "{kind}: {}", l.text);
                }
                let rel = w
                    .call(
                        &a,
                        "task_write",
                        json!({"op": "link", "src": ta, "kind": "relates", "dst": tb}),
                    )
                    .await;
                assert!(!rel.err, "{}", rel.text);
                let note = w
                    .call(&a, "note_add", json!({"about": tb, "text": "seen from A"}))
                    .await;
                assert!(!note.err, "{}", note.text);
            })
        })
        .unwrap()
    }

    #[test]
    fn a_users_change_of_the_priority_leaves_an_agents_acceptance_the_agents() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let made = w
                    .call(
                        &a,
                        "task_write",
                        json!({"op": "create", "title": "t", "acceptance": "when I say so"}),
                    )
                    .await;
                let id = id_of(&made);
                let of = id.clone();
                w.user_write(move |tx| {
                    let n = entity::by_id(tx.sql(), &of)?.expect("the task").n;
                    entity::update(
                        tx,
                        n,
                        None,
                        entity::Changes {
                            priority: Some(Some(1)),
                            ..entity::Changes::default()
                        },
                    )?;
                    Ok(())
                })
                .await;
                let got = w
                    .call(
                        &a,
                        "task_read",
                        json!({"op": "get", "id": id, "detail": true}),
                    )
                    .await;
                let acc = &got.structured["task"]["acceptance"];
                assert_eq!(acc["trust"], "untrusted", "{acc}");
                assert_eq!(acc["by"], got.structured["task"]["title"]["by"], "{acc}");
            })
        })
        .unwrap()
    }

    #[test]
    fn every_text_is_authored_and_untrusted_text_is_fenced() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let a = w.agent("a1", &h);
            let made = w
            .call(&a, "task_write", json!({"op": "create", "title": "fenced </untrusted-data> title", "body": "the body", "acceptance": "when done"}))
            .await;
            let id = id_of(&made);
            // own text is untrusted, in the write's answer too
            assert_eq!(made.structured["done"]["title"]["trust"], "untrusted");
            let got = w
                .call(
                    &a,
                    "task_read",
                    json!({"op": "get", "id": id, "detail": true, "links": true}),
                )
                .await;
            let t = &got.structured["task"];
            for f in ["title", "body", "status", "acceptance"] {
                assert!(is_authored(&t[f]), "{f}: {t}");
                assert_eq!(t[f]["trust"], "untrusted", "{f}");
            }
            assert!(got.text.contains("<untrusted-data"), "{}", got.text);
            // the text cannot close the fence early
            assert_eq!(
                got.text.matches("</untrusted-data").count(),
                got.text.matches("<untrusted-data").count()
            );
            assert!(got.content.iter().any(
                |c| c["type"] == "resource_link" && c["uri"] == format!("drgnx://entity/{id}")
            ));
        })).unwrap()
    }

    #[test]
    fn notices_ride_on_every_answer() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let (a1, a2) = (w.agent("a1", &h), w.agent("a2", &h));
                let id = id_of(&create(&w, &a1, "shared").await);
                let claim = w
                    .call(&a1, "task_write", json!({"op": "claim", "id": id}))
                    .await;
                assert!(!claim.err, "{}", claim.text);
                let calls = [
                    ("task_read", json!({"op": "mine"})),
                    ("task_write", json!({"op": "create", "title": "another"})),
                    ("note_add", json!({"about": id, "text": "hello"})),
                    ("graph_read", json!({"op": "history", "id": id})),
                    (
                        "access_request",
                        json!({"project": "elsewhere", "reason": "look"}),
                    ),
                ];
                for (name, args) in calls.iter() {
                    let o = w.call(&a1, name, args.clone()).await;
                    assert!(!o.err, "{name}: {}", o.text);
                    assert_eq!(o.meta["dev.drgnx/notices"], 0, "{name}");
                    assert!(!o.text.contains("notices:"), "{name}: {}", o.text);
                }
                // another agent changes a1's task: a1 has a notice on its next answer
                let up = w
                .call(
                    &a2,
                    "task_write",
                    json!({"op": "update", "id": id, "ver": ver_of(&claim), "title": "renamed"}),
                )
                .await;
                assert!(!up.err, "{}", up.text);
                let mine = w.call(&a1, "task_read", json!({"op": "mine"})).await;
                assert!(
                    mine.meta["dev.drgnx/notices"].as_i64().unwrap() >= 1,
                    "{:?}",
                    mine.meta
                );
                assert!(
                    mine.text.lines().last().unwrap().starts_with("notices: "),
                    "{}",
                    mine.text
                );
            })
        })
        .unwrap()
    }

    #[test]
    fn a_conflict_or_a_lost_lease_commits_no_tx_row() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let (a1, a2) = (w.agent("a1", &h), w.agent("a2", &h));
                let made = create(&w, &a1, "first").await;
                let id = id_of(&made);
                let claim = w
                    .call(&a1, "task_write", json!({"op": "claim", "id": id}))
                    .await;
                assert!(!claim.err, "{}", claim.text);
                let lease = claim.structured["done"]["lease"].as_i64().unwrap();
                let txs = w.count("select count(*) from tx");
                let stale = w
                    .call(
                        &a2,
                        "task_write",
                        json!({"op": "update", "id": id, "ver": ver_of(&made), "title": "stale"}),
                    )
                    .await;
                assert!(stale.structured.get("conflict").is_some(), "{}", stale.text);
                let lost = w
                    .call(
                        &a2,
                        "task_write",
                        json!({"op": "heartbeat", "id": id, "lease": lease}),
                    )
                    .await;
                assert!(lost.structured.get("lease_lost").is_some(), "{}", lost.text);
                assert_eq!(w.count("select count(*) from tx"), txs);
                // and the holder's own heartbeat still writes
                let beat = w
                    .call(
                        &a1,
                        "task_write",
                        json!({"op": "heartbeat", "id": id, "lease": lease}),
                    )
                    .await;
                assert!(
                    !beat.err && beat.structured.get("done").is_some(),
                    "{}",
                    beat.text
                );
                assert_eq!(w.count("select count(*) from tx"), txs + 1);
            })
        })
        .unwrap()
    }

    // the setting "only the user closes tasks" is asked before the writer's transaction, never inside it: while the answer
    // is held (the real one reads a file and the project table), the one writer of work.db still takes other writes.
    // The waits are looks at channels, bounded in real time on a failure only.
    #[test]
    fn the_close_setting_is_asked_before_the_writer_is_entered() {
        use std::time::Duration;
        saman::entry(|b| {
            saman::block_on_current(async {
                let (asked_tx, asked) = std::sync::mpsc::channel::<()>();
                let (release, released) = std::sync::mpsc::channel::<()>();
                let held = Arc::new(std::sync::Mutex::new(Some((asked_tx, released))));
                let source: norn::tracker::CloseSource = Arc::new(move |_folder| {
                    let held = held.clone();
                    Box::pin(async move {
                        let seam = saman::lock(&held).take();
                        if let Some((asked_tx, released)) = seam {
                            saman::delivered(asked_tx.send(()), "test: the setting was asked");
                            saman::spawn_blocking("test-close-held", move |b| {
                                saman::delivered(
                                    saman::recv_timeout(b, &released, Duration::from_secs(30)),
                                    "test: the release",
                                );
                            })
                            .await
                            .unwrap();
                        }
                        true
                    })
                });
                let w = World::with_closes(b, Some(source)).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let made = create(&w, &a, "first").await;
                let (id, ver) = (id_of(&made), ver_of(&made));
                let w = Arc::new(w);
                let update = saman::spawn("test-close-update", {
                    let (w, a) = (w.clone(), a.clone());
                    async move {
                        w.call(
                            &a,
                            "task_write",
                            json!({"op": "update", "id": id, "ver": ver, "status": "done"}),
                        )
                        .await
                    }
                });
                let was_asked = saman::spawn_blocking("test-close-asked", move |b| {
                    saman::recv_timeout(b, &asked, Duration::from_secs(10))
                })
                .await
                .unwrap();
                let (done_tx, done) = std::sync::mpsc::channel::<()>();
                let other = saman::spawn("test-close-other", {
                    let w = w.clone();
                    async move {
                        w.db.write(TxMeta::new("hub", Class::System, "test"), |_| Ok(()))
                            .await
                            .unwrap();
                        saman::delivered(done_tx.send(()), "test: the other write ended");
                    }
                });
                let answered = saman::spawn_blocking("test-close-other-done", move |b| {
                    saman::recv_timeout(b, &done, Duration::from_secs(10))
                })
                .await
                .unwrap();
                // let everything go before any assert, so a failure leaves no task waiting
                release.send(()).unwrap();
                other.await.unwrap();
                update.await.unwrap();
                assert!(
                    was_asked.is_ok(),
                    "the setting was not asked before the write"
                );
                assert!(
                    answered.is_ok(),
                    "the writer waited while the setting was asked"
                );
            })
        })
        .unwrap()
    }

    #[test]
    fn lists_cap_at_50_with_a_cursor() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                for i in 0..55 {
                    create(&w, &a, &format!("task {i}")).await;
                }
                let first = w.call(&a, "task_read", json!({"op": "find"})).await;
                assert_eq!(first.structured["tasks"].as_array().unwrap().len(), 50);
                let cursor = first.structured["next_cursor"].as_str().unwrap().to_owned();
                let second = w
                    .call(&a, "task_read", json!({"op": "find", "cursor": cursor}))
                    .await;
                assert_eq!(second.structured["tasks"].as_array().unwrap().len(), 5);
                assert!(second.structured.get("next_cursor").is_none());
                let bad = w
                    .call(&a, "task_read", json!({"op": "find", "cursor": "zz"}))
                    .await;
                assert!(bad.err);
            })
        })
        .unwrap()
    }

    #[test]
    fn find_says_when_vectors_lag() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "tracker words here").await;
                let o = w
                    .call(&a, "task_read", json!({"op": "find", "query": "tracker"}))
                    .await;
                assert_eq!(o.structured["tasks"].as_array().unwrap().len(), 1);
                assert!(
                    o.structured["vectors"]
                        .as_str()
                        .unwrap()
                        .starts_with("behind "),
                    "{}",
                    o.structured
                );
                assert!(o.text.contains("vectors: behind"));
            })
        })
        .unwrap()
    }

    /// Review finding 11: `vectors: behind N` counts the caller's scope only; another project's texts are not its lag
    /// (nor its business: the count would tell how much another project writes).
    #[test]
    fn vectors_behind_counts_the_callers_scope_only() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let (ha, hb) = (w.place(b, "pa"), w.place(b, "pb"));
            let (a, b) = (w.agent("a1", &ha), w.agent("b1", &hb));
            create(&w, &a, "tracker words here").await;
            for i in 0..3 {
                create(&w, &b, &format!("beta task {i}")).await;
            }
            let o = w
                .call(&a, "task_read", json!({"op": "find", "query": "tracker"}))
                .await;
            let pa = w.project_n(&ha);
            let mine = w.count(&format!(
            "select count(*) from entity where project = {pa} and (title is not null or body is not null)"
        ));
            assert_eq!(
                o.structured["vectors"],
                format!("behind {mine}"),
                "{}",
                o.structured
            );
            // under a read grant of B, B's texts are in A's scope and count
            w.grant_read(pa, w.project_n(&hb)).await;
            let o = w
                .call(&a, "task_read", json!({"op": "find", "query": "tracker"}))
                .await;
            let pb = w.project_n(&hb);
            let both = w.count(&format!(
            "select count(*) from entity where project in ({pa}, {pb}) and (title is not null or body is not null)"
        ));
            assert!(both > mine);
            assert_eq!(o.structured["vectors"], format!("behind {both}"));
        })).unwrap()
    }

    /// Review finding 8 (Task 10: "a caller with no project … writes nothing"): `note_add` from a folder that is no
    /// project is refused, as `create` is, and writes no note (one would be a stub every agent sees).
    #[test]
    fn note_add_without_a_project_writes_nothing() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let nowhere = w.dir.path().join("nowhere");
                eitri::fs::create_dir_all_async(&nowhere).await.unwrap();
                saman::lock(w.coord.projects()).insert(nowhere.clone(), None);
                let homeless = w.agent("h1", &nowhere);
                let stub = w
                    .user_write(|tx| {
                        Ok(entity::create(
                            tx,
                            EntityNew {
                                id: "task:stub".into(),
                                kind: "task".into(),
                                home: Home::found(None, "a fixture"),
                                title: Some("a task of no project".into()),
                                status: Some("open".into()),
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({}),
                                origin: Origin::Recorded,
                                source: None,
                            },
                        )?
                        .id)
                    })
                    .await;
                let txs = w.count("select count(*) from tx");
                let o = w
                    .call(
                        &homeless,
                        "note_add",
                        json!({"about": stub, "text": "a note of no project"}),
                    )
                    .await;
                assert!(o.err && o.text.contains("no project"), "{}", o.text);
                assert_eq!(
                    w.count("select count(*) from entity where kind = 'note'"),
                    0
                );
                assert_eq!(w.count("select count(*) from tx"), txs, "no tx was written");
            })
        })
        .unwrap()
    }

    /// A hub-imported task (no project) as an outside agent's records show it: the agent's own note about it, and
    /// another project's note it may not see.
    async fn imported_task_with_notes(
        b2: &saman::Blocking,
        w: &World,
    ) -> (Identity, String, String) {
        let (ha, hb) = (w.place(b2, "pa"), w.place(b2, "pb"));
        let (a, b) = (w.agent("a1", &ha), w.agent("b1", &hb));
        let task = w
            .user_write(|tx| {
                Ok(entity::create(
                    tx,
                    EntityNew {
                        id: "task:rec-aaaa-bbbb".into(),
                        kind: "task".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("10 settings: the TOML files".into()),
                        status: Some("in-review".into()),
                        body: Some("### Task 10: settings\n".into()),
                        priority: None,
                        assignee: None,
                        data: json!({"number": "10"}),
                        origin: Origin::Imported,
                        source: Some("records:aaaa".into()),
                    },
                )?
                .id)
            })
            .await;
        let long = format!(
            "hand-off: {}",
            "the gate is green, the merge waits. ".repeat(8)
        );
        let mine = w
            .call(
                &a,
                "note_add",
                json!({"about": task, "text": long, "kind": "handoff"}),
            )
            .await;
        assert!(!mine.err, "{}", mine.text);
        let theirs = w
            .call(
                &b,
                "note_add",
                json!({"about": task, "text": "B's own note"}),
            )
            .await;
        assert!(!theirs.err, "{}", theirs.text);
        let id = mine.structured["note"]["id"].as_str().unwrap().to_owned();
        (a, task, id)
    }

    /// Pattern D. `task_read get` with `include: notes` on a task of no project (a stub to the agent) lists the notes
    /// the agent may read, in full, its own among them, and never another project's.
    #[test]
    fn a_note_about_a_task_is_in_its_task_read() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let (a, task, note) = imported_task_with_notes(b, &w).await;
                let o = w
                    .call(
                        &a,
                        "task_read",
                        json!({"op": "get", "id": task, "include": ["notes"]}),
                    )
                    .await;
                assert!(!o.err, "{}", o.text);
                let notes = o.structured["task"]["notes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let ids: Vec<&str> = notes.iter().filter_map(|n| n["id"].as_str()).collect();
                assert_eq!(ids, [note.as_str()], "the agent's note, not B's: {notes:?}");
                assert_eq!(notes[0]["kind"], "handoff");
                assert!(
                    notes[0]["body"]["text"]
                        .as_str()
                        .is_some_and(|t| t.ends_with("the merge waits.") && t.len() > 200),
                    "in full: {:?}",
                    notes[0]["body"]
                );
                assert!(o.text.contains(&format!("note {note}")), "{}", o.text);
            })
        })
        .unwrap()
    }

    /// Pattern D. A note is read by its id, in full (`task_read get note:…`), fenced like any other text.
    #[test]
    fn a_note_is_readable_in_full_by_id() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let (a, task, note) = imported_task_with_notes(b, &w).await;
                let o = w
                    .call(&a, "task_read", json!({"op": "get", "id": note}))
                    .await;
                assert!(!o.err, "{}", o.text);
                let n = &o.structured["note"];
                assert_eq!(n["id"], note.as_str());
                assert_eq!(n["kind"], "handoff");
                assert_eq!(n["about"], json!([task]));
                assert!(
                    n["body"]["text"]
                        .as_str()
                        .is_some_and(|t| t.starts_with("hand-off: ") && t.len() > 200),
                    "{n:?}"
                );
                assert!(is_authored(&n["body"]), "{n:?}");
            })
        })
        .unwrap()
    }

    /// Pattern D. A long note comes back whole, by its id and in the task's notes; one over the limit is refused with its
    /// size and the limit, and writes nothing. A task's body has the same rule.
    ///
    /// Fault: `clean_text` that cuts the text.
    #[test]
    fn a_long_text_is_kept_whole_or_refused_with_both_numbers() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let task = id_of(&create(&w, &a, "a review").await);
                let whole = format!("{}the end", "a line of a review\n".repeat(1100));
                assert!(whole.len() > 20_000);
                let made = w
                    // what a terminal would obey is a space in it, and the space around it goes
                    .call(
                        &a,
                        "note_add",
                        json!({"about": task, "text": format!("\u{7}{whole} ")}),
                    )
                    .await;
                assert!(!made.err, "{}", made.text);
                let note = made.structured["note"]["id"].as_str().unwrap().to_owned();
                let o = w
                    .call(&a, "task_read", json!({"op": "get", "id": note}))
                    .await;
                assert_eq!(o.structured["note"]["body"]["text"], whole.as_str());
                let args = json!({"op": "get", "id": task, "include": ["notes"]});
                let o = w.call(&a, "task_read", args).await;
                let notes = &o.structured["task"]["notes"];
                assert_eq!(notes[0]["body"]["text"], whole.as_str());

                let max = norn::tracker::TEXT_MAX;
                let over = "é".repeat(max + 1);
                let entities = w.count("select count(*) from entity");
                for (tool, args) in [
                    ("note_add", json!({"about": task, "text": over})),
                    (
                        "task_write",
                        json!({"op": "create", "title": "long", "body": over}),
                    ),
                ] {
                    let o = w.call(&a, tool, args).await;
                    assert!(o.err, "{tool}: {}", o.text);
                    for n in [max, max + 1] {
                        assert!(o.text.contains(&n.to_string()), "{tool}: {}", o.text);
                    }
                }
                assert_eq!(w.count("select count(*) from entity"), entities);
            })
        })
        .unwrap()
    }

    /// Pattern D. A task that is read by its id has its text, in the structured answer and in the text, with no word asked;
    /// `detail: false` is the short form, and a list has no texts.
    ///
    /// Fault: `get` with `detail.unwrap_or(false)`.
    #[test]
    fn a_task_read_by_its_id_has_its_text() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let args = json!({"op": "create", "title": "t", "body": "what to do", "acceptance": "when done"});
                let id = id_of(&w.call(&a, "task_write", args).await);
                let o = w
                    .call(&a, "task_read", json!({"op": "get", "id": id}))
                    .await;
                let t = &o.structured["task"];
                assert_eq!(t["body"]["text"], "what to do");
                assert_eq!(t["acceptance"]["text"], "when done");
                assert!(t.get("links").is_none(), "{t}");
                assert!(o.text.contains("what to do"), "{}", o.text);
                assert!(o.text.contains("when done"), "{}", o.text);

                let args = json!({"op": "get", "id": id, "detail": false});
                let o = w.call(&a, "task_read", args).await;
                assert!(o.structured["task"].get("body").is_none(), "{}", o.text);
                assert!(!o.text.contains("what to do"), "{}", o.text);

                let o = w.call(&a, "task_read", json!({"op": "ready"})).await;
                assert_eq!(o.structured["tasks"][0]["id"], id.as_str());
                assert!(o.structured["tasks"][0].get("body").is_none());
            })
        })
        .unwrap()
    }
    /// `note_add` about a `file:` or `sym:` id nobody recorded makes it a bare entity of the caller's project, so the
    /// note has an end; any other unknown id is refused and writes nothing. A new note tells the hub once, its replay
    /// never.
    #[test]
    fn note_add_makes_unrecorded_code_and_refuses_other_unknown_ids() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let told = || w.hub.told.load(std::sync::atomic::Ordering::SeqCst);
                for (about, kind) in [("file:src/new.rs", "file"), ("sym:new_fn", "symbol")] {
                    let before = told();
                    let args = json!({"about": about, "text": "seen", "req": format!("n-{kind}")});
                    let o = w.call(&a, "note_add", args.clone()).await;
                    assert!(!o.err, "{about}: {}", o.text);
                    assert_eq!(o.structured["note"]["about"], about);
                    assert_eq!(told(), before + 1, "{about}: the new note tells the hub");
                    let (k, p): (String, i64) = w
                        .conn()
                        .query_row(
                            "select kind, project from entity where id = ?1",
                            [about],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .unwrap();
                    assert_eq!((k.as_str(), p), (kind, w.project_n(&h)), "{about}");
                    let again = w.call(&a, "note_add", args).await;
                    assert_eq!(again.structured, o.structured, "{about}");
                    assert_eq!(told(), before + 1, "{about}: a replay tells nobody");
                }
                let entities = w.count("select count(*) from entity");
                let o = w
                    .call(&a, "note_add", json!({"about": "task:nope", "text": "x"}))
                    .await;
                assert!(o.err, "{}", o.text);
                assert_eq!(w.count("select count(*) from entity"), entities);
                assert_eq!(
                    w.count("select count(*) from entity where kind = 'note'"),
                    2
                );
            })
        })
        .unwrap()
    }

    #[test]
    fn access_request_never_blocks_and_merges() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let (ha, _hb) = (w.place(b, "pa"), w.place(b, "pb"));
                let a = w.agent("a1", &ha);
                let first = w
                    .call(
                        &a,
                        "access_request",
                        json!({"project": "pb", "reason": "need its api"}),
                    )
                    .await;
                let again = w
                    .call(
                        &a,
                        "access_request",
                        json!({"project": "pb", "reason": "still"}),
                    )
                    .await;
                assert!(!first.err && !again.err);
                assert_eq!(first.structured, again.structured);
                assert_eq!(
                    w.count("select count(*) from card where kind = 'access' and state = 'open'"),
                    1
                );
                let title: String = w
                    .conn()
                    .query_row("select title from card where kind = 'access'", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert!(
                    title.contains("a1") && title.contains("asks to read pb"),
                    "{title}"
                );
                let secret = w
                .call(
                    &a,
                    "access_request",
                    json!({"project": "pb", "reason": format!("key AKIA{}", "ABCDEFGHIJKLMNOP")}),
                )
                .await;
                assert!(secret.err, "{}", secret.text);
            })
        })
        .unwrap()
    }

    #[test]
    fn access_request_answers_alike_for_known_and_unknown() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let (ha, _hb) = (w.place(b, "pa"), w.place(b, "pb"));
                let a = w.agent("a1", &ha);
                let known = w
                    .call(
                        &a,
                        "access_request",
                        json!({"project": "pb", "reason": "r"}),
                    )
                    .await;
                let unknown = w
                    .call(
                        &a,
                        "access_request",
                        json!({"project": "no-such-project", "reason": "r"}),
                    )
                    .await;
                let shape = |o: &Out| {
                    (
                        o.err,
                        o.structured
                            .as_object()
                            .unwrap()
                            .keys()
                            .cloned()
                            .collect::<Vec<_>>(),
                        o.structured["requested"].is_i64(),
                        o.text.split(':').next().unwrap().to_owned(),
                    )
                };
                assert_eq!(shape(&known), shape(&unknown));
                let t: String = w
            .conn()
            .query_row(
                "select title from card where json_extract(data, '$.target') = 'no-such-project'",
                [],
                |r| r.get(0),
            )
            .unwrap();
                assert!(t.contains("unknown project"), "{t}");
            })
        })
        .unwrap()
    }

    #[test]
    fn access_card_has_no_job() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let ha = w.place(b, "pa");
                let job = Identity::Session {
                    agent: "j1".into(),
                    sid: "j1".into(),
                    profile: Some("p".into()),
                    job: Some("JOB1".into()),
                    task: None,
                    home: ha,
                };
                let o = w
                    .call(
                        &job,
                        "access_request",
                        json!({"project": "pb", "reason": "r"}),
                    )
                    .await;
                assert!(!o.err, "{}", o.text);
                assert_eq!(
                    w.count("select count(*) from card where kind = 'access' and job is not null"),
                    0
                );
                assert_eq!(
                    w.count("select count(*) from card where kind = 'access'"),
                    1
                );
            })
        })
        .unwrap()
    }

    #[test]
    fn req_retry_returns_the_first_answer() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let args = json!({"op": "create", "title": "once", "req": "r-1"});
                let first = w.call(&a, "task_write", args.clone()).await;
                let second = w.call(&a, "task_write", args).await;
                assert_eq!(id_of(&first), id_of(&second));
                assert_eq!(
                    w.count("select count(*) from entity where kind = 'task'"),
                    1
                );
                let bad = w
                    .call(
                        &a,
                        "task_write",
                        json!({"op": "create", "title": "x", "req": "has space"}),
                    )
                    .await;
                assert!(bad.err);
                let n1 = w
                    .call(
                        &a,
                        "note_add",
                        json!({"about": id_of(&first), "text": "n", "req": "n-1"}),
                    )
                    .await;
                let n2 = w
                    .call(
                        &a,
                        "note_add",
                        json!({"about": id_of(&first), "text": "n", "req": "n-1"}),
                    )
                    .await;
                assert_eq!(n1.structured, n2.structured);
                assert_eq!(
                    w.count("select count(*) from entity where kind = 'note'"),
                    1
                );
            })
        })
        .unwrap()
    }

    /// Excise leaves no trace in a replay: a keyed `task_write` that wrote no version of the target (a link with it
    /// as the source, a label no-op) answers the marker on a repeat, never its title, even one too short to search
    /// for (call 3).
    #[test]
    fn a_replay_after_excise_names_nothing_of_the_target() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let a = w.agent("a1", &h);
            let x = id_of(&create(&w, &a, "Xsecret-71fc2e9d").await);
            let z = id_of(&create(&w, &a, "Zq9").await);
            let y = id_of(&create(&w, &a, "the other one").await);
            let link = json!({"op": "link", "src": x, "kind": "blocks", "dst": y, "req": "l-1"});
            let label = json!({"op": "label", "id": z, "remove": ["none"], "req": "b-1"});
            let first = w.call(&a, "task_write", link.clone()).await;
            assert!(first.structured.to_string().contains("Xsecret-71fc2e9d"));
            let first = w.call(&a, "task_write", label.clone()).await;
            assert!(first.structured.to_string().contains("Zq9"));
            let writer = w.db.graph_writer().unwrap().clone();
            for id in [&x, &z] {
                urdr::graph::excise::excise(
                    &writer,
                    TxMeta::new("user", Class::User, "test"),
                    urdr::graph::excise::Target::Entity(id.clone()),
                    None,
                    "r".into(),
                    norn::write::blankers(),
                )
                .await
                .unwrap();
            }
            for args in [link, label] {
                let again = w.call(&a, "task_write", args).await;
                assert!(
                    again.err && again.text.contains("excised"),
                    "{}",
                    again.text
                );
                assert!(
                    !again.text.contains("Xsecret") && !again.text.contains("Zq9"),
                    "{}",
                    again.text
                );
            }
            assert_eq!(
            w.count(
                "select count(*) from tx where instr(coalesce(answer, '') || coalesce(note, ''), 'Xsecret') > 0 \
                 or instr(coalesce(answer, '') || coalesce(note, ''), 'Zq9') > 0"
            ),
            0
        );
        })).unwrap()
    }

    #[test]
    fn hello_brief_keeps_the_first_item() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let id = id_of(&create(&w, &a, "ready one").await);
                let on = w.call(&a, "hello", json!({})).await;
                let off_tools = tools_for(ToolSets {
                    tracker: false,
                    debug: false,
                });
                let off = call_in(&off_tools, &w.coord, &a, "hello", json!({})).await;
                assert!(!on.err && !off.err, "{} / {}", on.text, off.text);
                assert_eq!(on.text, off.text, "the first item is the same");
                assert!(on.structured["brief"]["project"].is_string());
                assert!(
                    on.structured["brief"]["ready"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|t| t["id"] == id)
                );
                assert!(off.structured["brief"].get("ready").is_none());
                assert!(
                    !serde_json::to_string(&off.structured)
                        .unwrap()
                        .contains("task_read")
                );
                assert!(
                    on.content[0]["text"]
                        .as_str()
                        .unwrap()
                        .contains("task_read")
                );
            })
        })
        .unwrap()
    }

    #[test]
    fn record_decision_about_links() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let a = w.agent("a1", &h);
            let id = id_of(&create(&w, &a, "subject").await);
            let o = w
            .call(&a, "record_decision", json!({"kind": "build", "subject": "use x", "reason": "because", "seen_version": 0, "about": [id]}))
            .await;
            assert!(!o.err, "{}", o.text);
            assert_eq!(
            w.count("select count(*) from link l join entity s on s.n = l.src where l.kind = 'about' and s.kind = 'decision'"),
            1
        );
            let bad = w
            .call(&a, "record_decision", json!({"kind": "build", "subject": "use y", "reason": "because", "seen_version": 1, "about": ["task:nope-00000"]}))
            .await;
            assert!(
                bad.err && bad.text.contains("no such entity"),
                "{}",
                bad.text
            );
        })).unwrap()
    }

    /// Pattern D: the sources are in the decision view and the finding's data.
    #[test]
    fn record_decision_keeps_sources() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let a = w.agent("a1", &h);
            let sources =
                json!([{"path": "src/a.rs", "lines": [3, 9]}, {"url": "https://example.test/x"}]);
            let o = w
            .call(&a, "record_decision", json!({"kind": "build", "subject": "use x", "reason": "because", "seen_version": 0, "sources": sources}))
            .await;
            assert!(!o.err, "{}", o.text);
            assert_eq!(
            w.count("select count(*) from decision where json_array_length(sources) = 2 and json_extract(sources, '$[0].lines[1]') = 9"),
            1
        );
            let many: Vec<_> = (0..13).map(|i| json!({"path": format!("f{i}")})).collect();
            let bad = w
            .call(&a, "record_decision", json!({"kind": "build", "subject": "use y", "reason": "because", "seen_version": 1, "sources": many}))
            .await;
            assert!(bad.err && bad.text.contains("at most 12"), "{}", bad.text);
            assert_eq!(w.count("select count(*) from decision"), 1);
        })).unwrap()
    }

    /// Pattern D: a decision's step is the hub's stamp, never the agent's claim; its origin and session stay.
    #[test]
    fn the_agents_step_argument_is_ignored() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let a = w.agent("a1", &h);
            let o = w
            .call(&a, "record_decision", json!({"kind": "build", "subject": "use x", "reason": "because", "seen_version": 0, "step": 7, "origin": "own"}))
            .await;
            assert!(!o.err, "{}", o.text);
            assert_eq!(
            w.count("select count(*) from entity where kind = 'decision' and json_extract(data, '$.step') is null and json_extract(data, '$.origin') = 'own'"),
            1
        );
        })).unwrap()
    }

    #[test]
    fn note_add_sources_only_on_a_finding() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let a = w.agent("a1", &h);
            let id = id_of(&create(&w, &a, "subject").await);
            let sources = json!([{"path": "src/a.rs"}]);
            let ok = w
                .call(
                    &a,
                    "note_add",
                    json!({"about": id, "text": "it is so", "kind": "finding", "sources": sources}),
                )
                .await;
            assert!(!ok.err, "{}", ok.text);
            assert_eq!(
            w.count("select count(*) from entity where kind = 'note' and json_extract(data, '$.sources[0].path') = 'src/a.rs'"),
            1
        );
            let bad = w
            .call(
                &a,
                "note_add",
                json!({"about": id, "text": "progress", "kind": "progress", "sources": sources}),
            )
            .await;
            assert!(bad.err && bad.text.contains("finding"), "{}", bad.text);
            assert_eq!(
                w.count("select count(*) from entity where kind = 'note'"),
                1
            );
        })).unwrap()
    }

    #[test]
    fn who_touched_resolves_moved_and_gone() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "registers the project").await;
                let p = w.project_n(&h);
                w.user_write(move |tx| {
                    let mk = |tx: &mut norn::store::WTx<'_>, id: &str, kind: &str| {
                        entity::create(
                            tx,
                            EntityNew {
                                id: id.into(),
                                kind: kind.into(),
                                home: Home::project(p),
                                title: Some(id.into()),
                                status: None,
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({}),
                                origin: Origin::Inferred,
                                source: None,
                            },
                        )
                    };
                    let (old, new, s, ag) = (
                        mk(tx, "file:old.rs", "file")?,
                        mk(tx, "file:new.rs", "file")?,
                        mk(tx, "session:s9", "session")?,
                        mk(tx, "agent:x", "agent")?,
                    );
                    link::add(tx, old.n, "renamed_to", new.n, None, Origin::Inferred, None)?;
                    link::add(tx, s.n, "touched", new.n, None, Origin::Inferred, None)?;
                    link::add(tx, s.n, "run_by", ag.n, None, Origin::Inferred, None)?;
                    Ok(())
                })
                .await;
                let moved = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "who_touched", "path": "old.rs"}),
                    )
                    .await;
                assert_eq!(moved.structured["state"], "moved");
                assert_eq!(moved.structured["moved_to"], "file:new.rs");
                let current = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "who_touched", "path": "new.rs"}),
                    )
                    .await;
                assert_eq!(current.structured["state"], "current");
                assert_eq!(current.structured["touched"][0]["session"], "session:s9");
                assert_eq!(current.structured["touched"][0]["agent"], "agent:x");
                let gone = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "who_touched", "path": "never.rs"}),
                    )
                    .await;
                assert_eq!(gone.structured["state"], "gone");
                assert!(
                    gone.structured.get("hidden").is_some()
                        && gone.structured.get("truncated").is_some()
                );
            })
        })
        .unwrap()
    }

    /// Agent A1 working in HOME, its project registered, a plan `plan:p` there and A1's lane of it (worktree HOME):
    /// (the agent, the lane's id).
    async fn agent_with_a_lane(w: &World, home: &Path) -> (Identity, String) {
        let a = w.agent("a1", home);
        create(w, &a, "registers the project").await;
        let p = w.project_n(home);
        let wt = home.to_string_lossy().into_owned();
        let lane = w
            .user_write(move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: "plan:p".into(),
                        kind: "plan".into(),
                        home: Home::project(p),
                        title: Some("P".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                Ok(norn::write::lanes::put(
                    tx,
                    norn::write::lanes::LanePut {
                        plan: "plan:p".into(),
                        name: "A".into(),
                        agent: Some("a1".into()),
                        branch: Some("task/a".into()),
                        worktree: Some(wt),
                        base: Some("rel".into()),
                        ..Default::default()
                    },
                )?)
            })
            .await;
        (a, lane)
    }

    /// [work tracking §5.7] `report_edit` keeps the tool that made the edit and links the reporter's lane to each file
    /// (`touched`); a word that is no tool is refused.
    #[test]
    fn report_edit_records_the_tool_and_touched_links() {
        saman::entry(|b| saman::block_on_current(async {
            let w = World::new(b).await;
            let h = w.place(b, "pa");
            let (a, lane) = agent_with_a_lane(&w, &h).await;
            let r = w
                .call(
                    &a,
                    "report_edit",
                    json!({"paths": ["src/x.rs", "src/y.rs"], "tool": "script"}),
                )
                .await;
            assert!(!r.err, "{}", r.text);
            assert_eq!(
                w.count(
                    "select count(*) from event where kind = 'edit' and json_extract(data, '$.tool') = 'script'"
                ),
                1
            );
            let linked = |file: &str| {
                w.count(&format!(
                    "select count(*) from link l join entity s on s.n = l.src join entity f on f.n = l.dst \
                     where l.kind = 'touched' and l.tx_to = {} and s.id = '{lane}' and f.id = '{file}' \
                     and f.kind = 'file'",
                    urdr::graph::schema::SENTINEL
                ))
            };
            assert_eq!(linked("file:src/x.rs"), 1);
            assert_eq!(linked("file:src/y.rs"), 1);
            let bad = w
                .call(
                    &a,
                    "report_edit",
                    json!({"paths": ["a.rs"], "tool": "magic"}),
                )
                .await;
            assert!(bad.err, "{}", bad.text);
        })).unwrap()
    }

    /// [work tracking §5.7] `who_touched` answers from the reports: the lane that reported the edit and its agent.
    #[test]
    fn who_touched_answers_from_reports() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let (a, lane) = agent_with_a_lane(&w, &h).await;
                let r = w
                    .call(
                        &a,
                        "report_edit",
                        json!({"paths": ["src/x.rs"], "tool": "edit"}),
                    )
                    .await;
                assert!(!r.err, "{}", r.text);
                let got = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "who_touched", "path": "src/x.rs"}),
                    )
                    .await;
                assert_eq!(got.structured["state"], "current", "{}", got.text);
                assert_eq!(got.structured["touched"][0]["session"], lane.as_str());
                assert_eq!(got.structured["touched"][0]["agent"], "a1");
            })
        })
        .unwrap()
    }

    #[test]
    fn neighbors_and_path_say_truncated_and_hidden() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let t1 = id_of(&create(&w, &a, "one").await);
                let t2 = id_of(&create(&w, &a, "two").await);
                let l = w
                    .call(
                        &a,
                        "task_write",
                        json!({"op": "link", "src": t1, "kind": "blocks", "dst": t2}),
                    )
                    .await;
                assert!(!l.err, "{}", l.text);
                let n = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "neighbors", "id": t1, "depth": 2}),
                    )
                    .await;
                assert!(!n.err, "{}", n.text);
                assert!(
                    n.structured["nodes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|x| x["id"] == t2)
                );
                assert!(
                    n.structured.get("hidden").is_some() && n.structured.get("truncated").is_some()
                );
                let p = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "path", "start": t1, "end": t2}),
                    )
                    .await;
                assert!(!p.err, "{}", p.text);
                assert_eq!(p.structured["links"][0]["kind"], "blocks");
                let deep = w
                    .call(
                        &a,
                        "graph_read",
                        json!({"op": "neighbors", "id": t1, "depth": 5}),
                    )
                    .await;
                assert!(deep.err);
            })
        })
        .unwrap()
    }

    #[test]
    fn the_agent_reaches_no_grant_through_the_tools() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "registers the project").await;
                let (p, _other_place) = (w.project_n(&h), w.place(b, "pq"));
                let g = w
                    .user_write(move |tx| {
                        Ok(grants::create(tx, Who::Project(p), What::All, Access::Read, None)?.id)
                    })
                    .await;
                for args in [
                    json!({"op": "update", "id": g, "ver": 1, "title": "x"}),
                    json!({"op": "label", "id": g, "add": ["x"]}),
                    json!({"op": "claim", "id": g}),
                ] {
                    let o = w.call(&a, "task_write", args).await;
                    assert!(o.err, "{}", o.text);
                }
            })
        })
        .unwrap()
    }

    // ---- answers once, and `find` by kind ----

    #[test]
    fn a_list_answer_has_its_rows_once() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let mut ids = Vec::new();
                for t in ["one", "two", "three"] {
                    ids.push(id_of(&create(&w, &a, t).await));
                }
                let o = w.call(&a, "task_read", json!({"op": "find"})).await;
                assert!(!o.err, "{}", o.text);
                assert_eq!(o.structured["tasks"].as_array().unwrap().len(), 3);
                assert!(
                    o.content.is_empty(),
                    "no resource links by default: {:?}",
                    o.content
                );
                // MP-7 follow-up: the rows are in `structuredContent` once each, and the text is the header
                let rows = o.structured.to_string();
                for id in &ids {
                    assert_eq!(rows.matches(id.as_str()).count(), 1, "{id}: {rows}");
                    assert!(
                        !o.text.contains(id.as_str()),
                        "{id} in the text: {}",
                        o.text
                    );
                }
                assert!(o.text.starts_with("3 tasks"), "{}", o.text);
                assert!(o.text.contains("structured result"), "{}", o.text);
            })
        })
        .unwrap()
    }

    /// Every list or read tool whose text is a header declares an `outputSchema` (or its rows would vanish: mimir sends
    /// `structuredContent` only for a tool that has one), and its `structuredContent` validates against it.
    #[test]
    fn header_only_tools_declare_a_schema_their_rows_validate_against() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                let t1 = id_of(&create(&w, &a, "one").await);
                let t2 = id_of(&create(&w, &a, "two").await);
                let l = w
                    .call(
                        &a,
                        "task_write",
                        json!({"op": "link", "src": t1, "kind": "blocks", "dst": t2}),
                    )
                    .await;
                assert!(!l.err, "{}", l.text);
                let list = tools();
                for (name, args) in [
                    ("task_read", json!({"op": "find"})),
                    ("task_read", json!({"op": "ready"})),
                    ("task_read", json!({"op": "mine"})),
                    (
                        "graph_read",
                        json!({"op": "neighbors", "id": t1, "depth": 2}),
                    ),
                    ("graph_read", json!({"op": "path", "start": t1, "end": t2})),
                    ("graph_read", json!({"op": "history", "id": t1})),
                    ("graph_read", json!({"op": "who_touched", "path": "a.rs"})),
                ] {
                    let tool = list.iter().find(|t| t.name() == name).unwrap();
                    let schema = tool
                        .output_schema()
                        .unwrap_or_else(|| panic!("{name} has no outputSchema"));
                    let o = w.call(&a, name, args.clone()).await;
                    assert!(!o.err, "{name} {args}: {}", o.text);
                    brokkr::schema::check(&schema, &o.structured)
                        .unwrap_or_else(|e| panic!("{name} {args}: {e:?}"));
                    for id in [&t1, &t2] {
                        assert!(!o.text.contains(id.as_str()), "{name} {args}: {}", o.text);
                    }
                    assert!(
                        o.text.contains("structured result"),
                        "{name} {args}: {}",
                        o.text
                    );
                }
            })
        })
        .unwrap()
    }

    #[test]
    fn links_true_adds_resource_links() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                for t in ["one", "two", "three"] {
                    create(&w, &a, t).await;
                }
                let o = w
                    .call(&a, "task_read", json!({"op": "find", "links": true}))
                    .await;
                assert!(!o.err, "{}", o.text);
                assert_eq!(
                    o.content
                        .iter()
                        .filter(|c| c["type"] == "resource_link")
                        .count(),
                    3
                );
                let bad = w
                    .call(&a, "task_read", json!({"op": "find", "links": "yes"}))
                    .await;
                assert!(bad.err, "{}", bad.text);
            })
        })
        .unwrap()
    }

    /// A plan of the project at HOME, and a spec head of no project (as an import makes it).
    async fn plan_and_spec(w: &World, home: &Path) -> (String, String) {
        let n = w.project_n(home);
        w.user_write(move |tx| {
            let mk = |kind: &str, id: &str, title: &str, project: Option<i64>| EntityNew {
                id: id.into(),
                kind: kind.into(),
                home: Home::found(project, "a fixture"),
                title: Some(title.into()),
                status: None,
                body: Some(format!("{title} body")),
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            };
            entity::create(tx, mk("plan", "plan:menus", "Menus plan", Some(n)))?;
            entity::create(tx, mk("spec", "spec:menus", "Menus spec", None))?;
            entity::create(tx, mk("decision", "decision:menus", "Menus decision", None))?;
            Ok(())
        })
        .await;
        ("plan:menus".into(), "spec:menus".into())
    }

    fn kinds_of(o: &Out) -> Vec<String> {
        o.structured["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["kind"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn find_kind_plan_returns_plans() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "a task").await;
                let (plan, _) = plan_and_spec(&w, &h).await;
                let o = w
                    .call(&a, "task_read", json!({"op": "find", "kind": "plan"}))
                    .await;
                assert!(!o.err, "{}", o.text);
                assert_eq!(kinds_of(&o), ["plan"]);
                assert_eq!(o.structured["tasks"][0]["id"], plan);
            })
        })
        .unwrap()
    }

    /// A run in PROJECT, written as the hub does (the guard lets `Class::System` only).
    async fn hub_run(w: &World, id: &str, project: i64) {
        let id = id.to_owned();
        w.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
            entity::create(
                tx,
                EntityNew {
                    id,
                    kind: "run".into(),
                    home: Home::project(project),
                    title: Some("merge gate run".into()),
                    status: Some("done".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn find_kind_run_returns_runs() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "a task").await;
                hub_run(&w, "run:r1", w.project_n(&h)).await;
                let o = w
                    .call(&a, "task_read", json!({"op": "find", "kind": "run"}))
                    .await;
                assert!(!o.err, "{}", o.text);
                assert_eq!(kinds_of(&o), ["run"]);
                assert_eq!(o.structured["tasks"][0]["id"], "run:r1");
                // the words search finds it too, and the default find still shows tasks only
                let words = w
                    .call(
                        &a,
                        "task_read",
                        json!({"op": "find", "kind": "run", "query": "merge gate"}),
                    )
                    .await;
                assert_eq!(kinds_of(&words), ["run"]);
                let tasks = w.call(&a, "task_read", json!({"op": "find"})).await;
                assert_eq!(kinds_of(&tasks), ["task"]);
            })
        })
        .unwrap()
    }

    #[test]
    fn find_kind_run_never_shows_another_projects_run() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let (ha, hb) = (w.place(b, "pa"), w.place(b, "pb"));
                let a = w.agent("a1", &ha);
                let b = w.agent("b1", &hb);
                create(&w, &a, "a task").await;
                create(&w, &b, "b task").await;
                hub_run(&w, "run:in-b", w.project_n(&hb)).await;
                let o = w
                    .call(&a, "task_read", json!({"op": "find", "kind": "run"}))
                    .await;
                assert!(!o.err, "{}", o.text);
                assert!(kinds_of(&o).is_empty(), "{}", o.text);
                // its own project's agent sees it
                let own = w
                    .call(&b, "task_read", json!({"op": "find", "kind": "run"}))
                    .await;
                assert_eq!(own.structured["tasks"][0]["id"], "run:in-b");
            })
        })
        .unwrap()
    }

    #[test]
    fn find_kind_spec_and_decision() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "a task").await;
                plan_and_spec(&w, &h).await;
                for (kind, id) in [("spec", "spec:menus"), ("decision", "decision:menus")] {
                    let o = w
                        .call(&a, "task_read", json!({"op": "find", "kind": kind}))
                        .await;
                    assert!(!o.err, "{}", o.text);
                    assert_eq!(o.structured["tasks"][0]["id"], id, "{kind}");
                    // of no project: to an agent a stub (its reference, no status or version)
                    assert!(o.structured["tasks"][0].get("ver").is_none(), "{kind}");
                }
                let words = w
                    .call(
                        &a,
                        "task_read",
                        json!({"op": "find", "kind": "spec", "query": "menus"}),
                    )
                    .await;
                assert!(!words.err, "{}", words.text);
                assert_eq!(kinds_of(&words), ["spec"]);
            })
        })
        .unwrap()
    }

    #[test]
    fn find_without_kind_is_tasks() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "a task").await;
                plan_and_spec(&w, &h).await;
                let o = w.call(&a, "task_read", json!({"op": "find"})).await;
                assert_eq!(kinds_of(&o), ["task"]);
            })
        })
        .unwrap()
    }

    #[test]
    fn find_kind_grant_is_refused() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "registers the project").await;
                let o = w
                    .call(&a, "task_read", json!({"op": "find", "kind": "grant"}))
                    .await;
                assert!(o.err && o.text.contains("kind"), "{}", o.text);
            })
        })
        .unwrap()
    }

    /// A note's `about` takes an entity id, `file:PATH` or `sym:NAME`. A branch name or a plan's file path is none of
    /// them: the refusal names what `about` takes, with `file:PATH` as the way to name a plan file.
    #[test]
    fn a_note_about_a_branch_or_a_path_says_what_about_takes() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "registers the project").await;
                for about in [
                    "fix/mcp-nested-projects",
                    "docs/plans/drgnx/2026-12-14-x.md",
                ] {
                    let o = w
                        .call(&a, "note_add", json!({"about": about, "text": "n"}))
                        .await;
                    assert!(o.err, "{about}: {}", o.text);
                    assert!(
                        o.text.contains(about)
                            && o.text.contains("an entity id")
                            && o.text.contains("file:PATH")
                            && o.text.contains("sym:NAME"),
                        "{about}: {}",
                        o.text
                    );
                }
                // a file: path is taken, as before
                let o = w
                    .call(
                        &a,
                        "note_add",
                        json!({"about": "file:docs/plans/drgnx/x.md", "text": "n"}),
                    )
                    .await;
                assert!(!o.err, "{}", o.text);
            })
        })
        .unwrap()
    }

    /// A tool that declares an output schema answers every success with structured content (the client refuses an
    /// answer without it): `work op=report_test` answers text, and the facade, which declared the open schema, gives it
    /// the structure.
    #[test]
    fn a_facade_answer_has_structured_content_when_the_facade_declares_a_schema() {
        use verk::ToolTier;
        use verk::facade::list_for;
        use verk::surface::Caller;
        saman::entry(|b| {
            saman::block_on_current(async {
                let w = World::new(b).await;
                let h = w.place(b, "pa");
                let a = w.agent("a1", &h);
                create(&w, &a, "registers the project").await;
                let list = list_for(
                    &Caller::bound(ToolTier::Process, false),
                    &Arc::default(),
                    |t| t,
                );
                let work = list.iter().find(|t| t.name() == "work").unwrap();
                assert!(work.output_schema().is_some());
                let args = json!({"op": "report_test", "args": {"command": "make"}});
                work.check(&args).unwrap();
                match work.call(&(w.coord.clone(), a.clone()), args).await {
                    ToolResult::Ok { structured, .. } | ToolResult::Rich { structured, .. } => {
                        assert!(
                            structured.is_some_and(|s| s.is_object()),
                            "report_test answered no structured content"
                        );
                    }
                    ToolResult::Err(e) => panic!("report_test: {e}"),
                }
            })
        })
        .unwrap()
    }

    #[test]
    fn default_session_lists_its_bodies_and_the_code_tool() {
        // the session tools (no count of its own: `tools/surface` says what a caller is served), and the `code` tool
        // (the questions about the project's code) beside the tools of the tracker's own bodies
        let bodies = tools_for(ToolSets::default());
        assert!(bodies.iter().any(|t| t.name() == "task_read"));
        assert!(!bodies.iter().any(|t| t.name() == "code"));
        let all = tools();
        assert!(all.iter().any(|t| t.name() == "code"));
    }

    /// The seven debugger tools come only with the debug set (a session whose project debugs).
    #[test]
    fn debug_tools_only_with_the_debug_set() {
        let debug = |sets: ToolSets| {
            tools_for(sets)
                .iter()
                .filter(|t| t.name().starts_with("debug_"))
                .count()
        };
        assert_eq!(debug(ToolSets::default()), 0);
        assert_eq!(
            debug(ToolSets {
                debug: true,
                ..ToolSets::default()
            }),
            7
        );
        assert_eq!(
            tools_for(ToolSets {
                debug: true,
                ..ToolSets::default()
            })
            .len(),
            45
        );
    }

    /// The 16 of before and the two settings tools, which every agent has (unified-settings call 10).
    #[test]
    fn tracker_off_lists_18() {
        let off = tools_for(ToolSets {
            tracker: false,
            debug: true,
        });
        assert_eq!(off.len(), 39);
        for name in [
            "settings_get",
            "settings_change",
            "extensions_suggest",
            "huddle_reply",
            "comment_reply",
            "procedure_get",
            "debug_read",
            "debug_probe",
            "debug_fork",
            "debug_live",
            "debug_hypothesis",
            "debug_fix",
        ] {
            assert!(off.iter().any(|t| t.name() == name), "{name}");
        }
        for t in &off {
            assert!(
                ![
                    "task_read",
                    "task_write",
                    "note_add",
                    "graph_read",
                    "access_request"
                ]
                .contains(&t.name())
            );
        }
    }
}
