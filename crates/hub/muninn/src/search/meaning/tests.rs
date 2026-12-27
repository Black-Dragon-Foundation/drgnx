//! Meaning search over overlay texts: what a query ranks, what a step embeds, and when the vectors go.
//!
//! test-pattern: handshake (C). The embedder stands for the llama.cpp server; a held step waits on a permit that the
//! test gives, and every wait is bounded.

use super::*;
use crate::search::send::{Gate, NotOfFiles};

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use hrafn::KeyKind;
use hrafn::aside::Body;
use hrafn::files::Caller;
use hrafn_embed::fingerprint::Identity;
use tokio::sync::Semaphore;
use urdr::graph::search::{BoxFuture, EmbedError};

/// The texts of these tests are no project's files.
fn gate() -> Gate {
    Gate::not_of_files(NotOfFiles::Eval)
}

const FP: Fingerprint = Fingerprint([1; 32]);
const DIMS: u32 = 8;

/// Keeps each text it got; with `held`, a batch waits for a permit.
#[derive(Default)]
struct Engine {
    got: Mutex<Vec<String>>,
    held: Option<Semaphore>,
}

impl DocEmbedder for Engine {
    fn identity(&self) -> Option<Identity> {
        None
    }

    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async { Err(EmbedError("not asked".into())) })
    }

    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            saman::lock(&self.got).extend_from_slice(texts);
            if let Some(held) = &self.held {
                held.acquire().await.unwrap().forget();
            }
            Ok(texts.iter().map(|_| vec![0.5; DIMS as usize]).collect())
        })
    }
}

struct Rig {
    dir: tempfile::TempDir,
    cache: VectorCache,
    set: Arc<ParserSet>,
    engine: Arc<Engine>,
}

impl Rig {
    fn new(b: &saman::Blocking, engine: Engine) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let cache =
            VectorCache::open_writer(b, &dir.path().join("vectors"), &FP.hex(), "{}").unwrap();
        Rig {
            dir,
            cache,
            set: Arc::new(ParserSet::text_only()),
            engine: Arc::new(engine),
        }
    }

    fn by(&self) -> Option<By<'_>> {
        Some(By {
            fp: FP,
            set: &self.set,
            counter: None,
            cache: &self.cache,
        })
    }

    /// The asides of an agent whose overlay holds OVERLAY (none as the text: deleted) and whose editor holds UNSAVED;
    /// a path that starts with `secret` is denied.
    fn asides(
        &self,
        b: &saman::Blocking,
        overlay: &[(&str, Option<&str>)],
        unsaved: &[(&str, &str)],
    ) -> Asides {
        let body = |t: &Option<&str>| match t {
            Some(t) => Body::Text(Arc::from(t.as_bytes())),
            None => Body::Gone,
        };
        Asides::of(
            b,
            self.dir.path(),
            Caller::Agent,
            overlay
                .iter()
                .map(|(p, t)| (p.to_string(), body(t)))
                .collect(),
            unsaved
                .iter()
                .map(|(p, t)| (p.to_string(), Arc::from(t.as_bytes())))
                .collect(),
            &|_, p| !p.starts_with("secret"),
        )
    }

    async fn step(&self, meaning: &Arc<Meaning>, plan: Plan) {
        let project = PathBuf::from("/project");
        if let Some(step) = meaning.queue(&project, FP, plan.missing, self.engine.clone(), gate()) {
            step.await;
        }
    }

    fn got(&self) -> Vec<String> {
        saman::lock(&self.engine.got).clone()
    }
}

fn owner() -> Owner {
    Owner {
        session: "s1".into(),
        worktree: PathBuf::from("/project"),
    }
}

fn run<F: Future<Output = ()>>(f: impl FnOnce(&saman::Blocking) -> F) {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(f(b));
    })
    .unwrap();
}

fn ranked(plan: &Plan) -> Vec<&str> {
    let mut paths: Vec<&str> = plan.extra.chunks.iter().map(|c| c.path.as_str()).collect();
    paths.dedup();
    paths
}

fn hidden(plan: &Plan) -> Vec<&str> {
    let mut paths: Vec<&str> = plan.extra.hidden.iter().map(String::as_str).collect();
    paths.sort_unstable();
    paths
}

#[test]
fn an_overlay_text_ranks_after_one_step_and_not_before() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(b, &[("a.txt", Some("the new words\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let first = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            assert_eq!(first.unranked, ["a.txt"]);
            assert_eq!(hidden(&first), ["a.txt"]);
            assert_eq!(ranked(&first), Vec::<&str>::new());
            assert_eq!(first.missing.len(), 1);
            rig.step(&meaning, first).await;
            assert_eq!(rig.got().len(), 1);
            assert!(rig.got()[0].contains("the new words"), "{:?}", rig.got());
            let then = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            assert_eq!(then.unranked, Vec::<String>::new());
            assert_eq!(ranked(&then), ["a.txt"]);
            assert_eq!(then.missing, Vec::new());
        }
    });
}

#[test]
fn a_chunk_in_the_cache_is_not_embedded_again() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(b, &[("a.txt", Some("the same words\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let first = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            let rows: Vec<([u8; 32], Vec<f32>)> = first
                .missing
                .iter()
                .map(|(key, _)| (*key, vec![0.5; DIMS as usize]))
                .collect();
            assert_eq!(rows.len(), 1);
            rig.cache.put(KeyKind::Chunk, DIMS, &rows).await.unwrap();
            let then = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            assert_eq!(ranked(&then), ["a.txt"]);
            assert_eq!(then.missing, Vec::new());
            assert_eq!(meaning.used(), 0, "the cache holds it, not the memory");
        }
    });
}

#[test]
fn without_a_model_of_this_machine_every_changed_text_is_named() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        eitri::fs::write(b, rig.dir.path().join("gone.txt"), "old\n").unwrap();
        let asides = rig.asides(
            b,
            &[("a.txt", Some("new\n")), ("gone.txt", None)],
            &[("u.txt", "typed\n")],
        );
        async move {
            let meaning = Meaning::new(MEMORY_LIMIT);
            let plan = meaning.rank(&owner(), &asides, None).await.unwrap();
            assert_eq!(hidden(&plan), ["a.txt", "gone.txt", "u.txt"]);
            // A removed file has no text to rank: its base hits are hidden, and it is not named.
            assert_eq!(plan.unranked, ["a.txt", "u.txt"]);
            assert_eq!(plan.missing, Vec::new());
        }
    });
}

#[test]
fn neither_an_unsaved_text_nor_a_denied_path_reaches_the_engine() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(
            b,
            &[
                ("a.txt", Some("mine\n")),
                ("secret.txt", Some("hidden words\n")),
            ],
            &[("u.txt", "typed words\n")],
        );
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let plan = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            assert_eq!(plan.unranked, ["a.txt", "u.txt"]);
            rig.step(&meaning, plan).await;
            assert_eq!(rig.got().len(), 1);
            assert!(rig.got()[0].contains("mine"), "{:?}", rig.got());
        }
    });
}

#[test]
fn a_step_embeds_nothing_that_no_overlay_wants_any_more() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(b, &[("a.txt", Some("soon gone\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let plan = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            let project = PathBuf::from("/project");
            let step = meaning.queue(&project, FP, plan.missing, rig.engine.clone(), gate());
            assert!(step.is_some());
            assert_eq!(meaning.owners(), [owner()]);
            // the overlay ends before the step runs
            meaning.retain(|_, _| false);
            step.unwrap().await;
            assert_eq!(rig.got(), Vec::<String>::new());
            assert_eq!(meaning.used(), 0);
            assert_eq!(meaning.owners(), []);
        }
    });
}

#[test]
fn the_vectors_of_a_path_go_when_the_overlay_drops_it() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let both = rig.asides(
            b,
            &[("a.txt", Some("one\n")), ("b.txt", Some("two\n"))],
            &[],
        );
        let one = rig.asides(b, &[("a.txt", Some("one\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let plan = meaning.rank(&owner(), &both, rig.by()).await.unwrap();
            rig.step(&meaning, plan).await;
            let two = meaning.used();
            assert!(two > 0);
            meaning.rank(&owner(), &one, rig.by()).await.unwrap();
            assert_eq!(meaning.used(), two / 2);
            meaning.retain(|_, _| false);
            assert_eq!(meaning.used(), 0);
        }
    });
}

#[test]
fn at_the_limit_the_file_is_named_and_nothing_more_is_embedded() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(b, &[("a.txt", Some("too big\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(10));
            let plan = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            rig.step(&meaning, plan).await;
            assert_eq!(rig.got().len(), 1);
            assert_eq!(meaning.used(), 0);
            let then = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            assert_eq!(then.unranked, ["a.txt"]);
            assert_eq!(then.missing, Vec::new());
        }
    });
}

#[test]
fn a_query_does_not_wait_for_a_step_and_one_step_runs_at_a_time() {
    run(|b| {
        let rig = Rig::new(
            b,
            Engine {
                held: Some(Semaphore::new(0)),
                ..Engine::default()
            },
        );
        let asides = rig.asides(b, &[("a.txt", Some("held\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let project = PathBuf::from("/project");
            let plan = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            let step = meaning
                .queue(
                    &project,
                    FP,
                    plan.missing.clone(),
                    rig.engine.clone(),
                    gate(),
                )
                .expect("no step runs yet");
            assert!(
                meaning
                    .queue(&project, FP, plan.missing, rig.engine.clone(), gate())
                    .is_none(),
                "a step runs for this project"
            );
            let running = crate::clock::spawn("test:step", step);
            // the step is held in the engine: a query is still answered
            let during = stund::timeout(
                Duration::from_secs(20),
                meaning.rank(&owner(), &asides, rig.by()),
            )
            .await
            .expect("the query waited for the step")
            .unwrap();
            assert_eq!(during.unranked, ["a.txt"]);
            rig.engine.held.as_ref().unwrap().add_permits(1);
            stund::timeout(Duration::from_secs(20), running)
                .await
                .expect("the step ends")
                .unwrap();
            assert_eq!(rig.got().len(), 1);
        }
    });
}

#[test]
fn a_step_that_is_dropped_leaves_the_project_free_for_the_next_one() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(b, &[("a.txt", Some("again\n"))], &[]);
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let project = PathBuf::from("/project");
            let plan = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            drop(meaning.queue(
                &project,
                FP,
                plan.missing.clone(),
                rig.engine.clone(),
                gate(),
            ));
            let next = meaning.queue(&project, FP, plan.missing, rig.engine.clone(), gate());
            next.expect("the dropped step does not count").await;
            assert_eq!(rig.got().len(), 1);
        }
    });
}

/// A step runs after the question that queued it, in the engine's turn: a list that moved since sends none of its texts.
#[test]
fn a_step_asks_its_projects_list_before_it_sends() {
    run(|b| {
        let rig = Rig::new(b, Engine::default());
        let asides = rig.asides(b, &[("a.txt", Some("a secret line\n"))], &[]);
        // a list that says something else: one that says the same is no move
        let home = tempfile::tempdir().unwrap();
        let other = Arc::new(norn::deny::DenyList::load(b, home.path(), home.path()));
        async move {
            let meaning = Arc::new(Meaning::new(MEMORY_LIMIT));
            let plan = meaning.rank(&owner(), &asides, rig.by()).await.unwrap();
            let project = PathBuf::from("/project");
            let deny = norn::deny::SharedDeny::empty();
            let sends = crate::search::sources::Sends::new(deny.clone(), deny.held().now());
            let gate = Gate::of_project(Arc::new(sends));
            let step = meaning.queue(&project, FP, plan.missing, rig.engine.clone(), gate);
            deny.set(other);
            step.expect("a step").await;
            assert_eq!(rig.got(), Vec::<String>::new());
        }
    });
}
