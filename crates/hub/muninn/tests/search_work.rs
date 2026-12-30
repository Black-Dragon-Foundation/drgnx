//! The vector work of the files and of the history over random events: saves, commits, refused messages, engine stops
//! and restarts. After each event the count, the end and the old list of missing keys must agree; at the end nothing is
//! missing, or a refusal says why.
//!
//! The code store, the history, the git and the vector cache are the real ones; what stands in is an embedder. Each run
//! has its seed, which every failure names.
//!
//! test-pattern: pure (D): no permits and no clock; the time a step sees is an argument.
#![cfg(feature = "test-hooks")]

use crate::search_history::{Repo, chain_over, filter, quiet_cache};
use hrafn::work::{Cursor, End, Files, Needs, end};
use hrafn::{CodeStore, KeyKind, QuantRow, VectorCache};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use muninn::search::caches::CacheSet;
use muninn::search::engine::TOO_LONG;
use muninn::search::history::History;
use muninn::search::send::Gate;
use muninn::search::sources::{FillOutcome, Item, Source, SourceChain, SourceKind};
use muninn::search::{EMBED_TEXT_VERSION, TEST_TINY};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use urdr::graph::search::{BoxFuture, EmbedError};

const SEEDS: u64 = 500;
const DIMS: usize = 8;
/// The message that a source refuses as too long.
const LONG: &str = "long words";
/// The commits of the repository, oldest first: each run takes a longer part of them.
const MESSAGES: [&str; 6] = [
    "first words",
    "second words",
    "long words",
    "fourth words",
    "fifth words",
    "sixth words",
];
const FILES: [&str; 3] = ["a.txt", "b.txt", "c.txt"];

/// An embedder that can stop, and that refuses [`LONG`].
struct Stops {
    ident: Identity,
    down: AtomicBool,
}

impl Source for Stops {
    fn id(&self) -> &str {
        "e"
    }
    fn kind(&self) -> SourceKind {
        SourceKind::Embed
    }
    fn identity(&self) -> Option<Identity> {
        Some(self.ident.clone())
    }
    fn may_send_text(&self) -> bool {
        true
    }
    fn max_batch(&self) -> usize {
        4
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        keys: &'a [[u8; 32]],
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            if self.down.load(Ordering::SeqCst) {
                return Err(EmbedError("the engine stopped".into()));
            }
            if items.iter().any(|(_, _, t)| t.contains(LONG)) {
                return Err(EmbedError(format!("{TOO_LONG}: {LONG}")));
            }
            Ok(vec![vec![0.5; DIMS]; items.len()])
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.ident.clone()) })
    }
}

/// xorshift64: the events of one seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// One run: a code store and a history on the same model's cache, with a chain and a cursor for each.
struct Run {
    store: CodeStore,
    history: History,
    cache: Arc<VectorCache>,
    source: Arc<Stops>,
    files: (SourceChain, Cursor),
    commits: (SourceChain, Cursor),
    /// The text of each file, by the number of its last save.
    saved: [u64; 3],
    /// The commits of [`MESSAGES`] the refs hold.
    head: usize,
    now: stund::Instant,
    seed: u64,
}

fn chain(source: &Arc<Stops>) -> (SourceChain, Cursor) {
    let chain = chain_over(&source.ident, source.clone());
    (chain, Cursor::default())
}

fn open_history(b: &saman::Blocking, r: &Repo, state: &Path) -> History {
    History::open(
        b,
        &state.join("history.db"),
        &r.root,
        muninn::parse_worker::test_parsers(b),
    )
    .unwrap()
}

/// The files with the saves of SAVED, listed and read into STORE.
async fn save(store: &CodeStore, saved: [u64; 3]) {
    let listed: Vec<hrafn::Listed> = FILES
        .iter()
        .zip(saved)
        .map(|(path, n)| hrafn::Listed {
            path: (*path).into(),
            blob: format!("{path}-{n}"),
            class: hrafn::Class::Code,
            lang: hrafn::Lang::TEXT,
            generated: false,
            embed: true,
            size: 1,
            digest: None,
            parsed: true,
        })
        .collect();
    let read = hrafn::read_with(move |_, path| {
        let i = FILES.iter().position(|f| *f == path).unwrap_or(0);
        Ok(format!("the words of {path} at save {}\n", saved[i]).into_bytes())
    });
    hrafn::refresh(store, &listed, &read, &[]).await.unwrap();
}

impl Run {
    /// One step of the files and one of the history.
    async fn step(&mut self) -> (FillOutcome, FillOutcome) {
        let files = Files {
            store: &self.store,
            order: &[],
        };
        let (chain, cursor) = &mut self.files;
        let a = chain
            .step(&files, cursor, &self.cache, self.now, &mut 0)
            .await
            .unwrap();
        let (chain, cursor) = &mut self.commits;
        let b = chain
            .step(&self.history, cursor, &self.cache, self.now, &mut 0)
            .await
            .unwrap();
        (a, b)
    }

    /// The count and the end of each owner agree, and each agrees with a second way to find the missing keys.
    async fn agree(&self) {
        let seed = self.seed;
        let files = Files {
            store: &self.store,
            order: &[],
        };
        let count = files.count(&self.cache).await.unwrap();
        let listed = hrafn::missing(&self.store, &self.cache, 10_000)
            .await
            .unwrap();
        assert_eq!(count.missing, listed.len() as u64, "seed {seed}: the files");
        let end_of = end(&files, &self.cache).await.unwrap();
        assert_eq!(
            end_of,
            if count.missing == 0 {
                End::Complete
            } else {
                End::Work
            },
            "seed {seed}: the end of the files"
        );
        let keys: Vec<[u8; 32]> = MESSAGES[..self.head]
            .iter()
            .map(|m| hrafn::chunk_key(m))
            .collect();
        let has = self.cache.has(KeyKind::Chunk, &keys).await.unwrap();
        let lacking = has.iter().filter(|x| !**x).count() as u64;
        let count = self.history.count(&self.cache).await.unwrap();
        assert_eq!(count.needed, keys.len() as u64, "seed {seed}: needed");
        assert_eq!(
            count.missing + count.refused,
            lacking,
            "seed {seed}: {count:?}"
        );
        assert_eq!(
            end(&self.history, &self.cache).await.unwrap(),
            if count.missing == 0 {
                End::Complete
            } else {
                End::Work
            },
            "seed {seed}: the end of the history"
        );
    }

    /// Stops no more, and the time of each wait has passed: fills until nothing is left.
    async fn drain(&mut self) {
        self.source.down.store(false, Ordering::SeqCst);
        for _ in 0..100 {
            self.now += Duration::from_secs(3600);
            if self.step().await == (FillOutcome::Nothing, FillOutcome::Nothing) {
                break;
            }
        }
        self.agree().await;
        let files = Files {
            store: &self.store,
            order: &[],
        };
        let count = files.count(&self.cache).await.unwrap();
        assert_eq!(count.missing, 0, "seed {}: {count:?}", self.seed);
        let count = self.history.count(&self.cache).await.unwrap();
        let long = MESSAGES[..self.head].iter().filter(|m| **m == LONG).count();
        assert_eq!(
            (count.missing, count.refused),
            (0, long as u64),
            "seed {}: {count:?}",
            self.seed
        );
    }
}

#[test]
fn random_work_ends_or_names_its_wait() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let r = Repo::new(b);
            let shas: Vec<String> = MESSAGES
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    r.file(b, "a.txt", &format!("{i}\n"), m);
                    r.head(b)
                })
                .collect();
            let filter = filter(b, &r);
            let mut record = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
            record.model_id = "work".into();
            let ident = Identity::new(record, "work");
            for seed in 1..=SEEDS {
                let state = tempfile::tempdir().unwrap();
                let caches = CacheSet::default().of(state.path());
                let cache = quiet_cache(&caches, &ident).await;
                let source = Arc::new(Stops {
                    ident: ident.clone(),
                    down: AtomicBool::new(false),
                });
                let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                let mut run = Run {
                    store: CodeStore::open(b, &state.path().join("code.db")).unwrap(),
                    history: open_history(b, &r, state.path()),
                    cache,
                    files: chain(&source),
                    commits: chain(&source),
                    source,
                    saved: [0; 3],
                    head: 1 + rng.below(3) as usize,
                    now: eykt::clock::now(),
                    seed,
                };
                save(&run.store, run.saved).await;
                r.ok(b, &["update-ref", "refs/heads/main", &shas[run.head - 1]]);
                run.history.sync(&filter, 0, None).await.unwrap();
                run.agree().await;
                let mut commits = 0;
                for _ in 0..8 {
                    match rng.below(6) {
                        0 => {
                            run.saved[rng.below(3) as usize] += 1;
                            save(&run.store, run.saved).await;
                        }
                        1 if commits < 1 && run.head < MESSAGES.len() => {
                            commits += 1;
                            run.head += 1 + rng.below((MESSAGES.len() - run.head) as u64) as usize;
                            r.ok(b, &["update-ref", "refs/heads/main", &shas[run.head - 1]]);
                            run.history.sync(&filter, 0, None).await.unwrap();
                        }
                        2 => {
                            let down = !run.source.down.load(Ordering::SeqCst);
                            run.source.down.store(down, Ordering::SeqCst);
                        }
                        3 => {
                            run.history.close().await;
                            run.store.closer().close();
                            drop(run.store);
                            run.store = CodeStore::open(b, &state.path().join("code.db")).unwrap();
                            run.history = open_history(b, &r, state.path());
                            run.files = chain(&run.source);
                            run.commits = chain(&run.source);
                        }
                        _ => {
                            run.now += Duration::from_secs(120);
                            run.step().await;
                        }
                    }
                    run.agree().await;
                }
                run.drain().await;
                run.history.close().await;
                caches.close().await;
            }
        })
    })
    .unwrap()
}
