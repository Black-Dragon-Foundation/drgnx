//! The language stamp (language packs Task 6a, spec §4.4): a file indexed while its pack's grammar was missing is
//! parsed again once the grammar is built, with no edit to the file, and a chunk whose text did not change keeps its
//! key and so its vector. The grammar built later is a new set the store's holder takes ([`Parsers::replace`]); no
//! process-wide registry is involved.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::chunk::{ParserSet, Parsers};
use hrafn::symbols::{Find, Match, find};
use hrafn::{CodeStore, Listed, Scope, View, classify, refresh};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

const PY: &str = "def make_widget(n):\n    \"\"\"Makes one.\"\"\"\n    return n\n";

/// A new set of the test run's pack grammars (`DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`).
fn built(b: &saman::Blocking) -> ParserSet {
    let lock = std::env::var("DRGNX_PACK_LOCK").expect("the test run's pack grammars");
    let grammars = std::env::var("DRGNX_PACK_GRAMMARS").expect("the test run's pack grammars");
    ParserSet::of_grammars(
        skald::registry::Grammars::load_lock(b, Path::new(&lock), Path::new(&grammars)).unwrap(),
    )
}

fn listed(path: &str, text: &str) -> Listed {
    let (lang, class) = classify(path, text.as_bytes());
    Listed {
        path: path.into(),
        blob: format!("b-{path}-{}", text.len()),
        class,
        lang,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

async fn index(s: &CodeStore) {
    let texts: HashMap<String, String> = HashMap::from([("a.py".to_string(), PY.to_string())]);
    refresh(
        s,
        &[listed("a.py", PY)],
        &hrafn::read_with(move |_, p| {
            texts
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }),
        &[],
    )
    .await
    .unwrap();
}

async fn hits(s: &CodeStore) -> usize {
    let f = Find {
        name: "make_widget".into(),
        mode: Match::Exact,
        kinds: vec![],
        glob: None,
        scope: Scope::All,
        k: 20,
    };
    find(s, View::Base, &f)
        .await
        .map(|r| r.hits.len())
        .unwrap_or(0)
}

/// The store `DIR/code.db` chunking with PARSERS, opened on the blocking `SQLITE` class.
async fn open(dir: &std::path::Path, parsers: &Arc<Parsers>) -> CodeStore {
    let (path, parsers) = (dir.join("code.db"), parsers.clone());
    saman::blocking::SQLITE
        .run("hrafn-test", move |b| {
            CodeStore::open_with(b, &path, parsers)
        })
        .await
        .expect("the SQLITE class runs the open")
        .unwrap()
}

async fn keys(s: &CodeStore) -> Vec<Vec<u8>> {
    s.handle()
        .read(|c| {
            let mut q = c.prepare("select key from chunk order by parse, start")?;
            Ok(q.query_map([], |r| r.get::<_, Vec<u8>>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .unwrap()
}

#[test]
fn a_grammar_built_later_re_parses_the_files_without_an_edit() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let parsers = Arc::new(Parsers::text_only());
            let s = open(dir.path(), &parsers).await;

            // the Python pack's grammar is not built: the file reads as text, no symbol
            index(&s).await;
            assert_eq!(hits(&s).await, 0);

            // the grammar is built: the same file, unedited, is parsed again
            assert!(parsers.replace(built(b)).moved());
            index(&s).await;
            assert_eq!(hits(&s).await, 1);
            assert!(!keys(&s).await.is_empty());

            // and the other way: nothing moves while the stamp does not
            let again = keys(&s).await;
            index(&s).await;
            assert_eq!(keys(&s).await, again);
        })
    })
    .unwrap();
}

/// The hub asks the store whether its rows are stale before it decides that nothing changed: a grammar built after
/// the last pass makes it stale, and the pass that parses again makes it current.
#[test]
fn a_store_parsed_without_a_grammar_is_stale_once_the_grammar_is_built() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let parsers = Arc::new(Parsers::text_only());
            let s = open(dir.path(), &parsers).await;

            // never built: not stale (its first pass runs anyway)
            assert!(!hrafn::index::langs_stale(&s).await.unwrap());
            index(&s).await;
            assert!(!hrafn::index::langs_stale(&s).await.unwrap());

            parsers.replace(built(b));
            assert!(hrafn::index::langs_stale(&s).await.unwrap());
            index(&s).await;
            assert!(!hrafn::index::langs_stale(&s).await.unwrap());
        })
    })
    .unwrap();
}

/// Two holders in one process parse differently (no process-wide set), a replaced set is the one every later pass reads,
/// and a holder built again from the same files has the same set (a restart is the same answer): `Replaced` says whether
/// the set moved, and a set a pass took before the replace keeps its own answer.
#[test]
fn two_parser_sets_answer_differently_in_one_process() {
    saman::entry(|b2| {
        let (a, b) = (Parsers::new(built(b2)), Parsers::text_only());
        assert_ne!(a.current().stamp(), b.current().stamp());
        let held = a.current();
        let before = held.stamp().to_owned();
        let same = a.replace(built(b2));
        assert!(!same.moved(), "the same files are the same set");
        let moved = a.replace(ParserSet::text_only());
        assert!(moved.moved());
        assert_eq!(
            held.stamp(),
            before,
            "a pass in flight keeps the set it took"
        );
        assert_eq!(a.current().stamp(), b.current().stamp());
        let again = Parsers::new(built(b2));
        assert_eq!(
            again.current().stamp(),
            built(b2).stamp(),
            "a restart reads the same set"
        );
    })
    .unwrap();
}

/// The stamp is a hash of the packs, the grammars' availability and the version of the language rules
/// ([`hrafn::files::LANG_RULES`]): the same for the same files, in two sets, and a hash of 64 hex digits.
#[test]
fn the_stamp_is_a_stable_hash() {
    saman::entry(|b2| {
        let (a, b) = (built(b2), built(b2));
        assert_eq!(a.stamp(), b.stamp());
        assert_eq!(a.stamp().len(), 64);
        assert!(a.stamp().chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a.stamp(), ParserSet::text_only().stamp());
    })
    .unwrap();
}
