//! Recall: rules in every brief, a task's dead ends first, no authority for the episodic tier, entities found by an alias,
//! and nothing forgotten or only proposed.
//! test-pattern: D (a temp org folder and work.db; the records as the hub reads them).

use super::*;
use crate::records::adopt::tests::put;
use crate::records::fixture::{Fix, fixed};
use norn::lifecycle::validity::State;
use norn::write::memory::{MemoryFields, Source, entity_write};
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta};

struct Fake {
    files: Vec<PathBuf>,
    episodic: Vec<(String, String)>,
}

impl Search for Fake {
    fn files<'a>(&'a self, _: &'a Path, _: &'a str, _: usize) -> Boxed<'a, Vec<PathBuf>> {
        Box::pin(async move { self.files.clone() })
    }

    fn episodic<'a>(&'a self, _: &'a str, _: usize) -> Boxed<'a, Vec<(String, String)>> {
        Box::pin(async move { self.episodic.clone() })
    }
}

fn none() -> Fake {
    Fake {
        files: Vec::new(),
        episodic: Vec::new(),
    }
}

fn user() -> TxMeta {
    TxMeta::new("user", Class::User, "test")
}

fn fields(name: &str, body: &str, authority: Authority) -> MemoryFields {
    MemoryFields {
        name: name.into(),
        mem_type: MemType::Project,
        description: format!("what {name} says"),
        body: body.into(),
        why: None,
        how: None,
        source: Source {
            session: None,
            actor: "user".into(),
            words: (authority == Authority::Rule).then(|| "the user's words".to_owned()),
        },
        scope: Scope::Org,
        authority,
        anchors: Vec::new(),
        do_not_recall: false,
        derived_from: Vec::new(),
    }
}

async fn write_mem(f: &Fix, name: &str, body: &str, authority: Authority) -> String {
    let (n, b) = (name.to_owned(), body.to_owned());
    f.db.write(user(), move |tx| {
        let caller = norn::lifecycle::caller_of(tx);
        Ok(mem::write(tx, fields(&n, &b, authority), None, &caller)?.id)
    })
    .await
    .unwrap()
}

fn q(query: &str, root: &Path) -> RecallQuery {
    RecallQuery {
        query: Some(query.into()),
        task: None,
        k: 5,
        tier: Tier::Records,
        root: Some(root.to_path_buf()),
        scope: None,
        kept: Default::default(),
    }
}

#[test]
fn a_rule_is_in_the_brief_for_any_task_and_a_fact_about_another_crate_is_not() {
    saman::block_on_current(async move {
        let f = fixed().await;
        write_mem(
            &f,
            "never-force",
            "Never force a push to the release branch of the monorepo.",
            Authority::Rule,
        )
        .await;
        write_mem(
            &f,
            "norn-kinds",
            "The norn crate keeps the closed list of entity kinds for memory records.",
            Authority::Fact,
        )
        .await;
        write_mem(
            &f,
            "starf-lanes",
            "The starf crate renders the lane briefs for builders in a plan.",
            Authority::Fact,
        )
        .await;
        let text = brief(
            &f.db,
            &none(),
            BriefQuery {
                root: Some(f.root.clone()),
                task_title: Some("norn entity kinds".into()),
                ..BriefQuery::default()
            },
        )
        .await
        .unwrap();
        assert!(text.contains("never-force"), "the rule: {text}");
        assert!(
            text.contains("norn-kinds"),
            "the fact for this work: {text}"
        );
        assert!(
            !text.contains("starf-lanes"),
            "a fact about another crate: {text}"
        );
        // the rule is there for a task that matches nothing
        let other = brief(
            &f.db,
            &none(),
            BriefQuery {
                root: Some(f.root.clone()),
                task_title: Some("unrelated gardening".into()),
                ..BriefQuery::default()
            },
        )
        .await
        .unwrap();
        assert!(
            other.contains("never-force") && !other.contains("norn-kinds"),
            "{other}"
        );
    })
}

#[test]
fn a_tasks_dead_end_is_its_first_recall_hit() {
    saman::block_on_current(async move {
        let f = fixed().await;
        write_mem(
            &f,
            "memory-store",
            "A single store keeps every memory record for recall of the agents.",
            Authority::Fact,
        )
        .await;
        f.db.write(user(), |tx| {
            entity::create(
                tx,
                EntityNew {
                    id: "task:t1".into(),
                    kind: "task".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some("memory".into()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: serde_json::json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            let caller = norn::lifecycle::caller_of(tx);
            mem::dead_end_add(
                tx,
                "task:t1",
                "Tried a second vector store; it doubled the index.",
                &[],
                &caller,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let mut query = q("memory store", &f.root);
        query.task = Some("task:t1".into());
        let hits = recall(&f.db, &none(), query).await.unwrap();
        assert_eq!(hits[0].kind, "dead_end", "{hits:?}");
        assert!(hits.iter().any(|h| h.kind == "memory"), "{hits:?}");
    })
}

#[test]
fn the_brief_costs_the_same_for_one_hundred_and_fifty_memories_and_points_to_recall() {
    saman::block_on_current(async move {
        let f = fixed().await;
        for i in 0..150 {
            write_mem(
                &f,
                &format!("rule-number-{i}"),
                &format!("Always do the thing number {i} the way the user said, and tell the user when it fails."),
                Authority::Rule,
            )
            .await;
        }
        let text = brief(
            &f.db,
            &none(),
            BriefQuery {
                root: Some(f.root.clone()),
                ..BriefQuery::default()
            },
        )
        .await
        .unwrap();
        let cap = 600 + BRIEF_RULES_BYTES + BRIEF_USER_BYTES + BRIEF_FACTS_BYTES;
        assert!(text.len() <= cap, "{} bytes over {cap}: {text}", text.len());
        assert!(text.contains("memory op=recall"), "{text}");
        assert!(text.contains(" more: `memory op=recall`"), "{text}");
        assert!(!text.contains("memory_recall"), "{text}");
    })
}

/// An embedder whose every text is the unit vector 0 of 16, or that does not answer.
struct Vecs {
    down: bool,
}

fn unit(i: usize) -> Vec<f32> {
    let mut v = vec![0.0; 16];
    v[i] = 1.0;
    v
}

impl urdr::graph::search::Embedder for Vecs {
    /// A question is vector 0 only in its instruction form; the documents' path (`embed`) never sees an instruction.
    fn embed_query<'a>(
        &'a self,
        _q: &'a str,
        instruction: Option<&'a str>,
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<f32>, urdr::graph::search::EmbedError>> {
        Box::pin(async move {
            if self.down {
                return Err(urdr::graph::search::EmbedError("refused".into()));
            }
            match instruction {
                Some(t) if t == MEMORY_QUERY_TASK => Ok(unit(0)),
                _ => Ok(unit(2)),
            }
        })
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<Vec<f32>>, urdr::graph::search::EmbedError>>
    {
        Box::pin(async move {
            if self.down {
                return Err(urdr::graph::search::EmbedError("refused".into()));
            }
            Ok(texts.iter().map(|_| unit(0)).collect())
        })
    }

    fn model(&self) -> String {
        "fake".into()
    }
}

/// A search with no files whose meaning route reads the records' vectors through [`Vecs`].
struct Meaning {
    db: CoordDb,
    down: bool,
}

impl Search for Meaning {
    fn files<'a>(&'a self, _: &'a Path, _: &'a str, _: usize) -> Boxed<'a, Vec<PathBuf>> {
        Box::pin(async { Vec::new() })
    }

    fn meaning<'a>(&'a self, query: &'a str, k: usize) -> Boxed<'a, Meant> {
        Box::pin(async move {
            let e = Vecs { down: self.down };
            meaning_over(&self.db, &[&e], query, k).await
        })
    }
}

/// The memory ID has the vector VEC of the model `fake`.
async fn give_vector(f: &Fix, id: &str, vec: Vec<f32>) {
    let id = id.to_owned();
    f.db.write(user(), move |tx| {
        let n = entity::by_id(tx.sql(), &id)?.expect("the memory").n;
        urdr::graph::search::vec_put(tx, n, "fake", &vec).map_err(CoordError::from)?;
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn a_memory_is_found_by_meaning_when_no_word_of_the_question_is_in_it() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let near = write_mem(
            &f,
            "slot-queue",
            "The desktop takes each build run in turn, one at a time.",
            Authority::Fact,
        )
        .await;
        let far = write_mem(
            &f,
            "gardening-tips",
            "Water the tomatoes in the early morning before the sun is high.",
            Authority::Fact,
        )
        .await;
        give_vector(&f, &near, unit(0)).await;
        // a question worded without the instruction would be vector 2: the far memory, never the near one
        give_vector(&f, &far, unit(2)).await;
        let search = Meaning {
            db: f.db.clone(),
            down: false,
        };
        let meant = search.meaning("zzqx", 5).await;
        assert_eq!(meant.ids.first(), Some(&near), "{meant:?}");
        assert_eq!(meant.lag, None);
        // recall fuses the route: no keyword of the question is in the memory, and it is a hit by meaning
        let hits = recall(&f.db, &search, q("zzqx", &f.root)).await.unwrap();
        let hit = hits
            .iter()
            .find(|h| h.id == near)
            .expect("a hit by meaning");
        assert!(hit.routes.contains(&"meaning"), "{:?}", hit.routes);
        assert!(!hit.routes.contains(&"keyword"), "{:?}", hit.routes);
    })
}

#[test]
fn recall_says_when_meaning_lags_and_answers_by_keywords() {
    saman::block_on_current(async move {
        let f = fixed().await;
        write_mem(
            &f,
            "slot-queue",
            "The slot queue holds every build run of the desktop.",
            Authority::Fact,
        )
        .await;
        // an embedder that does not answer
        let down = Meaning {
            db: f.db.clone(),
            down: true,
        };
        let hits = recall(&f.db, &down, q("slot queue", &f.root))
            .await
            .unwrap();
        assert!(
            hits.iter()
                .any(|h| h.kind == "memory" && h.routes.contains(&"keyword"))
        );
        let note = hits
            .iter()
            .find(|h| h.kind == "note")
            .expect("the lag is said");
        assert!(
            note.line.contains("meaning lags: keywords only"),
            "{}",
            note.line
        );
        // an embedder that answers, but the memory has no vector yet
        let up = Meaning {
            db: f.db.clone(),
            down: false,
        };
        let hits = recall(&f.db, &up, q("slot queue", &f.root)).await.unwrap();
        let note = hits
            .iter()
            .find(|h| h.kind == "note")
            .expect("the lag is said");
        assert!(note.line.contains("no vector yet"), "{}", note.line);
    })
}

#[test]
fn an_episodic_hit_has_no_authority_and_is_not_in_the_brief() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let search = Fake {
            files: Vec::new(),
            episodic: vec![(
                "session:s1".into(),
                "we once tried the zebra approach".into(),
            )],
        };
        let mut query = q("zebra approach", &f.root);
        query.tier = Tier::Episodic;
        let hits = recall(&f.db, &search, query).await.unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            (hits[0].kind.as_str(), hits[0].authority),
            ("episodic", None)
        );
        // the records tier never asks the transcripts
        let hits = recall(&f.db, &search, q("zebra approach", &f.root))
            .await
            .unwrap();
        assert!(hits.is_empty(), "{hits:?}");
        let text = brief(
            &f.db,
            &search,
            BriefQuery {
                root: Some(f.root.clone()),
                first_message: Some("zebra approach".into()),
                ..BriefQuery::default()
            },
        )
        .await
        .unwrap();
        assert!(!text.contains("zebra"), "{text}");
    })
}

#[test]
fn a_description_query_finds_the_entity_by_its_alias() {
    saman::block_on_current(async move {
        let f = fixed().await;
        f.db.write(user(), |tx| {
            let caller = norn::lifecycle::caller_of(tx);
            entity_write(
                tx,
                "ratatoskr",
                vec!["the hub".into()],
                vec!["runs checks on the desktop through the slot queue".into()],
                &caller,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        write_mem(
            &f,
            "hub-store",
            "The ratatoskr process keeps one store for all the records.",
            Authority::Fact,
        )
        .await;
        write_mem(
            &f,
            "other-note",
            "Gardening notes about tomatoes and the weather in spring.",
            Authority::Fact,
        )
        .await;
        let hits = recall(
            &f.db,
            &none(),
            q("the thing that runs checks on the desktop", &f.root),
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].line.starts_with("hub-store"), "{hits:?}");
        assert!(hits[0].routes.contains(&"entity"), "{hits:?}");
    })
}

#[test]
fn a_forgotten_memory_is_not_recalled() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let id = write_mem(
            &f,
            "old-fact",
            "Hrafn embeds the newer edits at query time for recall.",
            Authority::Fact,
        )
        .await;
        assert_eq!(
            recall(&f.db, &none(), q("hrafn embeds", &f.root))
                .await
                .unwrap()
                .len(),
            1
        );
        let i = id.clone();
        f.db.write(user(), move |tx| {
            let caller = norn::lifecycle::caller_of(tx);
            mem::forget(tx, &i, "it was wrong", &caller)?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            recall(&f.db, &none(), q("hrafn embeds", &f.root))
                .await
                .unwrap()
                .is_empty()
        );
        let m =
            f.db.read(move |c| Ok(mem::read(c, &id).unwrap().unwrap()))
                .await
                .unwrap();
        assert!(matches!(m.state, State::Invalid { .. }));
    })
}

#[test]
fn a_captured_candidate_is_not_recalled_before_it_is_confirmed() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let id =
            f.db.write(user(), |tx| {
                let caller = norn::lifecycle::caller_of(tx);
                let mut m = fields(
                    "cand",
                    "The captured note says Hrafn embeds edits at query time.",
                    Authority::Observation,
                );
                m.source.actor = "agent:s".into();
                let w = mem::write(
                    tx,
                    m,
                    Some(norn::lifecycle::validity::CandidateWhy::UserCorrection),
                    &caller,
                )?;
                Ok(w.id)
            })
            .await
            .unwrap();
        assert!(
            recall(&f.db, &none(), q("hrafn embeds", &f.root))
                .await
                .unwrap()
                .is_empty()
        );
        f.db.write(user(), move |tx| {
            let caller = norn::lifecycle::caller_of(tx);
            mem::confirm(tx, &id, &caller)?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            recall(&f.db, &none(), q("hrafn embeds", &f.root))
                .await
                .unwrap()
                .len(),
            1
        );
    })
}

#[test]
fn a_file_hit_of_a_memory_adds_no_route_because_a_memory_has_no_file_mirror() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let text = "---\nname: slow-link\ndescription: The desktop link is slow\nmetadata:\n  node_type: memory\n  type: reference\n---\nBuilds travel over a slow link to the desktop.\n";
        let p = put(&f, "kb/memory/slow-link.md", text).await;
        crate::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        let search = Fake {
            files: vec![p],
            episodic: Vec::new(),
        };
        // no word of the query is in the memory, and the memory is a record only: Hrafn's file maps to no record
        // (the meaning route is the vector one, tested with the memory vectors)
        let hits = recall(&f.db, &search, q("zzz", &f.root)).await.unwrap();
        assert!(hits.is_empty(), "{hits:?}");
    })
}

#[test]
fn research_recall_ranks_findings_with_grade_and_source() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let text = "# A study\n\n1. Keyword search wins on exact names [S1].\n2. Vectors win on descriptions [S2].\n\n## Sources\n\n- S1 https://example.org/one\n- S2 https://example.org/two (snippets)\n";
        let p = put(&f, "docs/research/drgnx/2026-11-28-a.md", text).await;
        crate::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        let hits = research_recall(
            &f.db,
            &none(),
            Some(&f.root),
            "keyword exact names",
            5,
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].grade, Grade::FirstHand);
        assert_eq!(hits[0].sources, ["https://example.org/one"]);
        let weak = research_recall(
            &f.db,
            &none(),
            Some(&f.root),
            "vectors descriptions",
            5,
            Some(Grade::Secondhand),
            None,
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(weak.len(), 1, "snippets are second-hand: {weak:?}");
        let none_ = research_recall(
            &f.db,
            &none(),
            Some(&f.root),
            "vectors descriptions",
            5,
            Some(Grade::Vendor),
            None,
            Default::default(),
        )
        .await
        .unwrap();
        assert!(none_.is_empty());
    })
}

#[test]
fn a_memory_that_the_deny_list_keeps_out_is_in_no_answer_and_is_counted() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let kept_id = write_mem(
            &f,
            "secret-rule",
            "Never force a push of the secret release branch.",
            Authority::Rule,
        )
        .await;
        write_mem(
            &f,
            "open-rule",
            "Never force a push of the open release branch.",
            Authority::Rule,
        )
        .await;
        let kept = std::sync::Arc::new(norn::kept::KeptOut::of(&[kept_id.as_str()]));
        let mut asked = q("force push release", &f.root);
        asked.kept = kept.clone();
        let hits = recall(&f.db, &none(), asked).await.unwrap();
        assert!(hits.iter().all(|h| h.id != kept_id), "{hits:?}");
        assert_eq!(hits.len(), 1);
        assert_eq!(kept.left_out(), 1);

        let kept = std::sync::Arc::new(norn::kept::KeptOut::of(&[kept_id.as_str()]));
        let text = brief(
            &f.db,
            &none(),
            BriefQuery {
                root: Some(f.root.clone()),
                kept: kept.clone(),
                ..BriefQuery::default()
            },
        )
        .await
        .unwrap();
        assert!(text.contains("open-rule"), "{text}");
        assert!(!text.contains("secret-rule"), "{text}");
        assert_eq!(kept.left_out(), 1);
    });
}
