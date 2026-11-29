//! The language stamp (language packs Task 6a, spec §4.4): a file indexed while its pack's grammar was missing is
//! parsed again once the grammar is built, with no edit to the file, and a chunk whose text did not change keeps its
//! key and so its vector. Its own process: the grammar registry is process-wide.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::symbols::{Find, Match, find};
use hrafn::{CodeStore, Listed, Scope, View, classify, refresh};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Mutex;

/// The grammar registry is the process's: libtest runs this file's tests on threads of one process (macOS's job runs the
/// binaries as they are; nextest gives each its own), so a test that installs grammars holds this while it does, and
/// the stamp is never read between its installs.
static REGISTRY: Mutex<()> = Mutex::new(());

const PY: &str = "def make_widget(n):\n    \"\"\"Makes one.\"\"\"\n    return n\n";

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
        &move |p: &str| {
            texts
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        },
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
    let _registry = saman::lock(&REGISTRY);
    saman::block_on_current(async {
        let lock = std::env::var("DRGNX_PACK_LOCK").expect("the test run's pack grammars");
        let grammars = std::env::var("DRGNX_PACK_GRAMMARS").expect("the test run's pack grammars");
        let dir = tempfile::tempdir().unwrap();
        let s = CodeStore::open(&dir.path().join("code.db")).unwrap();

        // the Python pack's grammar is not built: the file reads as text, no symbol
        skald::registry::install(Vec::new());
        index(&s).await;
        assert_eq!(hits(&s).await, 0);

        // the grammar is built: the same file, unedited, is parsed again
        skald::registry::install_from(Path::new(&lock), Path::new(&grammars)).unwrap();
        index(&s).await;
        assert_eq!(hits(&s).await, 1);
        assert!(!keys(&s).await.is_empty());

        // and the other way: nothing moves while the stamp does not
        let again = keys(&s).await;
        index(&s).await;
        assert_eq!(keys(&s).await, again);
    })
}

/// The hub asks the store whether its rows are stale before it decides that nothing changed: a grammar built after
/// the last pass makes it stale, and the pass that parses again makes it current.
#[test]
fn a_store_parsed_without_a_grammar_is_stale_once_the_grammar_is_built() {
    let _registry = saman::lock(&REGISTRY);
    saman::block_on_current(async {
        let lock = std::env::var("DRGNX_PACK_LOCK").expect("the test run's pack grammars");
        let grammars = std::env::var("DRGNX_PACK_GRAMMARS").expect("the test run's pack grammars");
        let dir = tempfile::tempdir().unwrap();
        let s = CodeStore::open(&dir.path().join("code.db")).unwrap();

        // never built: not stale (its first pass runs anyway)
        skald::registry::install(Vec::new());
        assert!(!hrafn::index::langs_stale(&s).await.unwrap());
        index(&s).await;
        assert!(!hrafn::index::langs_stale(&s).await.unwrap());

        skald::registry::install_from(Path::new(&lock), Path::new(&grammars)).unwrap();
        assert!(hrafn::index::langs_stale(&s).await.unwrap());
        index(&s).await;
        assert!(!hrafn::index::langs_stale(&s).await.unwrap());
    })
}

/// The stamp is a hash of the packs, the grammars' availability and the version of the language rules
/// ([`hrafn::files::LANG_RULES`]): the same twice, and a hash of 64 hex digits.
#[test]
fn the_stamp_is_a_stable_hash() {
    let _registry = saman::lock(&REGISTRY);
    let s = hrafn::chunk::lang_stamp();
    assert_eq!(s, hrafn::chunk::lang_stamp());
    assert_eq!(s.len(), 64);
    assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
}
