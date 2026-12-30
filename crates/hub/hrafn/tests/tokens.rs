//! The token budget (`hrafn::tokens`): no embedded chunk is over the model's limit in the model's own tokens, no text is
//! counted that its bytes already prove fits, and without a count the bytes decide.
//!
//! test-pattern: pure (D): the counter is a function of the text; nothing here has a clock or a timeout.

use hrafn::{Class, CodeStore, Lang, Listed, TokenCount, refresh};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use urdr::graph::search::BoxFuture;

const LIMIT: usize = 100;

/// A tokenizer of this test's: a token per four non-whitespace characters, and the two special tokens.
fn tokens_of(text: &str) -> usize {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .count()
        .div_ceil(4)
        + 2
}

struct Quarter {
    /// The calls made, and those for a text its bytes proved to fit.
    calls: AtomicUsize,
    needless: AtomicUsize,
    fails: bool,
}

impl Quarter {
    fn new(fails: bool) -> Arc<Quarter> {
        Arc::new(Quarter {
            calls: AtomicUsize::new(0),
            needless: AtomicUsize::new(0),
            fails,
        })
    }
}

impl TokenCount for Quarter {
    fn limit(&self) -> usize {
        LIMIT
    }

    fn count<'a>(&'a self, text: &'a str) -> BoxFuture<'a, io::Result<usize>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if text.len() + 2 <= LIMIT {
            self.needless.fetch_add(1, Ordering::SeqCst);
        }
        let fails = self.fails;
        Box::pin(async move {
            if fails {
                Err(io::Error::other("no engine"))
            } else {
                Ok(tokens_of(text))
            }
        })
    }
}

/// Four hundred small definitions: one chunk of the default budget holds about 1,800 characters, 450 tokens here.
fn source() -> String {
    (0..400)
        .map(|i| format!("(defun f{i} () {i})\n\n"))
        .collect()
}

fn listed() -> Vec<Listed> {
    vec![Listed {
        path: "big.el".into(),
        blob: "b1".into(),
        class: Class::Code,
        lang: Lang::parse("elisp"),
        generated: false,
        embed: true,
        size: 1,
        digest: None,
        parsed: true,
    }]
}

/// The embedded chunk texts of the store.
async fn texts(s: &CodeStore) -> Vec<String> {
    s.handle()
        .read(|c| {
            let mut st = c.prepare("select embed_text from chunk where embed = 1")?;
            Ok(st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .unwrap()
}

async fn indexed(counter: Option<Arc<Quarter>>) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("p.db"))
        .await
        .unwrap();
    s.set_token_count(counter.map(|c| c as Arc<dyn TokenCount>));
    let text = source();
    refresh(
        &s,
        &listed(),
        &hrafn::read_with(move |_, _| Ok(text.clone().into_bytes())),
        &[],
    )
    .await
    .unwrap();
    texts(&s).await
}

/// Pattern D. With the model's tokenizer, every embedded chunk is within the limit, counted; the limit itself fits.
#[test]
fn every_embedded_chunk_fits_the_limit_in_the_models_tokens() {
    saman::block_on_current(async {
        let counter = Quarter::new(false);
        let all = indexed(Some(counter.clone())).await;
        assert!(all.len() > 1);
        for t in &all {
            assert!(tokens_of(t) <= LIMIT, "{} tokens: {t:?}", tokens_of(t));
        }
        assert!(
            counter.calls.load(Ordering::SeqCst) > 0,
            "the long chunks were counted"
        );
        assert_eq!(
            counter.needless.load(Ordering::SeqCst),
            0,
            "a text whose bytes prove it fits is not counted"
        );
        // the same file, uncounted, is cut at the default budget and is over this model's limit
        let uncut = indexed(None).await;
        assert!(uncut.iter().any(|t| tokens_of(t) > LIMIT));
    })
}

/// Pattern D. A counter that fails leaves the bytes to decide: every chunk is within the limit in bytes, which is
/// within it in tokens whatever the tokenizer says.
#[test]
fn without_a_count_the_bytes_bound_decides() {
    saman::block_on_current(async {
        let all = indexed(Some(Quarter::new(true))).await;
        assert!(all.len() > 1);
        for t in &all {
            assert!(t.len() + 2 <= LIMIT, "{} bytes: {t:?}", t.len());
        }
    })
}

/// A counter that may send no text now.
struct Holds;

impl TokenCount for Holds {
    fn limit(&self) -> usize {
        LIMIT
    }

    fn count<'a>(&'a self, _text: &'a str) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(async { Err(hrafn::tokens::held("the list moved".into())) })
    }
}

/// Pattern D. A held counter is no missing tokenizer: the file gets no cut by the byte bound, and nothing of it is
/// stored, so that the index does not depend on when the hold was.
#[test]
fn a_held_count_stores_no_chunk_of_the_file() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
        s.set_token_count(Some(Arc::new(Holds)));
        let text = source();
        let refreshed = refresh(
            &s,
            &listed(),
            &hrafn::read_with(move |_, _| Ok(text.clone().into_bytes())),
            &[],
        )
        .await;
        let stored = texts(&s).await;
        assert!(stored.is_empty(), "{} chunks stored", stored.len());
        assert!(refreshed.is_err(), "{refreshed:?}");
    })
}

/// One file that cannot be cut now does not stop the others: it stays dirty, and the pass says so.
#[test]
fn a_held_file_is_left_dirty_and_the_others_are_cut() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
        s.set_token_count(Some(Arc::new(Holds)));
        let mut files = listed();
        files.push(Listed {
            path: "small.el".into(),
            blob: "b2".into(),
            ..files[0].clone()
        });
        let long = source();
        let refreshed = refresh(
            &s,
            &files,
            &hrafn::read_with(move |_, path| {
                Ok(if path == "small.el" {
                    b"(a)".to_vec()
                } else {
                    long.clone().into_bytes()
                })
            }),
            &[],
        )
        .await;
        assert!(refreshed.is_err(), "{refreshed:?}");
        let stored = texts(&s).await;
        assert_eq!(stored.len(), 1, "{stored:?}");
        assert!(stored[0].contains("(a)"), "{stored:?}");
        let dirty: Vec<String> = s
            .handle()
            .read(|c| {
                let mut st = c.prepare("select path from dirty")?;
                Ok(st
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(dirty, ["big.el"]);
    })
}

/// The new stamps of a rebuild say that every row is new: a file that is held keeps none of its old ones, and stays
/// dirty.
#[test]
fn a_rebuild_keeps_no_old_row_of_a_held_file() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
        let mut files = listed();
        files.push(Listed {
            path: "small.el".into(),
            blob: "b2".into(),
            ..files[0].clone()
        });
        let long = source();
        let read = hrafn::read_with(move |_, path| {
            Ok(if path == "small.el" {
                b"(a)".to_vec()
            } else {
                long.clone().into_bytes()
            })
        });
        refresh(&s, &files, &read, &[]).await.unwrap();
        assert!(texts(&s).await.len() > 1);
        s.set_token_count(Some(Arc::new(Holds)));
        s.meta_set("chunker_version", "1").await.unwrap();
        let refreshed = refresh(&s, &files, &read, &[]).await;
        assert!(refreshed.is_err(), "{refreshed:?}");
        assert_ne!(
            s.meta_get("chunker_version").await.unwrap().as_deref(),
            Some("1")
        );
        let stored = texts(&s).await;
        assert_eq!(stored.len(), 1, "{stored:?}");
        assert!(stored[0].contains("(a)"), "{stored:?}");
    })
}
