//! Tier 2 as a chain of sources per fingerprint (Hrafn redesign Tasks 14 and 15): the cache first, lookup sources that
//! get keys only, the first embedder that answers, the same batch falling through on a failure, a backoff per source, the
//! built-in model only while the main chain idles, open files first, and the battery rule.
//!
//! The chain, the cache, the store and the project are the real ones. What stands in is what is outside them: a remote
//! (`Fake`: a source the test steers and records) and TEI (`ratatoskr-mock embed`, through the gateway).
//!
//! test-pattern: pure (D): time is the `now` each call is given, nothing sleeps.
#![cfg(feature = "test-hooks")]

use crate::search_prefer::{Server, gate, tei, tei_chain};
use hrafn::{CodeStore, KeyKind, QuantRow, VectorCache};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use muninn::embed::is_loopback;
use muninn::search::caches::Caches;
use muninn::search::send::Gate;
use norn::deny::SharedDeny;
/// A test process's vector caches by state directory: `Caches::shared(state)` is the one [`Caches`] of a state while
/// any test holds it (the hub holds its own, [`Caches::new`]).
mod shared_caches {
    use muninn::search::caches::{CacheSet, Caches};
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    static SET: LazyLock<CacheSet> = LazyLock::new(CacheSet::default);

    pub trait Shared {
        fn shared(state: &Path) -> Arc<Caches>;
    }

    impl Shared for Caches {
        fn shared(state: &Path) -> Arc<Caches> {
            SET.of(state)
        }
    }
}
use muninn::search::project::{Project, ProjectSpec};
use muninn::search::sources::{
    DocSource, FillOutcome, Item, Sends, Slot, Source, SourceChain, SourceKind, run_pass,
};
use muninn::search::{DocEmbedder, EMBED_TEXT_VERSION, TEST_TINY};
use serde_json::json;
use shared_caches::Shared as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;
use urdr::graph::search::{BoxFuture, EmbedError};

const DIMS: usize = 8;

fn t0() -> Instant {
    Instant::ORIGIN
}

/// An identity of the tiny test model under another name: its own fingerprint, 8 dims.
fn ident(model: &str) -> Identity {
    let mut r = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
    r.model_id = model.into();
    Identity::new(r, model)
}

/// A source the test steers: up or down, and what reached it is recorded.
struct Fake {
    id: String,
    kind: SourceKind,
    ident: Option<Identity>,
    may_text: bool,
    batch: usize,
    up: AtomicBool,
    /// The texts of each `embed` call, whether it answered or not.
    embeds: Mutex<Vec<Vec<String>>>,
    /// Each `lookup` call: the kind and how many keys (a lookup has no text to carry).
    lookups: Mutex<Vec<(KeyKind, usize)>>,
    /// What a lookup answers from.
    remote: Option<Arc<VectorCache>>,
    /// A text it fails every request on (a text that breaks the server), while it answers the others.
    poison: Option<String>,
    /// Its failure on the poison text is the engine's "over the model's tokens".
    too_long: bool,
    /// What happens elsewhere while the next request is on its way.
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Fake {
    fn requested(&self) {
        let meanwhile = saman::lock(&self.meanwhile).take();
        if let Some(meanwhile) = meanwhile {
            meanwhile();
        }
    }

    fn new(id: &str, kind: SourceKind, ident: Option<Identity>) -> Fake {
        Fake {
            id: id.into(),
            kind,
            ident,
            may_text: matches!(
                kind,
                SourceKind::Embed | SourceKind::LocalEngine | SourceKind::Builtin
            ),
            batch: 8,
            up: AtomicBool::new(true),
            embeds: Mutex::new(Vec::new()),
            lookups: Mutex::new(Vec::new()),
            remote: None,
            poison: None,
            too_long: false,
            meanwhile: Mutex::new(None),
        }
    }

    fn embedder(id: &str, ident: &Identity) -> Arc<Fake> {
        Arc::new(Fake::new(id, SourceKind::Embed, Some(ident.clone())))
    }

    fn down(self: Arc<Self>) -> Arc<Self> {
        self.up.store(false, Ordering::SeqCst);
        self
    }

    fn set_up(&self, up: bool) {
        self.up.store(up, Ordering::SeqCst);
    }

    fn embeds(&self) -> Vec<Vec<String>> {
        saman::lock(&self.embeds).clone()
    }

    fn lookups(&self) -> Vec<(KeyKind, usize)> {
        saman::lock(&self.lookups).clone()
    }
}

impl Source for Fake {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> SourceKind {
        self.kind
    }
    fn identity(&self) -> Option<Identity> {
        self.ident.clone()
    }
    fn may_send_text(&self) -> bool {
        self.may_text
    }
    fn max_batch(&self) -> usize {
        self.batch
    }
    fn lookup<'a>(
        &'a self,
        kind: KeyKind,
        keys: &'a [[u8; 32]],
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move {
            // as a source on a wire: only what the gate let go is a request
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            saman::lock(&self.lookups).push((kind, keys.len()));
            self.requested();
            if !self.up.load(Ordering::SeqCst) {
                return Err(EmbedError(format!("{} is down", self.id)));
            }
            let Some(remote) = &self.remote else {
                return Ok(vec![None; keys.len()]);
            };
            let rows = remote
                .get(kind, keys)
                .await
                .map_err(|e| EmbedError(e.to_string()))?;
            Ok(keys
                .iter()
                .map(|k| rows.iter().find(|r| r.key == *k).cloned())
                .collect())
        })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        let up = self.up.load(Ordering::SeqCst);
        let poisoned = items
            .iter()
            .any(|(_, _, t)| self.poison.as_ref() == Some(t));
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            saman::lock(&self.embeds).push(items.iter().map(|(_, _, t)| t.clone()).collect());
            self.requested();
            if !up {
                return Err(EmbedError(format!("{} is down", self.id)));
            }
            if poisoned && self.too_long {
                return Err(EmbedError(format!(
                    "{}: a text of 9000 tokens",
                    muninn::search::engine::TOO_LONG
                )));
            }
            if poisoned {
                return Err(EmbedError(format!("{} broke on a text", self.id)));
            }
            Ok(vec![vec![0.5; DIMS]; items.len()])
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move {
            self.ident
                .clone()
                .ok_or_else(|| EmbedError("no identity".into()))
        })
    }
}

fn items(range: std::ops::Range<u8>) -> Vec<Item> {
    range
        .map(|i| (KeyKind::Chunk, [i; 32], format!("text{i}")))
        .collect()
}

/// The door to the sources under a deny list that keeps nothing out.
pub(crate) fn sends() -> Arc<Sends> {
    let deny = SharedDeny::empty();
    let judged = deny.held().now();
    Arc::new(Sends::new(deny, judged))
}

fn chain(id: &Identity, sources: &[&Arc<Fake>]) -> SourceChain {
    chain_under(id, sources, sends())
}

fn chain_under(id: &Identity, sources: &[&Arc<Fake>], sends: Arc<Sends>) -> SourceChain {
    SourceChain::new(
        id.fp,
        sources
            .iter()
            .map(|s| Arc::clone(*s) as Arc<dyn Source>)
            .collect(),
        sends,
    )
}

async fn has_all(cache: &VectorCache, range: std::ops::Range<u8>) -> bool {
    let keys: Vec<[u8; 32]> = range.map(|i| [i; 32]).collect();
    cache
        .has(KeyKind::Chunk, &keys)
        .await
        .unwrap()
        .iter()
        .all(|h| *h)
}

/// Pattern D. The user saves another deny list while the texts of a project are on their way. The next request, a lookup of
/// keys too, goes to no source, and no source is at fault; after the project has followed the list, all the texts go.
/// Catches: a request under a list that the texts were not judged under, in each place that sends one.
#[test]
fn a_request_goes_out_only_under_the_list_that_its_texts_were_judged_under() {
    #[derive(Clone, Copy, Debug)]
    enum Moves {
        BeforeAll,
        InTheLookup,
        InTheFirstOfTwoRequests,
        InARequestThatIsThenSplit,
    }
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (moves, lookups, embeds) in [
                (Moves::BeforeAll, 0, 0),
                (Moves::InTheLookup, 1, 0),
                (Moves::InTheFirstOfTwoRequests, 1, 1),
                (Moves::InARequestThatIsThenSplit, 1, 1),
            ] {
                let state = tempfile::tempdir().unwrap();
                let id = ident("list");
                let cache = Caches::shared(state.path()).get(&id).await.unwrap();
                let look = Arc::new(Fake::new("look", SourceKind::Lookup, None));
                let mut e = Fake::new("e", SourceKind::Embed, Some(id.clone()));
                e.batch = 2;
                if matches!(moves, Moves::InARequestThatIsThenSplit) {
                    e.poison = Some("text1".into());
                }
                let e = Arc::new(e);
                let deny = SharedDeny::empty();
                let sends = Arc::new(Sends::new(deny.clone(), deny.held().now()));
                let other = norn::deny::DenyList::load(b, state.path(), state.path());
                let saves: Box<dyn FnOnce() + Send> = {
                    let deny = deny.clone();
                    Box::new(move || deny.set(Arc::new(other)))
                };
                match moves {
                    Moves::BeforeAll => saves(),
                    Moves::InTheLookup => *saman::lock(&look.meanwhile) = Some(saves),
                    Moves::InTheFirstOfTwoRequests | Moves::InARequestThatIsThenSplit => {
                        *saman::lock(&e.meanwhile) = Some(saves);
                    }
                }
                let mut c = chain_under(&id, &[&look, &e], sends.clone());
                let out = c.fill(&cache, &items(0..4), t0()).await;
                assert_eq!(out, FillOutcome::ListMoved, "{moves:?}");
                let asked = (look.lookups().len(), e.embeds().len());
                assert_eq!(asked, (lookups, embeds), "{moves:?}");
                let down = c.status().into_iter().find(|s| s.state == "down");
                assert_eq!(down, None, "{moves:?}");

                assert!(sends.follow(deny.held().now()), "it is another list");
                let out = c.fill(&cache, &items(0..4), t0()).await;
                assert!(matches!(out, FillOutcome::Filled { .. }), "{out:?}");
                let sent = e.embeds()[embeds..].concat();
                assert!(sent.contains(&"text3".to_owned()), "{moves:?}: {sent:?}");
            }
        })
    })
    .unwrap();
}

/// Pattern D. A key the cache has is neither looked up nor embedded: no source is asked.
#[test]
fn cache_hit_sends_nothing() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let id = ident("hit");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        cache
            .put(KeyKind::Chunk, DIMS as u32, &[([1; 32], vec![0.5; DIMS])])
            .await
            .unwrap();
        let (look, e) = (
            Arc::new(Fake::new("look", SourceKind::Lookup, None)),
            Fake::embedder("e", &id),
        );
        let mut c = chain(&id, &[&look, &e]);
        let out = c.fill(&cache, &items(1..2), t0()).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 1,
                from: "cache".into()
            }
        );
        assert!(e.embeds().is_empty() && look.lookups().is_empty());
    })
}

/// Pattern C. Lookup sources are asked first, with keys; only the keys they miss reach the embedder, as texts. TEI is
/// `ratatoskr-mock embed` through the gateway.
#[test]
fn lookup_before_embed() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let dir = tempfile::tempdir().unwrap();
            let server = Server::start(b, dir.path());
            let g = gate(
                b,
                dir.path(),
                json!([tei(&format!("http://127.0.0.1:{}", server.port))]),
            )
            .await;
            let e = g.embedders(&tei_chain()).unwrap().remove(0);
            let id = DocEmbedder::probe(&e).await.unwrap();
            let state = tempfile::tempdir().unwrap();
            let cache = Caches::shared(state.path()).get(&id).await.unwrap();
            // the remote holds the first two keys
            let theirs = tempfile::tempdir().unwrap();
            let remote = Caches::shared(theirs.path()).get(&id).await.unwrap();
            remote
                .put(
                    KeyKind::Chunk,
                    DIMS as u32,
                    &[([0; 32], vec![0.25; DIMS]), ([1; 32], vec![0.75; DIMS])],
                )
                .await
                .unwrap();
            let mut look = Fake::new("look", SourceKind::Lookup, None);
            look.remote = Some(remote);
            let look = Arc::new(look);
            let provider: Arc<dyn Source> = Arc::new(DocSource::new(Arc::new(e)));
            let mut c = SourceChain::new(id.fp, vec![look.clone(), provider], sends());
            let out = c.fill(&cache, &items(0..3), t0()).await;
            assert_eq!(
                out,
                FillOutcome::Filled {
                    n: 3,
                    from: "tei".into()
                }
            );
            assert!(has_all(&cache, 0..3).await);
            assert_eq!(look.lookups(), [(KeyKind::Chunk, 3)], "keys, asked once");
            // the server saw the one text the remote could not answer, and none of the others
            let sent: Vec<String> = server
                .embeds(b)
                .iter()
                .flat_map(|(_, b)| b["inputs"].as_array().cloned().unwrap_or_default())
                .map(|t| t.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(sent, ["text2"], "{sent:?}");
        })
    })
    .unwrap()
}

/// Pattern D. A lookup source never receives a text, even when it claims it may: the wrapper refuses before the source
/// is reached, and the chain ends with nothing to send to.
#[test]
fn lookup_only_source_never_sees_text() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let id = ident("lookup-only");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        // it even states the model, so only the guard stands between it and the text
        let mut look = Fake::new("look", SourceKind::Lookup, Some(id.clone()));
        look.may_text = true;
        let look = Arc::new(look);
        let mut c = chain(&id, &[&look]);
        assert_eq!(
            c.fill(&cache, &items(0..2), t0()).await,
            FillOutcome::AllDown
        );
        assert_eq!(look.lookups(), [(KeyKind::Chunk, 2)]);
        assert!(look.embeds().is_empty(), "text reached a lookup source");
        // and a source that may not send text (a remote not marked trusted) gets none either
        let mut shy = Fake::new("shy", SourceKind::Embed, Some(id.clone()));
        shy.may_text = false;
        let shy = Arc::new(shy);
        let mut c = chain(&id, &[&shy]);
        assert_eq!(
            c.fill(&cache, &items(0..2), t0()).await,
            FillOutcome::AllDown
        );
        assert!(shy.embeds().is_empty(), "text reached an untrusted source");
    })
}

/// Pattern D. A source that fails marks itself down and the same batch, in the same order, goes to the next one. Before
/// it is down, its batch is cut once (F6: one bad text is not the source down): both halves failing with nothing
/// answered is the source's failure.
#[test]
fn failure_falls_through_same_batch() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let id = ident("fall");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        let (e1, e2) = (Fake::embedder("e1", &id).down(), Fake::embedder("e2", &id));
        let mut c = chain(&id, &[&e1, &e2]);
        let out = c.fill(&cache, &items(0..3), t0()).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 3,
                from: "e2".into()
            }
        );
        let texts: Vec<String> = ["text0", "text1", "text2"].map(String::from).to_vec();
        let asked = e1.embeds();
        assert_eq!(
            asked[..3],
            [texts.clone(), texts[..1].to_vec(), texts[1..].to_vec()],
            "asked once, then its two halves"
        );
        assert_eq!(
            texts_and_controls(&e1),
            (3, 1),
            "then the control text, which failed too"
        );
        assert_eq!(
            e2.embeds(),
            std::slice::from_ref(&texts),
            "the same batch, the same order"
        );
        assert!(has_all(&cache, 0..3).await);
    })
}

/// Pattern D. F6: one text a source breaks on is not the source going down. The batch is cut in halves until the one
/// key is found: every other key is filled by the same source, the source stays up, and the key comes back as skipped
/// (Poison) for whoever holds the store to record. Before, the source went down and the whole batch fell to the next.
#[test]
fn f6_one_bad_text_is_bisected_out_and_the_source_stays_up() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let id = ident("bisect");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        let mut e = Fake::new("e", SourceKind::Embed, Some(id.clone()));
        e.poison = Some("text5".into());
        let e = Arc::new(e);
        let mut c = chain(&id, &[&e]);
        let out = c.fill(&cache, &items(0..8), t0()).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 7,
                from: "e".into()
            }
        );
        let keys: Vec<[u8; 32]> = (0..8u8).filter(|i| *i != 5).map(|i| [i; 32]).collect();
        assert!(
            cache
                .has(KeyKind::Chunk, &keys)
                .await
                .unwrap()
                .iter()
                .all(|h| *h)
        );
        assert!(
            c.status().iter().all(|s| s.state != "down"),
            "{:?}",
            c.status()
        );
        assert_eq!(
            c.take_skipped(),
            [(KeyKind::Chunk, [5; 32], hrafn::state::SkipReason::Poison)]
        );
        assert!(c.take_skipped().is_empty(), "taken once");
    })
}

/// Pattern D. F4/F6: a text over the model's tokens is the text's failure, not the engine's: it is found as any bad text
/// is, skipped as TooLong (the error says so: it is never tried again), and the engine is never marked down for it.
#[test]
fn f6_a_text_over_the_tokens_is_skipped_not_a_source_down() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let id = ident("too-long");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        let mut e = Fake::new("engine", SourceKind::LocalEngine, Some(id.clone()));
        e.poison = Some("text2".into());
        e.too_long = true;
        let e = Arc::new(e);
        let mut c = chain(&id, &[&e]);
        let out = c.fill(&cache, &items(0..4), t0()).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 3,
                from: "engine".into()
            }
        );
        assert!(c.status().iter().all(|s| s.state != "down"));
        assert_eq!(
            c.take_skipped(),
            [(KeyKind::Chunk, [2; 32], hrafn::state::SkipReason::TooLong)]
        );
    })
}

/// How often FAKE was asked for the vectors of texts, and how often for the chain's control text.
fn texts_and_controls(fake: &Fake) -> (usize, usize) {
    let asked = fake.embeds();
    let controls = asked
        .iter()
        .filter(|t| t.len() == 1 && t[0].starts_with("control "))
        .count();
    (asked.len() - controls, controls)
}

/// Pattern D (virtual clock: the `now` each fill is given). Each source waits its own 1, 5 and 30 minutes; the one that
/// answers is never held back by the one that is down.
#[test]
fn backoff_per_source_on_virtual_clock() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let id = ident("backoff");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        let (e1, e2) = (Fake::embedder("e1", &id).down(), Fake::embedder("e2", &id));
        let mut c = chain(&id, &[&e1, &e2]);
        let s = Duration::from_secs;
        let mut next = 0u8;
        let mut fill = async |at: Duration| {
            let batch = items(next..next + 1);
            next += 1;
            c.fill(&cache, &batch, t0() + at).await
        };
        // e1's error says no kind, so each try of its lone text costs one control text, which it does not answer
        fill(s(0)).await;
        assert_eq!((texts_and_controls(&e1), e2.embeds().len()), ((1, 1), 1));
        fill(s(30)).await;
        assert_eq!(
            (texts_and_controls(&e1), e2.embeds().len()),
            ((1, 1), 2),
            "e1 waits its minute, e2 goes on"
        );
        fill(s(61)).await;
        assert_eq!(
            texts_and_controls(&e1),
            (2, 2),
            "asked again after a minute"
        );
        fill(s(61 + 299)).await;
        assert_eq!(
            texts_and_controls(&e1),
            (2, 2),
            "its second wait is five minutes"
        );
        fill(s(61 + 301)).await;
        assert_eq!(texts_and_controls(&e1), (3, 3));
        // it answers again once its wait is over, and takes the first place back
        e1.set_up(true);
        fill(s(61 + 301 + 30 * 60 - 1)).await;
        assert_eq!(
            texts_and_controls(&e1),
            (3, 3),
            "its third wait is thirty minutes"
        );
        let out = fill(s(61 + 301 + 30 * 60 + 1)).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 1,
                from: "e1".into()
            }
        );
        assert_eq!(
            texts_and_controls(&e1),
            (4, 3),
            "an answer needs no control"
        );
    })
}

/// Pattern D. While every source is down and none is due, a step reads no store rows; when one is due it reads again.
#[test]
fn all_down_reads_no_store_rows() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let state = tempfile::tempdir().unwrap();
            let id = ident("all-down");
            let cache = Caches::shared(state.path()).get(&id).await.unwrap();
            let store = CodeStore::open(b, &state.path().join("code.db")).unwrap();
            let e = Fake::embedder("e", &id).down();
            let mut c = chain(&id, &[&e]);
            assert_eq!(
                c.fill(&cache, &items(0..2), t0()).await,
                FillOutcome::AllDown
            );
            let mut reads = 0;
            let s = Duration::from_secs;
            let files = hrafn::work::Files {
                store: &store,
                order: &[],
            };
            let mut cursor = hrafn::work::Cursor::default();
            let out = c
                .step(&files, &mut cursor, &cache, t0() + s(10), &mut reads)
                .await
                .unwrap();
            assert_eq!((out, reads), (FillOutcome::AllDown, 0), "down, none due");
            let out = c
                .step(&files, &mut cursor, &cache, t0() + s(61), &mut reads)
                .await
                .unwrap();
            assert_eq!(
                (out, reads),
                (FillOutcome::Nothing, 1),
                "due: the store is read"
            );
        })
    })
    .unwrap()
}

/// Pattern D. A remote that is not on this machine and not marked trusted never receives a text (Task 14: loopback
/// only, until Task 23's `trusted`).
#[test]
fn untrusted_remote_never_receives_text() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            for (base, trusted) in [
                ("http://localhost:8080", true),
                ("http://127.0.0.1:1", true),
                ("http://[::1]:5", true),
                ("https://127.0.0.2/x", true),
                ("http://tei.example:80", false),
                ("http://10.0.0.5:8", false),
                ("http://localhost.evil.example", false),
            ] {
                assert_eq!(is_loopback(base), trusted, "{base}");
            }
            let dir = tempfile::tempdir().unwrap();
            let g = gate(b, dir.path(), json!([tei("http://192.0.2.1:9")])).await;
            let e = g.embedders(&tei_chain()).unwrap().remove(0);
            let s = DocSource::new(Arc::new(e));
            assert_eq!((s.kind(), s.may_send_text()), (SourceKind::Embed, false));
            let dir2 = tempfile::tempdir().unwrap();
            let near = Server::start(b, dir2.path());
            let g = gate(
                b,
                dir2.path(),
                json!([tei(&format!("http://127.0.0.1:{}", near.port))]),
            )
            .await;
            let e = g.embedders(&tei_chain()).unwrap().remove(0);
            let s = DocSource::new(Arc::new(e));
            assert_eq!(
                (s.kind(), s.may_send_text(), s.max_batch()),
                (SourceKind::Embed, true, 8)
            );
        })
    })
    .unwrap()
}

// ---- Task 15: the chains of a project, one pass at a time

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// A project of N one-chunk Lisp files, tier 1 done; no tier 2 runs: the test steps the chains itself.
async fn project(b: &saman::Blocking, n: usize) -> (tempfile::TempDir, tempfile::TempDir, Project) {
    // the tests step the chains themselves: the speed of the machine's disk must not hold them (`StoreSlow`)
    project_judged(b, n, Some(urdr::pressure::Limits::never_moved())).await
}

/// [`project`] with the store's pressure judged by LIMITS (none: the real gauge, as a hub has it).
async fn project_judged(
    b: &saman::Blocking,
    n: usize,
    limits: Option<urdr::pressure::Limits>,
) -> (tempfile::TempDir, tempfile::TempDir, Project) {
    let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = home.path().join("src/proj");
    eitri::fs::create_dir_all_async(root.join("core"))
        .await
        .unwrap();
    git(b, &root, &["init", "-q"]);
    for i in 0..n {
        eitri::fs::write_async(
            root.join(format!("core/f{i}.el")),
            format!(";;; f{i}.el\n(defun f{i}-run () \"Run number {i}.\" {i})\n"),
        )
        .await
        .unwrap();
    }
    git(b, &root, &["add", "-A"]);
    git(b, &root, &["commit", "-q", "-m", "one"]);
    let p = Project::open(ProjectSpec {
        door: Arc::new(norn::project::Door::in_dir(b, state.path())),
        root,
        caches: Caches::shared(state.path()),
        state: state.path().to_path_buf(),
        deny: SharedDeny::load(b, home.path(), &home.path().join(".config/drgnx")),
        parsers: holl::parse_worker::test_parsers(b),
        config: hrafn::Config::default(),
        embedders: Vec::new(),
        power_root: Path::new("/nonexistent").to_path_buf(),
        base: None,
        test_permits: None,
        test_pressure: limits,
    })
    .await
    .unwrap();
    p.refresh_now().await.unwrap();
    (home, state, p)
}

/// B4: the real gauge. The chains of a project whose store has no test limits are stepped as with the limits off: the
/// pass reads the pressure of the store, and the store's own gauge heard the pass (what it reads is the disk's speed,
/// which no test asserts).
#[test]
fn a_pass_steps_the_chains_under_the_real_pressure_gauge() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_h, _s, p) = project_judged(b, 20, None).await;
            let id = ident("main");
            let main = Fake::embedder("main", &id);
            let mut slots = vec![slot(&p, &id, &[&main]).await];
            let mut reads = 0;
            let out = run_pass(&mut slots, p.store(), &[], t0(), &mut reads)
                .await
                .unwrap();
            // the code store's real commits can saturate the disk that the cache is on too
            assert_eq!(out.slow, main.embeds().is_empty(), "{out:?}");
            // the real gauge heard the pass's own events; what it reads is the disk's, so no speed is asserted
            let r = p.store().pressure();
            assert!(
                r.seen_at.is_some(),
                "the store's gauge heard nothing of the pass: {r:?}"
            );
        })
    })
    .unwrap()
}

/// The cache of ID, which does not judge the speed of the machine's disk ([`project`] says why).
async fn slot(p: &Project, id: &Identity, sources: &[&Arc<Fake>]) -> Slot {
    let cache = p.cache(id).await.unwrap();
    measured(
        &cache,
        urdr::pressure::Event::JudgeBy(urdr::pressure::Limits::never_moved()),
    )
    .await;
    Slot::new(chain(id, sources), cache)
}

/// CACHE's thread takes EVENT as a measurement of its own.
async fn measured(cache: &VectorCache, event: urdr::pressure::Event) {
    cache.observe_pressure(event).await.unwrap();
}

/// Waits until CACHE's disk is saturated, or until it is not.
async fn disk_is(cache: &VectorCache, saturated: bool) {
    let mut w = cache.pressure_watch();
    stund::real::timeout(Duration::from_secs(10), async {
        while matches!(
            w.borrow_and_update().pressure,
            urdr::pressure::Pressure::Saturated { .. }
        ) != saturated
        {
            w.changed().await.expect("the cache is open");
        }
    })
    .await
    .expect("the cache's thread took the measurements");
}

/// A pass asks no chain whose cache's disk is saturated, and says so: its caller waits for the disk in one place (the
/// gates). Once the disk is calm the next pass asks it.
#[test]
fn a_pass_asks_no_chain_whose_disk_is_saturated() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            use urdr::pressure::{Event, Limits};
            let (_h, _s, p) = project(b, 20).await;
            let id = ident("main");
            let main = Fake::embedder("main", &id);
            let mut slots = vec![slot(&p, &id, &[&main]).await];
            let cache = p.cache(&id).await.unwrap();
            // the cache judges again, and its WAL is far behind its checkpoint
            measured(&cache, Event::JudgeBy(Limits::DEFAULT)).await;
            measured(&cache, Event::Wal(80 << 20)).await;
            disk_is(&cache, true).await;
            let mut reads = 0;
            let out = run_pass(&mut slots, p.store(), &[], t0(), &mut reads)
                .await
                .unwrap();
            assert!(out.slow && !out.filled, "{out:?}");
            assert!(main.embeds().is_empty(), "the source was asked");
            for _ in 0..80 {
                let took = Duration::from_millis(1);
                measured(&cache, Event::Commit { took, bytes: 0 }).await;
            }
            measured(&cache, Event::Checkpointed(0)).await;
            disk_is(&cache, false).await;
            measured(&cache, Event::JudgeBy(Limits::never_moved())).await;
            let out = run_pass(&mut slots, p.store(), &[], t0(), &mut reads)
                .await
                .unwrap();
            assert!(out.filled && !out.slow, "{out:?}");
            assert!(!main.embeds().is_empty(), "the calm disk's chain was asked");
        })
    })
    .unwrap()
}

/// Pattern D (MP-15). The built-in model's chain runs only when the main chain has nothing to fill: while the main one
/// fills batches, the built-in one is not asked, and it starts in the pass the main one finishes in.
#[test]
fn builtin_never_runs_while_main_has_work() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_h, _s, p) = project(b, 20).await;
            let (main_id, own_id) = (ident("main"), ident("builtin"));
            let main = Fake::embedder("main", &main_id);
            let builtin = Arc::new(Fake::new(
                "builtin",
                SourceKind::Builtin,
                Some(own_id.clone()),
            ));
            let mut slots = vec![
                slot(&p, &main_id, &[&main]).await,
                slot(&p, &own_id, &[&builtin]).await,
            ];
            let mut reads = 0;
            let mut main_done = false;
            for pass in 0..12 {
                let before = main.embeds().len();
                let out = run_pass(&mut slots, p.store(), &[], t0(), &mut reads)
                    .await
                    .unwrap();
                if main.embeds().len() > before {
                    assert!(
                        builtin.embeds().is_empty(),
                        "pass {pass}: the built-in chain ran while the main one had work"
                    );
                } else {
                    main_done = true;
                }
                if main_done && out.filled {
                    break;
                }
            }
            assert!(main_done);
            let main_cache = p.cache(&main_id).await.unwrap();
            assert!(
                hrafn::missing(p.store(), &main_cache, 1000)
                    .await
                    .unwrap()
                    .is_empty(),
                "the main model covers everything first"
            );
            assert!(!builtin.embeds().is_empty(), "then the built-in one fills");
        })
    })
    .unwrap()
}

/// Pattern D (MP-15). With the main source down, the built-in chain fills in the same pass; the main one is not asked
/// again before its backoff is over.
#[test]
fn builtin_fills_while_main_is_down() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_h, _s, p) = project(b, 6).await;
            let (main_id, own_id) = (ident("main"), ident("builtin"));
            let main = Fake::embedder("main", &main_id).down();
            let builtin = Arc::new(Fake::new(
                "builtin",
                SourceKind::Builtin,
                Some(own_id.clone()),
            ));
            let mut slots = vec![
                slot(&p, &main_id, &[&main]).await,
                slot(&p, &own_id, &[&builtin]).await,
            ];
            let mut reads = 0;
            let out = run_pass(&mut slots, p.store(), &[], t0(), &mut reads)
                .await
                .unwrap();
            assert!(out.filled, "{out:?}");
            // a down source is asked four times: the batch, its two halves and the control text (F6)
            assert_eq!((main.embeds().len(), builtin.embeds().len()), (4, 1));
            run_pass(
                &mut slots,
                p.store(),
                &[],
                t0() + Duration::from_secs(5),
                &mut reads,
            )
            .await
            .unwrap();
            assert_eq!(main.embeds().len(), 4, "waits its backoff");
            assert_eq!(builtin.embeds().len(), 2);
        })
    })
    .unwrap()
}

/// Pattern D (MP-14). The paths named in the order come first.
#[test]
fn open_files_first() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_h, _s, p) = project(b, 20).await;
            let id = ident("main");
            let main = Fake::embedder("main", &id);
            let mut slots = vec![slot(&p, &id, &[&main]).await];
            let mut reads = 0;
            let order = vec!["core/f13.el".to_string()];
            run_pass(&mut slots, p.store(), &order, t0(), &mut reads)
                .await
                .unwrap();
            let first = &main.embeds()[0];
            assert!(first[0].contains("f13-run"), "{first:?}");
        })
    })
    .unwrap()
}

/// Pattern D. The chain reads the next window while the last is filled and from a cursor: every key is embedded once,
/// none is left, and the next window is not the same keys again.
#[test]
fn windows_read_ahead_embed_each_key_once() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_h, _s, p) = project(b, 40).await;
            let id = ident("main");
            let main = Fake::embedder("main", &id);
            let mut slots = vec![slot(&p, &id, &[&main]).await];
            let mut reads = 0;
            let order = vec!["core/f13.el".to_string()];
            for _ in 0..200 {
                if !run_pass(&mut slots, p.store(), &order, t0(), &mut reads)
                    .await
                    .unwrap()
                    .filled
                {
                    break;
                }
            }
            let texts: Vec<String> = main.embeds().into_iter().flatten().collect();
            let mut once = texts.clone();
            once.sort();
            once.dedup();
            assert_eq!(once.len(), texts.len(), "a text was embedded twice");
            let cache = p.cache(&id).await.unwrap();
            assert!(
                hrafn::missing(p.store(), &cache, 1000)
                    .await
                    .unwrap()
                    .is_empty(),
                "nothing is left"
            );
        })
    })
    .unwrap()
}

/// Pattern D (MP-15). On battery the local sources wait and the remote ones do not; `index now` lets the local ones
/// run.
#[test]
fn battery_holds_local_not_remote() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_h, _s, p) = project(b, 10).await;
            let (main_id, own_id) = (ident("main"), ident("builtin"));
            let main = Fake::embedder("main", &main_id);
            let builtin = Arc::new(Fake::new(
                "builtin",
                SourceKind::Builtin,
                Some(own_id.clone()),
            ));
            let mut slots = vec![
                slot(&p, &main_id, &[&main]).await,
                slot(&p, &own_id, &[&builtin]).await,
            ];
            for s in &mut slots {
                s.chain.set_gates(true, false);
            }
            let mut reads = 0;
            // the remote fills on battery
            let out = run_pass(&mut slots, p.store(), &[], t0(), &mut reads)
                .await
                .unwrap();
            assert!(out.filled && !main.embeds().is_empty());
            // with the remote down too, only the local one could fill: it is held, and says so
            main.set_up(false);
            let mut later = t0() + Duration::from_secs(10 * 60);
            for _ in 0..4 {
                let out = run_pass(&mut slots, p.store(), &[], later, &mut reads)
                    .await
                    .unwrap();
                if out.held {
                    break;
                }
                later += Duration::from_secs(10 * 60);
            }
            assert!(
                builtin.embeds().is_empty(),
                "the built-in model ran on battery"
            );
            // `index now`
            for s in &mut slots {
                s.chain.set_gates(true, true);
            }
            let out = run_pass(
                &mut slots,
                p.store(),
                &[],
                later + Duration::from_secs(3600),
                &mut reads,
            )
            .await
            .unwrap();
            assert!(out.filled && !builtin.embeds().is_empty(), "{out:?}");
        })
    })
    .unwrap()
}

/// Pattern D (Task 23). A `vectors` remote that does not answer is marked down (Task 14's backoff) and the same keys go
/// to the local engine in the same fill; the remote is not asked again before its wait is over.
#[test]
fn remote_down_falls_through_to_local_engine() {
    saman::Executor::new(2).unwrap().block_on(async move {
        use muninn::search::remote::{MemPins, RemoteSpec, RemoteVectors};
        let dead = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let remote = Arc::new(RemoteVectors::new(RemoteSpec {
            id: "desk".into(),
            url: format!("http://127.0.0.1:{dead}"),
            token: Some(hulda::Secret::new("t".into())),
            trusted: false,
            pins: Arc::new(MemPins::default()),
            ledger: None,
        }));
        let state = tempfile::tempdir().unwrap();
        let id = ident("engine");
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        let engine = Arc::new(Fake::new(
            "llama",
            SourceKind::LocalEngine,
            Some(id.clone()),
        ));
        let mut c = SourceChain::new(id.fp, vec![remote.clone(), engine.clone()], sends());
        let out = c.fill(&cache, &items(0..3), t0()).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 3,
                from: "llama".into()
            }
        );
        assert_eq!(engine.embeds().len(), 1, "the same batch, at once");
        assert!(has_all(&cache, 0..3).await);
        let status = c.status();
        let desk = status.iter().find(|e| e.id == "desk").unwrap();
        assert_eq!(desk.state, "down", "{status:?}");
        assert!(c.next_due(t0()).is_some(), "it waits its backoff");
    })
}

/// An embedder that takes WIDE texts a request and records the size of each.
struct Wide {
    ident: Identity,
    sizes: Mutex<Vec<usize>>,
}

impl DocEmbedder for Wide {
    fn identity(&self) -> Option<Identity> {
        Some(self.ident.clone())
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.ident.clone()) })
    }
    fn max_batch(&self) -> usize {
        32
    }
    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        _overriding: bool,
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        saman::lock(&self.sizes).push(texts.len());
        Box::pin(async move { Ok(vec![vec![0.5; DIMS]; texts.len()]) })
    }
}

/// Pattern C. A source's own batch size carries through its adapter: the chain sends the keys of a pass in requests
/// of that size, not of the built-in model's eight.
#[test]
fn a_wide_embedder_gets_wide_requests() {
    saman::block_on_current(async move {
        let id = ident("main");
        let wide = Arc::new(Wide {
            ident: id.clone(),
            sizes: Mutex::new(Vec::new()),
        });
        let source = Arc::new(DocSource::new(wide.clone()));
        assert_eq!(source.max_batch(), 32);
        let state = tempfile::tempdir().unwrap();
        let cache = Caches::shared(state.path()).get(&id).await.unwrap();
        let mut c = SourceChain::new(id.fp, vec![source as Arc<dyn Source>], sends());
        assert_eq!(c.batch(), 32);
        let out = c.fill(&cache, &items(0..40), t0()).await;
        assert_eq!(
            out,
            FillOutcome::Filled {
                n: 40,
                from: "embed".into()
            }
        );
        assert_eq!(*saman::lock(&wide.sizes), [32, 8]);
    })
}
