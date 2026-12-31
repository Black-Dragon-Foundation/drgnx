use super::*;
use std::path::Path;
use urdr::graph::entity::Home;

// the rows through the gateway (a provider never started, a denied source never sent, the batches) are
// `ratatoskr::embed::gate_tests`: the gateway is the hub's

/// What each fake's records do: the look that a sender makes, then the fake's answer.
async fn if_it_may(
    e: &dyn Embedder,
    texts: &[String],
    judged: &Judged,
) -> Result<Vec<Vec<f32>>, EmbedError> {
    let _permit = judged
        .gate()
        .may()
        .await
        .map_err(|held| EmbedError(held.0))?;
    e.embed(texts).await
}

/// The project table in DIR (`work.db`), opened on a thread of its own, which gives the open its token: the async
/// tests call it inside their `block_on`.
fn coord_db(b2: &saman::Blocking, dir: &Path) -> CoordDb {
    let path = dir.join("work.db");
    saman::join(
        b2,
        saman::spawn_thread("muninn-test-db", move |b| CoordDb::spawn(b, path))
            .expect("the open's thread"),
    )
    .expect("the open ended")
}

async fn put(db: &CoordDb, id: &str, source: Option<&str>, title: &str, data: Value) {
    let (id, source, title) = (id.to_owned(), source.map(str::to_owned), title.to_owned());
    db.write(meta(), move |tx| {
        urdr::graph::entity::create(
            tx,
            urdr::graph::entity::EntityNew {
                id,
                kind: "task".into(),
                home: Home::found(None, "a fixture"),
                title: Some(title),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data,
                origin: urdr::graph::entity::Origin::Recorded,
                source,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

async fn vectors(db: &CoordDb) -> i64 {
    db.read(|c| Ok(c.query_row("select count(*) from entity_vec", [], |r| r.get(0))?))
        .await
        .unwrap()
}

fn allow_all(b: &saman::Blocking, dir: &Path) -> SharedDeny {
    SharedDeny::load(b, &dir.join("home"), &dir.join("config"))
}

/// An embedder without a provider: each text's vector is made from its bytes (64 signs of an FNV-1a hash), so a
/// vector shows which text it was made from.  With `hold`, its first call says so (`called`) and waits for `go`.
struct Fake {
    hold: bool,
    calls: std::sync::atomic::AtomicUsize,
    called: tokio::sync::Notify,
    go: tokio::sync::Notify,
}

impl Fake {
    fn new(hold: bool) -> Fake {
        Fake {
            hold,
            calls: Default::default(),
            called: tokio::sync::Notify::new(),
            go: tokio::sync::Notify::new(),
        }
    }

    fn vector(text: &str) -> Vec<f32> {
        let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        (0..64)
            .map(|i| if (h >> i) & 1 == 1 { 0.125 } else { -0.125 })
            .collect()
    }
}

impl RecordEmbedder for Fake {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(if_it_may(self, texts, judged))
    }
}

impl Embedder for Fake {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let first = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            if self.hold && first {
                self.called.notify_one();
                self.go.notified().await;
            }
            Ok(texts.iter().map(|t| Fake::vector(t)).collect())
        })
    }

    fn model(&self) -> String {
        "fake".to_owned()
    }
}

/// Every entity that has a vector, with its current text and whether the vector was made from that text.
async fn vectors_and_texts(db: &CoordDb) -> Vec<(String, String, bool)> {
    db.read(|c| {
        let mut st = c.prepare(
            "select e.id, e.title, e.body, v.bits from entity e join entity_vec v on v.n = e.n order by e.n",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                text_of(r.get(1)?, r.get(2)?),
                r.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, text, bits) = row?;
            let current = urdr::graph::search::vec::quantize(&Fake::vector(&text)).0 == bits;
            out.push((id, text, current));
        }
        Ok(out)
    })
    .await
    .unwrap()
}

/// The bits of entity ID's vector, if it has one.
async fn bits_of(db: &CoordDb, id: &'static str) -> Option<Vec<u8>> {
    db.read(move |c| {
        Ok(c.query_row(
            "select v.bits from entity_vec v join entity e on e.n = v.n where e.id = ?1",
            [id],
            |r| r.get(0),
        )
        .ok())
    })
    .await
    .unwrap()
}

/// Entity ID's title set to TITLE.
async fn retitle(db: &CoordDb, id: &'static str, title: &'static str) {
    db.write(meta(), move |tx| {
        let n = urdr::graph::entity::by_id(tx.sql(), id)?.expect("stored").n;
        urdr::graph::entity::update(
            tx,
            n,
            None,
            urdr::graph::entity::Changes {
                title: Some(Some(title.into())),
                ..Default::default()
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

/// The embedder vs excise and edits (review finding 6): a text excised, retired or changed while the provider is
/// answering gets no vector of the text that was sent; the vector each one has afterwards is of its text now.
#[test]
fn a_text_changed_while_the_provider_answers_gets_no_old_vector() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:keep", None, "kept as it is", json!({})).await;
            put(&db, "task:gone", None, "a text to excise now", json!({})).await;
            put(&db, "task:moved", None, "the first text", json!({})).await;
            put(&db, "task:retired", None, "retired meanwhile", json!({})).await;
            let e = Fake::new(true);
            let writer = db.graph_writer().unwrap().clone();
            let deny = allow_all(b, dir.path());
            let (out, ()) = tokio::join!(fill(&db, &e, &deny), async {
                e.called.notified().await;
                urdr::graph::excise::excise(
                    &writer,
                    TxMeta::new("user", Class::User, "test"),
                    urdr::graph::excise::Target::Entity("task:gone".into()),
                    None,
                    "a test".into(),
                    Vec::new(),
                )
                .await
                .unwrap();
                retitle(&db, "task:moved", "the second text").await;
                db.write(meta(), |tx| {
                    let n = urdr::graph::entity::by_id(tx.sql(), "task:retired")?
                        .expect("stored")
                        .n;
                    urdr::graph::entity::retire(tx, n)?;
                    Ok(())
                })
                .await
                .unwrap();
                e.go.notify_one();
            });
            assert!(matches!(out, Outcome::Filled { .. }), "{out:?}");
            let old = |t: &str| Some(urdr::graph::search::vec::quantize(&Fake::vector(t)).0);
            assert_ne!(bits_of(&db, "task:gone").await, old("a text to excise now"));
            assert_ne!(bits_of(&db, "task:moved").await, old("the first text"));
            assert_eq!(bits_of(&db, "task:retired").await, None);
            assert_eq!(bits_of(&db, "task:keep").await, old("kept as it is"));
            let all = vectors_and_texts(&db).await;
            assert!(all.iter().all(|(_, _, current)| *current), "{all:?}");
        })
    })
    .unwrap();
}

/// An entity that the user's list kept from the embedder has its vector after the user opts its file in: the change of the
/// list is news for the embedder, and the next round judges it again. One that is still denied is never sent.
#[test]
fn an_entity_skipped_as_denied_is_embedded_after_its_file_is_opted_in() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            let org = dir.path().join("home/org");
            let config = dir.path().join("config");
            for d in [&org, &config] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let org = eitri::fs::canonicalize(b, &org).unwrap();
            for name in ["reading.org", "diary.org"] {
                let file = org.join(name);
                eitri::replace_file(b, &file, b"* a line\n").unwrap();
                let source = format!("spec {}", file.display());
                put(&db, &format!("task:{name}"), Some(&source), name, json!({})).await;
            }
            let e = Fake::new(false);
            let none = Outcome::Filled {
                embedded: 0,
                denied: 2,
            };
            assert_eq!(fill(&db, &e, &allow_all(b, dir.path())).await, none);
            let texts = counts(&db).1;

            let allow = json!({"version": 1, "paths": [org.join("reading.org")]});
            eitri::replace_file(
                b,
                &config.join(norn::deny::ALLOW_FILE),
                allow.to_string().as_bytes(),
            )
            .unwrap();
            let list = allow_all(b, dir.path());
            let writer = db.graph_writer().unwrap().clone();
            norn::privacy::apply(&writer, list.held().now())
                .await
                .unwrap();
            assert!(counts(&db).1 > texts, "the embedder is told");
            fill(&db, &e, &list).await;
            assert!(bits_of(&db, "task:reading.org").await.is_some());
            assert!(bits_of(&db, "task:diary.org").await.is_none());
        })
    })
    .unwrap();
}

/// Stale vectors (review finding 7): a changed title drops the vector in the same tx, so the next round embeds
/// the new text, and no vector is left of the old one.
#[test]
fn an_edited_text_is_embedded_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:note", None, "the old words", json!({})).await;
            let e = Fake::new(false);
            let deny = allow_all(b, dir.path());
            assert_eq!(
                fill(&db, &e, &deny).await,
                Outcome::Filled {
                    embedded: 1,
                    denied: 0
                }
            );
            retitle(&db, "task:note", "the new words").await;
            assert_eq!(
                vectors(&db).await,
                0,
                "the edit dropped the old text's vector"
            );
            assert_eq!(
                fill(&db, &e, &deny).await,
                Outcome::Filled {
                    embedded: 1,
                    denied: 0
                }
            );
            let all = vectors_and_texts(&db).await;
            assert_eq!(
                all,
                [("task:note".to_owned(), "the new words".to_owned(), true)]
            );
            let old = urdr::graph::search::vec::quantize(&Fake::vector("the old words")).0;
            assert_ne!(bits_of(&db, "task:note").await, Some(old));
        })
    })
    .unwrap();
}

/// An embedder whose every answer finds its entity changed meanwhile (an entity that is written all the time): the
/// vector of the text that was sent is never stored. It lets the entity be for `ends` calls, then stops changing it.
struct Churn {
    db: CoordDb,
    calls: std::sync::atomic::AtomicUsize,
    ends: usize,
}

impl RecordEmbedder for Churn {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(if_it_may(self, texts, judged))
    }
}

impl Embedder for Churn {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if n <= self.ends {
                let title = format!("busy {n}");
                self.db
                    .write(meta(), move |tx| {
                        let e = urdr::graph::entity::by_id(tx.sql(), "task:busy")?.expect("stored");
                        urdr::graph::entity::update(
                            tx,
                            e.n,
                            None,
                            urdr::graph::entity::Changes {
                                title: Some(Some(title)),
                                ..Default::default()
                            },
                        )?;
                        Ok(())
                    })
                    .await
                    .map_err(|e| EmbedError(e.to_string()))?;
            }
            Ok(texts.iter().map(|t| Fake::vector(t)).collect())
        })
    }

    fn model(&self) -> String {
        "fake".to_owned()
    }
}

/// A batch whose vectors are stored for none of its entities is not sent again in the same round: the round ends, and
/// the entity is asked for again at the next one. (Before, the round sent the same text over and over, as long as the
/// entity changed during each request, with no write that would end it.)
#[test]
fn a_batch_that_stores_nothing_is_not_sent_again_in_its_round() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:busy", None, "busy 0", json!({})).await;
            let deny = allow_all(b, dir.path());
            let e = Churn {
                db: db.clone(),
                calls: Default::default(),
                ends: 6,
            };
            let out = fill(&db, &e, &deny).await;
            assert_eq!(out, Outcome::Nothing, "nothing was stored");
            assert_eq!(
                e.calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the same entity is sent once in a round"
            );
        })
    })
    .unwrap();
}

/// A round gives at most ROUND_MAX entities a vector, whatever the backlog; the next round goes on with the rest.
#[test]
fn a_round_is_bounded_and_the_next_one_goes_on() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            let total = ROUND_MAX.min(10_000) + 3;
            db.write(meta(), move |tx| {
                for i in 0..total {
                    urdr::graph::entity::create(
                        tx,
                        urdr::graph::entity::EntityNew {
                            id: format!("task:t{i}"),
                            kind: "task".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some(format!("text {i}")),
                            status: None,
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({}),
                            origin: urdr::graph::entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
            let (e, deny) = (Fake::new(false), allow_all(b, dir.path()));
            let first = fill(&db, &e, &deny).await;
            assert_eq!(
                first,
                Outcome::Filled {
                    embedded: ROUND_MAX,
                    denied: 0
                }
            );
            assert_eq!(vectors(&db).await, ROUND_MAX as i64);
            let second = fill(&db, &e, &deny).await;
            assert_eq!(
                second,
                Outcome::Filled {
                    embedded: 3,
                    denied: 0
                }
            );
        })
    })
    .unwrap();
}

/// An embedder that answers one vector too few (as one that merges two equal texts does). The round ends at that
/// answer, with the reason; it does not send the batch again.
struct Short {
    calls: std::sync::atomic::AtomicUsize,
}

impl RecordEmbedder for Short {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(if_it_may(self, texts, judged))
    }
}

impl Embedder for Short {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(texts[1..].iter().map(|t| Fake::vector(t)).collect())
        })
    }

    fn model(&self) -> String {
        "short".to_owned()
    }
}

#[test]
fn a_batch_with_too_few_vectors_ends_the_round_and_is_not_sent_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "same text", json!({})).await;
            put(&db, "task:b", None, "same text", json!({})).await;
            let e = Short {
                calls: Default::default(),
            };
            let deny = allow_all(b, dir.path());
            let out = fill(&db, &e, &deny).await;
            let Outcome::Stopped { why, .. } = out else {
                panic!("the round must stop: {out:?}");
            };
            assert!(why.contains("vectors for 2 texts"), "{why}");
            assert_eq!(e.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        })
    })
    .unwrap();
}

/// A read that asks for memories (the recall's meaning route) gives vectors to memories only, and to at most its cap:
/// the entity round stays the one writer, and a task waits for its own round.
#[test]
fn a_read_that_asks_for_memories_gives_vectors_to_memories_only_and_to_at_most_its_cap() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:t1", None, "a task", json!({})).await;
            for id in ["memory:m1", "memory:m2"] {
                db.write(meta(), move |tx| {
                    urdr::graph::entity::create(
                        tx,
                        urdr::graph::entity::EntityNew {
                            id: id.to_owned(),
                            kind: "memory".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some(format!("{id}. what it says")),
                            status: None,
                            body: Some("the body".into()),
                            priority: None,
                            assignee: None,
                            data: json!({}),
                            origin: urdr::graph::entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            }
            let deny = allow_all(b, dir.path());
            let e = Fake::new(false);
            let out = fill_kind(&db, &[&e as &dyn RecordEmbedder], &deny, "memory", 1).await;
            assert_eq!(
                out,
                Outcome::Filled {
                    embedded: 1,
                    denied: 0
                }
            );
            assert_eq!(vectors(&db).await, 1);
            let memory_vectors: i64 = db
                .read(|c| {
                    Ok(c.query_row(
                        "select count(*) from entity_vec v join entity e on e.n = v.n where e.kind = 'memory'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(memory_vectors, 1, "the one vector is a memory's");
        })
    })
    .unwrap();
}

/// A work.db that the schema manager moved from 21 to 22 takes the round's writes as a new one does: every note gets
/// its vector and the round says so, and a second round has nothing left to send.
#[test]
fn a_store_moved_from_schema_21_is_filled() {
    urdr::schema::testing::as_the_update();
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("work.db");
            norn::schema::make_file(b, &path).unwrap();
            let c = urdr::open_fixture(&path).unwrap();
            // a file of schema 21: the keys in `kv` (`meta` a view over it) and the `imported` flag
            c.execute_batch(
                "alter table entity drop column hub;
                 drop table run_test;
                 drop table test_name;
                 create table kv (key text primary key, value text);
                 insert into kv (key, value) select key, value from meta;
                 drop table meta;
                 create view meta as select key, value from kv;
                 alter table tx add column imported integer not null default 0;
                 insert into tx (at, actor, class, imported) values (1, 'old', 'user', 1);
                 update kv set value = '21' where key = 'schema';",
            )
            .unwrap();
            drop(c);
            let db = coord_db(b, dir.path());
            for i in 0..3 {
                put(
                    &db,
                    &format!("task:n{i}"),
                    None,
                    &format!("note {i}"),
                    json!({}),
                )
                .await;
            }
            let e = Fake::new(false);
            let deny = allow_all(b, dir.path());
            assert_eq!(
                fill(&db, &e, &deny).await,
                Outcome::Filled {
                    embedded: 3,
                    denied: 0
                }
            );
            assert_eq!(vectors(&db).await, 3);
            assert_eq!(fill(&db, &e, &deny).await, Outcome::Nothing);
        })
    })
    .unwrap();
}

#[test]
fn a_round_starts_after_a_quiet_minute() {
    let t0 = Instant::ORIGIN;
    let mut t = Timer::new(t0);
    assert!(!t.due(0, t0 + IDLE / 2));
    assert!(t.due(0, t0 + IDLE));
    // one round at a time
    assert!(!t.due(0, t0 + IDLE * 3));
    t.finish(t0 + IDLE * 3);
    // a write restarts the quiet minute
    assert!(!t.due(5, t0 + IDLE * 5));
    assert!(!t.due(5, t0 + IDLE * 5 + IDLE / 2));
    assert!(t.due(5, t0 + IDLE * 6 + IDLE));
}

/// The writer's counts: (every write, the writes that put text).
fn counts(db: &CoordDb) -> (u64, u64) {
    let st = db.graph_writer().unwrap().status();
    (st.writes, st.texts)
}

/// The lease of `j#1`'s entity: (holder, until).
async fn lease_of(db: &CoordDb) -> (Option<String>, Option<f64>) {
    db.read(|c| {
        Ok(c.query_row(
            "select lease_holder, lease_until from entity where id = ?1",
            [norn::write::tasks::entity_id("j#1")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })
    .await
    .unwrap()
}

/// A job whose one task agent-a holds: the lease the housekeeping renews.
async fn claimed_job(db: &CoordDb) {
    use norn::write::{jobs, tasks};
    let claimed = db
        .write(meta(), |tx| {
            jobs::job_create(
                tx,
                jobs::NewJob {
                    id: "j".into(),
                    title: "the job".into(),
                    plan: None,
                    repo: None,
                    tasks: vec![jobs::NewTask {
                        n: 1,
                        title: "the one task".into(),
                        role: None,
                        deps: vec![],
                    }],
                    data: None,
                },
                1.0,
            )?;
            tasks::claim(tx, "j#1", "agent-a", None, 1.0)
        })
        .await
        .unwrap();
    assert_eq!(claimed, tasks::ClaimResult::Ok);
}

/// One run of housekeeping at unix time NOW, as the front writes it: `coord/leases` (agent-a renewed, stale leases
/// released), then `coord/prune`.
async fn housekeeping(db: &CoordDb, now: f64) {
    use norn::write::{prune, tasks};
    db.write(
        TxMeta::new("hub", Class::System, "coord/leases"),
        move |tx| {
            tasks::renew(tx, "agent-a", now)?;
            tasks::release_stale(tx, now)?;
            Ok(())
        },
    )
    .await
    .unwrap();
    db.write(
        TxMeta::new("hub", Class::System, "coord/prune"),
        move |tx| {
            prune::prune_daily_tx(tx, now)?;
            Ok(())
        },
    )
    .await
    .unwrap();
}

/// URDR-EMBED-NEVER-IDLE-1: the housekeeping writes every minute (a lease renewed, the event log pruned), yet puts
/// no text, so a round still starts after the quiet minute.  Counted by every write, it never would.
#[test]
fn housekeeping_every_minute_still_lets_a_round_start() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            claimed_job(&db).await;
            let t0 = Instant::ORIGIN;
            let mut t = Timer::new(t0);
            let mut by_writes = Timer::new(t0);
            let (w0, x0) = counts(&db);
            assert!(x0 > 0, "the job's tasks put text");
            assert!(!t.due(x0, t0));
            assert!(!by_writes.due(w0, t0));
            for minute in 1..=3u32 {
                let unix = 1.0 + 60.0 * f64::from(minute);
                housekeeping(&db, unix).await;
                let (w, x) = counts(&db);
                assert_eq!(
                    w,
                    w0 + 2 * u64::from(minute),
                    "both housekeeping writes committed"
                );
                assert_eq!(x, x0, "the housekeeping put no text");
                assert_eq!(
                    lease_of(&db).await,
                    (
                        Some("agent-a".into()),
                        Some(unix + norn::write::tasks::LEASE_SECS)
                    ),
                    "the lease was renewed: an entity write"
                );
                let now = t0 + IDLE * minute;
                assert!(!by_writes.due(w, now), "every write restarts its minute");
                // each minute is quiet: its round starts (and ends, which starts the next minute)
                assert!(t.due(x, now), "minute {minute}: no round");
                t.finish(now);
            }
        })
    })
    .unwrap();
}

/// A write that puts text (a new entity, a changed title) restarts the quiet minute; the housekeeping between them
/// does not.
#[test]
fn a_content_write_restarts_the_quiet_minute() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            claimed_job(&db).await;
            let t0 = Instant::ORIGIN;
            let mut t = Timer::new(t0);
            let (_, x0) = counts(&db);
            assert!(!t.due(x0, t0));
            // half a minute in, an entity with text is stored
            put(&db, "task:new", None, "new text", json!({})).await;
            let (_, x1) = counts(&db);
            assert_eq!(x1, x0 + 1);
            assert!(!t.due(x1, t0 + IDLE / 2));
            housekeeping(&db, 61.0).await;
            assert_eq!(counts(&db).1, x1);
            assert!(
                !t.due(x1, t0 + IDLE),
                "a minute after the start, half a minute after the text"
            );
            // its title changes: the minute starts over again
            db.write(meta(), |tx| {
                let n = urdr::graph::entity::by_id(tx.sql(), "task:new")?
                    .expect("stored")
                    .n;
                urdr::graph::entity::update(
                    tx,
                    n,
                    None,
                    urdr::graph::entity::Changes {
                        title: Some(Some("newer text".into())),
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
            let (_, x2) = counts(&db);
            assert_eq!(x2, x1 + 1);
            let at = t0 + IDLE + IDLE / 4;
            assert!(!t.due(x2, at));
            assert!(!t.due(x2, at + IDLE / 2));
            assert!(t.due(x2, at + IDLE), "a quiet minute after the last text");
        })
    })
    .unwrap();
}

// ---- the chain (Task 192): fallback in the user's order, backoff per embedder, nothing done while all are down ----

/// An embedder of the chain whose answers the test turns on and off: its vectors are `Fake`'s, and it keeps the
/// virtual time of each call (set by the test) and the texts of each.
struct Toy {
    model: String,
    up: std::sync::atomic::AtomicBool,
    calls: std::sync::Mutex<Vec<(Instant, Vec<String>)>>,
    at: std::sync::Mutex<Instant>,
}

impl Toy {
    fn new(model: &str, up: bool) -> Toy {
        Toy {
            model: model.to_owned(),
            up: std::sync::atomic::AtomicBool::new(up),
            calls: Default::default(),
            at: std::sync::Mutex::new(Instant::ORIGIN),
        }
    }

    fn set_up(&self, up: bool) {
        self.up.store(up, std::sync::atomic::Ordering::SeqCst);
    }

    /// The virtual time of each call.
    fn times(&self) -> Vec<Instant> {
        saman::lock(&self.calls).iter().map(|c| c.0).collect()
    }

    fn texts(&self) -> Vec<Vec<String>> {
        saman::lock(&self.calls)
            .iter()
            .map(|c| c.1.clone())
            .collect()
    }
}

impl RecordEmbedder for Toy {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(if_it_may(self, texts, judged))
    }
}

impl Embedder for Toy {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let at = *saman::lock(&self.at);
            saman::lock(&self.calls).push((at, texts.to_vec()));
            if self.up.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(texts.iter().map(|t| Fake::vector(t)).collect())
            } else {
                Err(EmbedError(format!(
                    "{} answered 502: connection refused",
                    self.model
                )))
            }
        })
    }

    fn model(&self) -> String {
        self.model.clone()
    }
}

/// The models that have vectors, with how many.
async fn models_of_vectors(db: &CoordDb) -> Vec<(String, i64)> {
    db.read(|c| {
        let mut st =
            c.prepare("select model, count(*) from entity_vec group by model order by model")?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
    .unwrap()
}

/// The virtual time between two looks of [`ticks`].
const LOOK: Duration = Duration::from_secs(2);

/// Virtual time from FROM to UNTIL: a step when the driver's time has come ([`Driver::next_in`]), as the hub's owner
/// task steps it.  Each embedder's clock is set to the step's time first.  The steps' changes, in order.
async fn ticks(
    d: &mut Driver,
    db: &CoordDb,
    chain: &[&Toy],
    deny: &SharedDeny,
    texts: u64,
    from: Instant,
    until: Instant,
) -> Vec<Change> {
    let each: Vec<&dyn RecordEmbedder> = chain.iter().map(|t| *t as &dyn RecordEmbedder).collect();
    let mut changes = Vec::new();
    let mut now = from;
    while now <= until {
        d.heard(texts, now);
        if d.next_in(now, deny) == Some(Duration::ZERO) {
            for t in chain {
                *saman::lock(&t.at) = now;
            }
            changes.extend(d.step(db, &each, deny, texts, now).await.changes);
        }
        now += LOOK;
    }
    changes
}

const MIN: Duration = Duration::from_secs(60);

#[test]
fn a_down_provider_falls_through_to_the_next_in_the_users_order() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            for (id, title) in [("task:a", "one"), ("task:b", "two"), ("task:c", "three")] {
                put(&db, id, None, title, json!({})).await;
            }
            let (tei, builtin) = (Toy::new("tei:tei", false), Toy::new("builtin", true));
            let mut chain = Chain::default();
            chain.sync(&["tei:tei".to_owned(), "builtin".to_owned()]);
            let mut changes = Vec::new();
            let mut reads = 0;
            let now = Instant::ORIGIN;
            let out = fill_chain(
                &db,
                &[&tei, &builtin],
                &allow_all(b, dir.path()),
                &mut chain,
                now,
                &mut changes,
                &mut reads,
            )
            .await;
            assert_eq!(
                out,
                Outcome::Filled {
                    embedded: 3,
                    denied: 0
                }
            );
            // the same batch, in the same round: TEI was asked first, then the built-in model with the same texts, and
            // the store was read for it once (the stale list and the rows, then the empty stale list that ends the round)
            assert_eq!(reads, 3);
            assert_eq!(tei.texts().len(), 1);
            assert_eq!(builtin.texts(), tei.texts());
            assert_eq!(models_of_vectors(&db).await, [("builtin".to_owned(), 3)]);
            assert_eq!(
                changes,
                [Change::Down {
                    model: "tei:tei".into(),
                    why: "tei:tei answered 502: connection refused".into()
                }]
            );
            assert!(!chain.answering("tei:tei") && chain.answering("builtin"));
        })
    })
    .unwrap();
}

#[test]
fn a_question_is_worded_with_the_instruction_and_a_document_is_not() {
    assert_eq!(
        query_text("where is the queue", Some("find the fact")),
        "Instruct: find the fact\nQuery:where is the queue"
    );
    assert_eq!(query_text("plain", None), "plain");
}

#[test]
fn the_chain_is_never_reordered_or_extended() {
    let server = |id: &str| {
        ProviderEmbedder::tei(1, "t".to_owned(), id, &format!("http://127.0.0.1:80{id}"))
    };
    let servers = || vec![server("b"), server("a"), server("c")];
    let builtin: std::sync::Arc<dyn RecordEmbedder> =
        std::sync::Arc::new(Toy::new("builtin", true));
    let step = |p: &str| crate::settings::ChainStep {
        provider: p.into(),
        model: None,
    };
    let models = |steps: &[crate::settings::ChainStep], on: bool| {
        ordered(steps, servers(), None, Some(builtin.clone()), on)
            .into_iter()
            .map(|(l, e)| {
                assert_eq!(l.model, e.model());
                l.model
            })
            .collect::<Vec<_>>()
    };
    // [a, b] with search_builtin off: those two, in that order; c and the built-in model never
    // (a server that has not answered a probe yet is known as `unprobed:<provider>`)
    assert_eq!(
        models(&[step("a"), step("b")], false),
        ["unprobed:a", "unprobed:b"]
    );
    // the user put the built-in model between them: there it stays, whatever search_builtin says
    let mid = [step("b"), step("builtin"), step("a")];
    assert_eq!(models(&mid, false), ["unprobed:b", "builtin", "unprobed:a"]);
    assert_eq!(models(&mid, true), ["unprobed:b", "builtin", "unprobed:a"]);
    // search_builtin adds it last only when no step names it
    assert_eq!(models(&[step("a")], true), ["unprobed:a", "builtin"]);
    // an unknown step adds nothing
    assert_eq!(models(&[step("nope"), step("c")], false), ["unprobed:c"]);
    let labels = ordered(&mid, servers(), None, Some(builtin.clone()), false);
    assert_eq!(labels[0].0.label, "TEI at 127.0.0.1:80b");
    assert_eq!(labels[1].0.label, "the built-in model");
}

#[test]
fn default_embed_role_is_llama() {
    let d = crate::settings::defaults();
    let chain = crate::settings::providers::role_chain(&[], &d.roles, "embed");
    let names: Vec<&str> = chain.iter().map(|s| s.provider.as_str()).collect();
    assert_eq!(names, ["llama"]);
    let kind = |id: &str| d.presets.iter().find(|p| p.id == id).and_then(|p| p.kind);
    assert_eq!(
        kind("llama"),
        Some(runstav::methods::gateway::ProviderKind::Llama)
    );
    assert_eq!(
        kind("tei"),
        Some(runstav::methods::gateway::ProviderKind::Tei),
        "TEI stays a provider"
    );
    let llama = d.presets.iter().find(|p| p.id == "llama").unwrap();
    assert_eq!(llama.url, None, "the engine has no URL");
    // the one engine of this machine also completes text at a cursor (`complete/text`)
    assert_eq!(llama.caps, ["embed", "fim"]);
}

/// MP-17: the entity chain is the local engine, the built-in model and servers on this machine; a server elsewhere
/// (a remote source) never gets a place in it, whatever the role names.
#[test]
fn entity_chain_has_no_remote_vectors_source() {
    let near = ProviderEmbedder::tei(1, "t".to_owned(), "near", "http://127.0.0.1:8080");
    let far = ProviderEmbedder::tei(1, "t".to_owned(), "far", "https://vectors.example.com");
    let engine: std::sync::Arc<dyn RecordEmbedder> = std::sync::Arc::new(Toy::new("engine", true));
    let builtin: std::sync::Arc<dyn RecordEmbedder> =
        std::sync::Arc::new(Toy::new("builtin", true));
    let step = |p: &str| crate::settings::ChainStep {
        provider: p.into(),
        model: None,
    };
    let steps = [step("far"), step("llama"), step("near"), step("builtin")];
    let got: Vec<String> = ordered(
        &steps,
        vec![far, near],
        Some(("llama", engine)),
        Some(builtin),
        false,
    )
    .into_iter()
    .map(|(l, _)| l.model)
    .collect();
    assert_eq!(got, ["engine", "unprobed:near", "builtin"]);
}

#[test]
fn backoff_is_1_5_30_min_then_6_h_on_the_virtual_clock() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "one", json!({})).await;
            let tei = Toy::new("tei:tei", false);
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            let deny = allow_all(b, dir.path());
            ticks(&mut d, &db, &[&tei], &deny, 0, t0, t0 + MIN * 60 * 13).await;
            let times = tei.times();
            // the first round after a quiet minute fails at F; then one text each wait: 1, 5, 30 min, then every 6 h
            let f = times[0];
            assert_eq!(f, t0 + MIN);
            let waits: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
            assert_eq!(
                waits,
                [MIN, MIN * 5, MIN * 30, MIN * 360, MIN * 360],
                "{times:?}"
            );
            // each probe is one text
            assert!(tei.texts()[1..].iter().all(|t| t.len() == 1));
        })
    })
    .unwrap();
}

#[test]
fn an_answer_resets_the_backoff_and_the_preferred_model_takes_over() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "one", json!({})).await;
            put(&db, "task:b", None, "two", json!({})).await;
            let (tei, builtin) = (Toy::new("tei:tei", false), Toy::new("builtin", true));
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            let deny = allow_all(b, dir.path());
            // TEI down: the built-in model fills; its probes at +1 and +6 min fail
            ticks(&mut d, &db, &[&tei, &builtin], &deny, 0, t0, t0 + MIN * 3).await;
            assert_eq!(models_of_vectors(&db).await, [("builtin".to_owned(), 2)]);
            tei.set_up(true);
            let changes = ticks(
                &mut d,
                &db,
                &[&tei, &builtin],
                &deny,
                0,
                t0 + MIN * 3,
                t0 + MIN * 10,
            )
            .await;
            // it answered the probe at +7 min (1 + 1 + 5): it is back, and the same step's round filled its own vectors
            assert_eq!(
                changes,
                [Change::Up {
                    model: "tei:tei".into()
                }]
            );
            assert_eq!(tei.times()[2], t0 + MIN * 7);
            assert_eq!(
                models_of_vectors(&db).await,
                [("builtin".to_owned(), 2), ("tei:tei".to_owned(), 2)]
            );
            // it fails again: the wait starts over at 1 minute, not 30
            tei.set_up(false);
            put(&db, "task:c", None, "three", json!({})).await;
            let n = tei.times().len();
            ticks(
                &mut d,
                &db,
                &[&tei, &builtin],
                &deny,
                1,
                t0 + MIN * 10,
                t0 + MIN * 20,
            )
            .await;
            let times = tei.times();
            assert_eq!(times[n + 1] - times[n], MIN, "{times:?}");
        })
    })
    .unwrap();
}

#[test]
fn all_down_does_no_record_work() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b2, dir.path());
            for i in 0..10 {
                put(
                    &db,
                    &format!("task:e{i}"),
                    None,
                    &format!("text {i}"),
                    json!({}),
                )
                .await;
            }
            let (a, b) = (Toy::new("tei:a", false), Toy::new("ollama:b:m", false));
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            let deny = allow_all(b2, dir.path());
            // the first round reads its batch and both fail it
            ticks(&mut d, &db, &[&a, &b], &deny, 0, t0, t0 + MIN).await;
            let read = d.reads();
            assert!(read > 0);
            assert!(!d.chain().any_answering());
            // 60 virtual minutes with every embedder down: the probes only, no store read
            ticks(&mut d, &db, &[&a, &b], &deny, 0, t0 + MIN, t0 + MIN * 61).await;
            assert_eq!(d.reads(), read, "record work while every embedder was down");
            // the probes: the round, then +1, +6 and +36 min, each one text
            assert_eq!(a.times().len(), 4);
            assert_eq!(b.times().len(), 4);
        })
    })
    .unwrap();
}

#[test]
fn one_log_line_per_state_change() {
    saman::entry(|b| {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let db = coord_db(b, dir.path());
        put(&db, "task:a", None, "one", json!({})).await;
        let tei = Toy::new("tei:tei", false);
        let t0 = Instant::ORIGIN;
        let mut d = Driver::new(t0);
        let deny = allow_all(b, dir.path());
        // 60 failing minutes: one change (it went down), whatever the probes
        let changes = ticks(&mut d, &db, &[&tei], &deny, 0, t0, t0 + MIN * 61).await;
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(tei.times().len() > 1);
        let labels = [Label {
            model: "tei:tei".into(),
            label: "TEI at 127.0.0.1:8080".into(),
        }];
        assert_eq!(
            notice_text(d.chain(), &labels).as_deref(),
            Some(
                "Embeddings: TEI at 127.0.0.1:8080 is not answering; search falls back to text until it answers"
            )
        );
    })
}).unwrap();
}

#[test]
fn retry_now_probes_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "one", json!({})).await;
            let tei = Toy::new("tei:tei", false);
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            let deny = allow_all(b, dir.path());
            ticks(&mut d, &db, &[&tei], &deny, 0, t0, t0 + MIN * 2).await;
            assert_eq!(tei.times().len(), 2); // the round at +1, the probe at +2
            // 10 s later the next wait is 5 minutes away; Retry now asks at the next tick
            let at = t0 + MIN * 2 + Duration::from_secs(10);
            assert!(d.next_in(at, &deny).is_some_and(|left| left > MIN * 4));
            d.retry_now(at);
            assert_eq!(d.next_in(at, &deny), Some(Duration::ZERO));
            *saman::lock(&tei.at) = at;
            d.step(&db, &[&tei], &deny, 0, at).await;
            assert_eq!(tei.times().last(), Some(&at));
        })
    })
    .unwrap();
}

/// Nothing wakes the driver by time while nothing is owed: after a round that left nothing it waits for an event, a text
/// makes one round after a quiet minute, and a model that is new in the chain gets its vectors.
#[test]
fn a_round_that_left_nothing_is_the_last_until_an_event() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "one", json!({})).await;
            let (one, two) = (Toy::new("tei:one", true), Toy::new("tei:two", true));
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            let deny = allow_all(b, dir.path());
            assert_eq!(d.next_in(t0, &deny), Some(Duration::ZERO), "the first step");
            ticks(&mut d, &db, &[&one], &deny, 0, t0, t0 + MIN).await;
            assert_eq!(models_of_vectors(&db).await, [("tei:one".to_owned(), 1)]);
            let read = d.reads();
            assert_eq!(d.next_in(t0 + MIN, &deny), None, "nothing is owed");
            ticks(&mut d, &db, &[&one], &deny, 0, t0 + MIN, t0 + MIN * 60).await;
            assert_eq!(d.reads(), read, "an idle hour reads no record");
            // a text: its quiet minute, then one round
            put(&db, "task:b", None, "two", json!({})).await;
            let at = t0 + MIN * 60;
            d.heard(1, at);
            assert_eq!(d.next_in(at, &deny), Some(MIN));
            ticks(&mut d, &db, &[&one], &deny, 1, at, at + MIN).await;
            assert_eq!(models_of_vectors(&db).await, [("tei:one".to_owned(), 2)]);
            assert_eq!(d.next_in(at + MIN, &deny), None);
            // another model in the chain: the wake's step owes it a round
            let at = at + MIN * 2;
            d.step(&db, &[&two], &deny, 1, at).await;
            assert_eq!(
                models_of_vectors(&db).await,
                [("tei:one".to_owned(), 2), ("tei:two".to_owned(), 2)]
            );
        })
    })
    .unwrap();
}

/// A server that was down before it named its model comes back as another entry of the chain: the notice goes.
#[test]
fn the_notice_goes_when_a_down_server_comes_back_under_its_models_name() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "one", json!({})).await;
            let labels = |m: &str| {
                [Label {
                    model: m.to_owned(),
                    label: "TEI".to_owned(),
                }]
            };
            let (down, up) = (Toy::new("unprobed:tei", false), Toy::new("tei:real", true));
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            let deny = allow_all(b, dir.path());
            ticks(&mut d, &db, &[&down], &deny, 0, t0, t0 + MIN).await;
            let said = d.notice(&labels("unprobed:tei"));
            assert!(matches!(said, Some(Some(_))), "it is down: {said:?}");
            assert_eq!(d.notice(&labels("unprobed:tei")), None, "said once");
            d.step(&db, &[&up], &deny, 0, t0 + MIN * 2).await;
            assert_eq!(d.notice(&labels("tei:real")), Some(None));
        })
    })
    .unwrap();
}

/// What happens to the user's deny file, which was right.
#[derive(Clone, Copy, Debug)]
enum Trouble {
    Breaks,
    Goes,
    /// It breaks, and the user lets the search go on past it.
    Bypassed,
}

/// An entity of a file that the user keeps out is stored (a door let it in) and passed over. Then TROUBLE comes, an entity
/// that is allowed is written, and the quiet minute passes: the embedder gets no text, and no deadline is set. When the
/// file is right again the allowed one gets its vector, and the kept one was never sent.
fn nothing_is_sent_in(trouble: Trouble) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            let (home, config) = (dir.path().join("home"), dir.path().join("config"));
            for d in [&home, &config] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let home = eitri::fs::canonicalize(b, &home).unwrap();
            let file = config.join(norn::deny::DENY_FILE);
            let right =
                json!({"version": 1, "entries": [{"kind": "folder", "path": home.join("den")}]})
                    .to_string();
            eitri::replace_file(b, &file, right.as_bytes()).unwrap();
            let deny = SharedDeny::load(b, &home, &config);
            let writer = db.graph_writer().unwrap().clone();
            let mut watch = norn::privacy::Watch::default();
            let apply = |list| norn::privacy::apply(&writer, list);
            norn::privacy::tick(&mut watch, &deny, apply).await;

            put(&db, "task:open", None, "in the open", json!({})).await;
            let source = format!("spec {}", home.join("den/burrow.md").display());
            put(&db, "task:den", Some(&source), "in the den", json!({})).await;
            let toy = Toy::new("tei:tei", true);
            let t0 = Instant::ORIGIN;
            let mut d = Driver::new(t0);
            ticks(&mut d, &db, &[&toy], &deny, counts(&db).1, t0, t0 + MIN * 2).await;
            assert_eq!(toy.texts(), [["in the open".to_owned()]], "{trouble:?}");

            match trouble {
                Trouble::Breaks | Trouble::Bypassed => {
                    eitri::replace_file(b, &file, b"{not json").unwrap();
                }
                Trouble::Goes => eitri::fs::remove_file(b, &file).unwrap(),
            }
            norn::privacy::tick(&mut watch, &deny, apply).await;
            let norn::deny::DenyState::Stopped(broken, _) = deny.state() else {
                panic!("{trouble:?}: the list has no problem: {:?}", deny.state());
            };
            if matches!(trouble, Trouble::Bypassed) {
                assert!(deny.bypass(broken.mark()));
            }
            put(&db, "task:late", None, "a late one", json!({})).await;
            let at = t0 + MIN * 2;
            let until = at + MIN * 10;
            ticks(&mut d, &db, &[&toy], &deny, counts(&db).1, at, until).await;
            assert_eq!(
                toy.texts(),
                [["in the open".to_owned()]],
                "{trouble:?}: sent while nobody knows what the user keeps out"
            );
            assert_eq!(d.next_in(until, &deny), None, "it waits for the list");

            eitri::replace_file(b, &file, right.as_bytes()).unwrap();
            norn::privacy::tick(&mut watch, &deny, apply).await;
            ticks(
                &mut d,
                &db,
                &[&toy],
                &deny,
                counts(&db).1,
                until,
                until + MIN * 2,
            )
            .await;
            assert_eq!(
                toy.texts(),
                [["in the open".to_owned()], ["a late one".to_owned()]],
                "{trouble:?}: the file is right again"
            );
            assert!(bits_of(&db, "task:late").await.is_some());
        })
    })
    .unwrap();
}

#[test]
fn a_broken_deny_file_stops_the_entity_vectors() {
    nothing_is_sent_in(Trouble::Breaks);
}

#[test]
fn a_deny_file_that_goes_away_stops_the_entity_vectors() {
    nothing_is_sent_in(Trouble::Goes);
}

#[test]
fn a_bypass_of_the_deny_file_makes_no_entity_vector() {
    nothing_is_sent_in(Trouble::Bypassed);
}

/// An embedder whose first request finds that the user has saved a list which keeps one more folder out: the
/// save comes while the batch waits, so its gate holds it.
struct Saves {
    file: std::path::PathBuf,
    list: String,
    sent: std::sync::Mutex<Vec<Vec<String>>>,
    saved: std::sync::atomic::AtomicBool,
}

impl RecordEmbedder for Saves {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            if !self.saved.swap(true, std::sync::atomic::Ordering::SeqCst) {
                eitri::fs::write_async(&self.file, &self.list)
                    .await
                    .unwrap();
            }
            if_it_may(self, texts, judged).await
        })
    }
}

impl Embedder for Saves {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            saman::lock(&self.sent).push(texts.to_vec());
            Ok(texts.iter().map(|t| Fake::vector(t)).collect())
        })
    }

    fn model(&self) -> String {
        "saves".to_owned()
    }
}

/// A record that the user keeps out while its batch waits: the batch is judged again and sent again in the same
/// round, without that record, and the embedder is not marked down for it.
#[test]
fn a_batch_that_the_gate_holds_is_judged_and_sent_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            let (home, config) = (dir.path().join("home"), dir.path().join("config"));
            for d in [&home, &config] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let home = eitri::fs::canonicalize(b, &home).unwrap();
            put(&db, "task:open", None, "in the open", json!({})).await;
            let source = format!("spec {}", home.join("den/burrow.md").display());
            put(&db, "task:den", Some(&source), "in the den", json!({})).await;
            let e = Saves {
                file: config.join(norn::deny::DENY_FILE),
                list:
                    json!({"version": 1, "entries": [{"kind": "folder", "path": home.join("den")}]})
                        .to_string(),
                sent: Default::default(),
                saved: Default::default(),
            };
            let deny = SharedDeny::load(b, &home, &config);
            let mut chain = Chain::default();
            chain.sync(&[e.model()]);
            let mut changes = Vec::new();
            let out = fill_chain(
                &db,
                &[&e],
                &deny,
                &mut chain,
                Instant::ORIGIN,
                &mut changes,
                &mut 0,
            )
            .await;
            assert_eq!(
                out,
                Outcome::Filled {
                    embedded: 1,
                    denied: 1
                }
            );
            assert_eq!(*saman::lock(&e.sent), [["in the open".to_owned()]]);
            assert!(changes.is_empty(), "{changes:?}");
            assert!(chain.answering("saves"));
        })
    })
    .unwrap();
}

/// An embedder during whose first answer (its vectors, or a failure) the user's deny file breaks.
struct Breaks {
    file: std::path::PathBuf,
    answers: bool,
    sent: std::sync::atomic::AtomicUsize,
}

impl RecordEmbedder for Breaks {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(if_it_may(self, texts, judged))
    }
}

impl Embedder for Breaks {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            self.sent
                .fetch_add(texts.len(), std::sync::atomic::Ordering::SeqCst);
            eitri::fs::write_async(&self.file, "{not json")
                .await
                .unwrap();
            if self.answers {
                Ok(texts.iter().map(|t| Fake::vector(t)).collect())
            } else {
                Err(EmbedError("it went away".to_owned()))
            }
        })
    }

    fn model(&self) -> String {
        "breaks".to_owned()
    }
}

/// The deny file breaks while a round runs, and nothing tells the hub: the next batch is not sent, and a batch that failed
/// does not go to the next embedder of the chain.
#[test]
fn a_round_ends_when_the_deny_file_breaks_in_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for answers in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let db = coord_db(b, dir.path());
                let deny = allow_all(b, dir.path());
                let config = dir.path().join("config");
                eitri::fs::create_dir_all(b, &config).unwrap();
                for n in 0..=BATCH {
                    put(&db, &format!("task:{n}"), None, "one of many", json!({})).await;
                }
                let first = Breaks {
                    file: config.join(norn::deny::DENY_FILE),
                    answers,
                    sent: Default::default(),
                };
                let next = Toy::new("next", true);
                let mut chain = Chain::default();
                chain.sync(&["breaks".to_owned(), "next".to_owned()]);
                let out = fill_chain(
                    &db,
                    &[&first, &next],
                    &deny,
                    &mut chain,
                    Instant::ORIGIN,
                    &mut Vec::new(),
                    &mut 0,
                )
                .await;
                assert!(
                    matches!(&out, Outcome::Stopped { why, .. } if why.contains("deny-list")),
                    "{out:?}"
                );
                assert_eq!(first.sent.load(std::sync::atomic::Ordering::SeqCst), BATCH);
                assert_eq!(next.texts(), Vec::<Vec<String>>::new());
            }
        })
    })
    .unwrap();
}

/// An entity that an old list denies gets no skip row when another list came before the write: nothing would take the row
/// away again, so an entity that is allowed now would wait for its next edit.
#[test]
fn a_skip_judged_by_an_old_deny_list_is_not_written() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord_db(b, dir.path());
            put(&db, "task:a", None, "one", json!({})).await;
            let deny = allow_all(b, dir.path());
            let old = deny.held().vectors().unwrap();
            let skip = async |list: Arc<DenyList>| {
                let deny = deny.clone();
                db.write(meta(), move |tx| {
                    let e = urdr::graph::entity::by_id(tx.sql(), "task:a")?.expect("stored");
                    skip_denied(tx, &deny, &list, "fake", &[(e.n, e.ver)])
                })
                .await
                .unwrap()
            };
            let skips = async || {
                db.read(|c| {
                    Ok(
                        c.query_row("select count(*) from entity_vec_skip", [], |r| {
                            r.get::<_, i64>(0)
                        })?,
                    )
                })
                .await
                .unwrap()
            };

            let config = dir.path().join("config");
            eitri::fs::create_dir_all(b, &config).unwrap();
            let other = json!({"version": 1, "entries": [{"kind": "folder", "path": dir.path().join("den")}]});
            eitri::replace_file(
                b,
                &config.join(norn::deny::DENY_FILE),
                other.to_string().as_bytes(),
            )
            .unwrap();
            deny.set(allow_all(b, dir.path()).held().now());
            assert!(!skip(old).await, "the list that judged is not in force");
            assert_eq!(skips().await, 0);

            assert!(skip(deny.held().vectors().unwrap()).await);
            assert_eq!(skips().await, 1);
        })
    })
    .unwrap();
}

// the perf row `embed-idle-dead-provider` (a TEI down, through the gateway) is `ratatoskr::embed::gate_tests`
