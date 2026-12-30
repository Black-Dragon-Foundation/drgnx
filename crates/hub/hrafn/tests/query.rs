//! The query over a fixture project: the routes (symbol, name, path, keyword, vector), the fusion, the demotion of
//! tests and generated files, the scope, and the hit's lines found again in a file that moved.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::query::{Query, Scope, search};
use hrafn::{Class, CodeStore, KeyKind, Lang, Listed, VectorCache, lag, refresh};
use std::collections::HashMap;
use std::io;
use std::path::Path;

/// The fingerprint every vector here is of.
const FP: &str = "0fa70fa70fa70fa70fa70fa70fa70fa70fa70fa70fa70fa70fa70fa70fa70fa7";
const DIMS: usize = 4;

/// The vector cache of [`FP`] under DIR (`DIR/vectors/`), opened on the blocking class.
async fn cache(dir: &Path) -> VectorCache {
    crate::open_writer_on(dir.join("vectors"), FP, "{}")
        .await
        .unwrap()
}

struct File {
    path: &'static str,
    text: &'static str,
    class: Class,
    lang: Lang,
    generated: bool,
}

fn file(path: &'static str, text: &'static str, class: Class) -> File {
    File {
        path,
        text,
        class,
        lang: match class {
            Class::Docs => Lang::MARKDOWN,
            _ => Lang::parse("elisp"),
        },
        generated: false,
    }
}

/// One definer per file, so a chunk is one definition. `drgnx-timer-fire` is defined in the code and again in a test.
fn fixture() -> Vec<File> {
    vec![
        file(
            "core/drgnx-timer.el",
            ";;; drgnx-timer.el --- timers\n\n(defun drgnx-timer-fire (id)\n  \"Run the timer ID when the timer is due: the timer fires.\"\n  (funcall id))\n",
            Class::Code,
        ),
        file(
            "core/drgnx-macro.el",
            ";;; drgnx-macro.el --- macros\n\n(defmacro drgnx-with-timer (spec &rest body)\n  \"Run BODY with a timer made from SPEC.\"\n  `(progn ,spec ,@body))\n",
            Class::Code,
        ),
        file(
            "core/drgnx-var.el",
            ";;; drgnx-var.el --- tables\n\n(defvar drgnx-timer-table nil\n  \"The table of live timers.\")\n",
            Class::Code,
        ),
        file(
            "core/drgnx-hub.el",
            ";;; drgnx-hub.el --- the hub\n\n(defun drgnx-hub-call (method params)\n  \"Send METHOD with PARAMS to the hub and return its answer.\"\n  (ignore method params))\n",
            Class::Code,
        ),
        file(
            "core/drgnx-ai.el",
            ";;; drgnx-ai.el --- ai\n\n(defun drgnx-ai-embed (texts)\n  \"Embed TEXTS through the provider of the embed role.\"\n  (ignore texts))\n",
            Class::Code,
        ),
        file(
            "test/drgnx-timer-test.el",
            ";;; drgnx-timer-test.el --- tests\n\n(defun drgnx-timer-fire (id)\n  \"A stub for the test: the timer fires.\"\n  id)\n",
            Class::Test,
        ),
        file(
            "docs/timers.md",
            "# Timers\n\nA timer fires when it is due. The function drgnx-timer-fire runs it.\n",
            Class::Docs,
        ),
        File {
            generated: true,
            ..file(
                "core/drgnx-loaddefs.el",
                ";;; drgnx-loaddefs.el --- generated\n\n(defun drgnx-loaddefs-timer ()\n  \"The timer fires when the timer is due.\")\n",
                Class::Code,
            )
        },
    ]
}

/// Every definer of the fixture and the file that defines it (the test file's stub of `drgnx-timer-fire` comes second).
const DEFINERS: &[(&str, &str)] = &[
    ("drgnx-timer-fire", "core/drgnx-timer.el"),
    ("drgnx-with-timer", "core/drgnx-macro.el"),
    ("drgnx-timer-table", "core/drgnx-var.el"),
    ("drgnx-hub-call", "core/drgnx-hub.el"),
    ("drgnx-ai-embed", "core/drgnx-ai.el"),
];

async fn indexed() -> (
    tempfile::TempDir,
    CodeStore,
    HashMap<&'static str, &'static str>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    let files = fixture();
    let listed: Vec<Listed> = files
        .iter()
        .map(|f| Listed {
            path: f.path.into(),
            blob: format!("blob-{}", f.path),
            class: f.class,
            lang: f.lang,
            generated: f.generated,
            embed: true,
            size: f.text.len() as u64,
            digest: None,
            parsed: true,
        })
        .collect();
    let texts: HashMap<&str, &str> = files.iter().map(|f| (f.path, f.text)).collect();
    let by_path = texts.clone();
    refresh(
        &store,
        &listed,
        &hrafn::read_with(move |_, p| {
            by_path
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }),
        &[],
    )
    .await
    .unwrap();
    (dir, store, texts)
}

fn q(text: &str, scope: Scope) -> Query {
    Query {
        text: text.into(),
        scope,
        k: 10,
        path_weight: hrafn::query::PATH_WEIGHT,
        dir_weight: hrafn::query::DIR_WEIGHT,
    }
}

/// The files as they are, so nothing is moved.
fn unchanged(texts: HashMap<&'static str, &'static str>) -> hrafn::NowText {
    hrafn::now_with(move |_, p| texts.get(p).map(|t| t.to_string()))
}

/// Pattern D. A query that is one exact name puts its definition first, whatever else the words match; the test file's
/// stub of the same name comes after the code's.
#[test]
fn exact_symbol_pins_definition() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let now = unchanged(texts);
        for (name, path) in DEFINERS {
            let a = search(&store, &q(name, Scope::All), hrafn::View::Base, None, &now)
                .await
                .unwrap();
            assert_eq!(a.hits[0].path, *path, "{name}: {:?}", a.hits);
            assert_eq!(a.hits[0].routes[0], "symbol", "{name}");
        }
        let a = search(
            &store,
            &q("drgnx-timer-fire", Scope::All),
            hrafn::View::Base,
            None,
            &now,
        )
        .await
        .unwrap();
        let paths: Vec<&str> = a.hits.iter().map(|h| h.path.as_str()).collect();
        let code = paths
            .iter()
            .position(|p| *p == "core/drgnx-timer.el")
            .unwrap();
        let test = paths
            .iter()
            .position(|p| *p == "test/drgnx-timer-test.el")
            .unwrap();
        assert!(code < test, "non-test before test: {paths:?}");
    })
}

/// Pattern D. Words that the code and the test both have: the code ranks above the test, and the test is still there.
#[test]
fn test_file_demoted_not_dropped() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let a = search(
            &store,
            &q("timer fires when due", Scope::Code),
            hrafn::View::Base,
            None,
            &unchanged(texts),
        )
        .await
        .unwrap();
        let paths: Vec<&str> = a.hits.iter().map(|h| h.path.as_str()).collect();
        let code = paths.iter().position(|p| *p == "core/drgnx-timer.el");
        let test = paths.iter().position(|p| *p == "test/drgnx-timer-test.el");
        assert!(code.is_some() && test.is_some(), "{paths:?}");
        assert!(code < test, "{paths:?}");
        // the generated file is demoted, not dropped, too
        let gen_at = paths.iter().position(|p| *p == "core/drgnx-loaddefs.el");
        assert!(gen_at.is_some(), "{paths:?}");
        assert!(code < gen_at, "{paths:?}");
    })
}

/// Pattern D. A scope narrows to its class.
#[test]
fn scope_tests_only_tests() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let now = unchanged(texts);
        let tests = search(
            &store,
            &q("timer fires", Scope::Tests),
            hrafn::View::Base,
            None,
            &now,
        )
        .await
        .unwrap();
        assert!(!tests.hits.is_empty());
        assert!(
            tests.hits.iter().all(|h| h.path.starts_with("test/")),
            "{:?}",
            tests.hits
        );
        let docs = search(
            &store,
            &q("timer fires", Scope::Docs),
            hrafn::View::Base,
            None,
            &now,
        )
        .await
        .unwrap();
        assert_eq!(
            docs.hits
                .iter()
                .map(|h| h.path.as_str())
                .collect::<Vec<_>>(),
            ["docs/timers.md"]
        );
        let code = search(
            &store,
            &q("timer fires", Scope::Code),
            hrafn::View::Base,
            None,
            &now,
        )
        .await
        .unwrap();
        assert!(
            code.hits.iter().all(|h| !h.path.starts_with("docs/")),
            "{:?}",
            code.hits
        );
    })
}

/// Pattern D. A file name matches the path list, and the hit says the path route found it.
#[test]
fn path_query_adds_path_list() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let now = unchanged(texts);
        let a = search(
            &store,
            &q("drgnx-hub.el", Scope::All),
            hrafn::View::Base,
            None,
            &now,
        )
        .await
        .unwrap();
        assert_eq!(a.hits[0].path, "core/drgnx-hub.el", "{:?}", a.hits);
        assert!(a.hits[0].routes.contains(&"path"), "{:?}", a.hits[0].routes);
        // a bare file stem too
        let b = search(
            &store,
            &q("show me drgnx-hub", Scope::All),
            hrafn::View::Base,
            None,
            &now,
        )
        .await
        .unwrap();
        assert!(
            b.hits
                .iter()
                .any(|h| h.path == "core/drgnx-hub.el" && h.routes.contains(&"path")),
            "{:?}",
            b.hits
        );
    })
}

/// Pattern D. With no vector model the answer is keyword, symbol and path results at once, and says what it lacks.
#[test]
fn no_model_answers_keyword_with_lag() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let a = search(
            &store,
            &q("embed role provider", Scope::Code),
            hrafn::View::Base,
            None,
            &unchanged(texts),
        )
        .await
        .unwrap();
        assert_eq!(a.hits[0].path, "core/drgnx-ai.el", "{:?}", a.hits);
        assert_eq!(a.model, None);
        assert_eq!(a.lag.model, None);
        let line = a.lag_line();
        assert!(line.starts_with("vectors: not used"), "{line}");
        // the search guesses no reason: the caller that knows why (asked or not) says it
        assert!(a.notices.is_empty(), "{:?}", a.notices);
        assert!(!line.contains("no embedding model answered"), "{line}");
        // the answer's own line says nothing of the view: that is the gate's (`Freshness`), read at query time
        assert!(!line.contains("results are current"), "{line}");
        assert!(!line.contains("worktree:"), "{line}");
    })
}

/// Pattern D. The vector route: the nearest chunk comes in through it, and the lag line counts the files without
/// vectors of the model.
#[test]
fn vector_route_and_lag_line() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let want = hrafn::missing(&store, &c, 100).await.unwrap();
        assert!(want.len() >= 6, "{}", want.len());
        // one chunk, the hub's, gets a vector; nothing else does
        let hub = want
            .iter()
            .find(|(k, _, t)| *k == KeyKind::Chunk && t.contains("drgnx-hub-call"))
            .unwrap()
            .1;
        c.put(KeyKind::Chunk, 4, &[(hub, vec![1.0, 0.0, 0.0, 0.0])])
            .await
            .unwrap();
        let a = search(
            &store,
            &q("completely unrelated words", Scope::All),
            hrafn::View::Base,
            Some((&c, &[1.0, 0.0, 0.0, 0.0])),
            &unchanged(texts),
        )
        .await
        .unwrap();
        assert_eq!(a.hits[0].path, "core/drgnx-hub.el", "{:?}", a.hits);
        assert_eq!(a.hits[0].routes, ["vector"]);
        assert_eq!(a.model.as_deref(), Some(FP));
        let behind = lag(&store, Some(&c), hrafn::View::Base)
            .await
            .unwrap()
            .files_behind;
        assert!(behind >= 5, "{behind}");
        assert_eq!(a.lag.files_behind, behind);
        let chunks = a.lag.chunks_behind;
        assert!(chunks >= 1, "{chunks}");
        assert!(
            a.lag_line()
                .contains(&format!("pending: {chunks} chunks in {behind} files")),
            "{}",
            a.lag_line()
        );
        assert!(
            a.lag_line()
                .contains("their text is still found by exact, keyword and symbol search"),
            "the pending chunks are never silently missing: {}",
            a.lag_line()
        );
        assert!(!a.lag_line().contains("results are current"));
    })
}

/// Pattern D (Task 12). The cache is shared, so it holds other repos' keys: none of them is ever a hit here, nor takes
/// the place of this repo's own. 250 keys of another repo lie nearer the question than this repo's one vector; it is
/// still the vector route's hit, and the answer has nothing else from the route.
#[test]
fn query_sees_only_its_repos_keys() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let hub = hrafn::missing(&store, &c, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|(k, _, t)| *k == KeyKind::Chunk && t.contains("drgnx-hub-call"))
            .unwrap()
            .1;
        // the question's own direction for the foreign keys; one sign bit off for the repo's key
        let foreign: Vec<([u8; 32], Vec<f32>)> = (0..250u32)
            .map(|i| {
                let mut k = [0xee; 32];
                k[..4].copy_from_slice(&i.to_be_bytes());
                (k, vec![1.0, 0.0, 0.0, 0.0])
            })
            .collect();
        c.put(KeyKind::Chunk, 4, &foreign).await.unwrap();
        c.put(KeyKind::Chunk, 4, &[(hub, vec![0.9, 0.3, 0.0, 0.0])])
            .await
            .unwrap();
        let a = search(
            &store,
            &q("completely unrelated words", Scope::All),
            hrafn::View::Base,
            Some((&c, &[1.0, 0.0, 0.0, 0.0])),
            &unchanged(texts),
        )
        .await
        .unwrap();
        let by_vector: Vec<&str> = a
            .hits
            .iter()
            .filter(|h| h.routes.contains(&"vector"))
            .map(|h| h.path.as_str())
            .collect();
        assert_eq!(by_vector, ["core/drgnx-hub.el"], "{:?}", a.hits);
    })
}

/// Pattern D. The lag and the vectors a query reads are kept between two changes of the store or the cache, never past
/// one: a vector written after a query is the next query's nearest and leaves one file fewer behind, and a commit to
/// a cache that another process writes is seen too.
#[test]
fn what_a_query_keeps_ends_at_the_next_write() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let want = hrafn::missing(&store, &c, 100).await.unwrap();
        let key = |name: &str| {
            want.iter()
                .find(|(k, _, t)| *k == KeyKind::Chunk && t.contains(name))
                .unwrap()
                .1
        };
        c.put(
            KeyKind::Chunk,
            4,
            &[(key("drgnx-hub-call"), vec![1.0, 0.0, 0.0, 0.0])],
        )
        .await
        .unwrap();
        let (query, same) = (
            q("completely unrelated words", Scope::All),
            unchanged(texts),
        );
        let ask = || {
            search(
                &store,
                &query,
                hrafn::View::Base,
                Some((&c, &[0.0, 1.0, 0.0, 0.0])),
                &same,
            )
        };
        let first = ask().await.unwrap();
        assert_eq!(first.hits[0].path, "core/drgnx-hub.el", "{:?}", first.hits);
        let again = ask().await.unwrap();
        assert_eq!(again.lag, first.lag);
        c.put(
            KeyKind::Chunk,
            4,
            &[(key("drgnx-ai-embed"), vec![0.0, 1.0, 0.0, 0.0])],
        )
        .await
        .unwrap();
        let after = ask().await.unwrap();
        assert_eq!(after.hits[0].path, "core/drgnx-ai.el", "{:?}", after.hits);
        assert_eq!(after.lag.files_behind + 1, first.lag.files_behind);
        // a cache that another process writes: its commits are not counted here, so nothing of it is kept
        let theirs = crate::open_on(dir.path().join("vectors"), FP, "{}")
            .await
            .unwrap();
        let ask = || {
            search(
                &store,
                &query,
                hrafn::View::Base,
                Some((&theirs, &[0.0, 1.0, 0.0, 0.0])),
                &same,
            )
        };
        assert_eq!(ask().await.unwrap().hits[0].path, "core/drgnx-ai.el");
        let other = urdr::open_fixture(c.path()).unwrap();
        other.execute("delete from chunk_vec", []).unwrap();
        let gone = ask().await.unwrap();
        assert!(
            gone.hits.iter().all(|h| !h.routes.contains(&"vector")),
            "{:?}",
            gone.hits
        );
        assert_eq!(gone.lag.files_behind, first.lag.files_behind + 1);
    })
}

/// Pattern D (Hrafn Task 37). The vectors are held in memory: a vector written after a query is found by the next one,
/// added to what the memo holds, not read again with every other vector.
#[test]
fn a_new_vector_is_found_by_the_next_query_without_a_rebuild() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let want = hrafn::missing(&store, &c, 100).await.unwrap();
        let key = |name: &str| {
            want.iter()
                .find(|(k, _, t)| *k == KeyKind::Chunk && t.contains(name))
                .unwrap()
                .1
        };
        c.put(
            KeyKind::Chunk,
            4,
            &[(key("drgnx-hub-call"), vec![1.0, 0.0, 0.0, 0.0])],
        )
        .await
        .unwrap();
        let (query, same) = (
            q("completely unrelated words", Scope::All),
            unchanged(texts),
        );
        let ask = || {
            search(
                &store,
                &query,
                hrafn::View::Base,
                Some((&c, &[0.0, 1.0, 0.0, 0.0])),
                &same,
            )
        };
        let first = ask().await.unwrap();
        assert_eq!(first.hits[0].path, "core/drgnx-hub.el", "{:?}", first.hits);
        assert_eq!(hrafn::query::sign_loads(&store), 1);
        c.put(
            KeyKind::Chunk,
            4,
            &[(key("drgnx-ai-embed"), vec![0.0, 1.0, 0.0, 0.0])],
        )
        .await
        .unwrap();
        let after = ask().await.unwrap();
        assert_eq!(after.hits[0].path, "core/drgnx-ai.el", "{:?}", after.hits);
        assert_eq!(
            hrafn::query::sign_loads(&store),
            1,
            "the new vector is added to the memo, not every vector read again"
        );
    })
}

/// Pattern D. The vector scan reads each vector once and looks its chunk up by key: its plan has no scan of `chunk` and
/// no list built from a subquery (that plan took 37 s on a 16,000-chunk project, 55 ms the other way).
#[test]
fn the_vector_scan_plan_is_one_pass_over_the_vectors() {
    saman::block_on_current(async {
        let (dir, store, _texts) = indexed().await;
        let c = cache(dir.path()).await;
        let text = plan_vc(&store, &c, hrafn::query::NEAREST_SQL, 0).await;
        assert!(!text.contains("LIST SUBQUERY"), "{text}");
        assert!(!text.contains("SCAN chunk "), "{text}");
        assert!(text.contains("SCAN vc.chunk_vec"), "{text}");
    })
}

/// Pattern D. The scan touches the vectors and nothing else: a chunk is looked up only for a vector that enters the
/// best 200, not for each of the 50,000 (a subquery per vector was 160 ms of the 180 at 50,000 chunks).
#[test]
fn the_vector_scan_reads_no_chunk_per_vector() {
    saman::block_on_current(async {
        let (dir, store, _texts) = indexed().await;
        let c = cache(dir.path()).await;
        let plan = plan_vc(&store, &c, hrafn::query::NEAREST_SQL, 0).await;
        assert!(!plan.contains("SUBQUERY"), "{plan}");
        assert!(!plan.replace("chunk_vec", "").contains("chunk"), "{plan}");
    })
}

/// Pattern D (Hrafn redesign Task 9, the plan test extended to `path_key`; Task 12, the vectors in the cache). The
/// vector route's own reads, the scan and the re-rank's vectors (a chunk's and its path's, by key), touch the cache's
/// `chunk_vec` and `path_vec` alone: no `chunk`, `symbol`, `file` or `path_key` row; a candidate's chunks are found by
/// the key's index, never by a scan.
#[test]
fn vector_route_reads_no_chunk_rows() {
    saman::block_on_current(async {
        let (dir, store, _texts) = indexed().await;
        let c = cache(dir.path()).await;
        for sql in [
            hrafn::query::NEAREST_SQL,
            hrafn::query::VEC_SQL,
            hrafn::query::PATH_VEC_SQL,
        ] {
            let plan = plan_vc(&store, &c, sql, usize::from(sql.contains("?1"))).await;
            // every table step is of the cache's vectors (a plan names a table by its alias, so the step itself is read)
            for l in plan.lines().map(str::trim_start) {
                if l.starts_with("SEARCH") || l.starts_with("SCAN") {
                    let table = l.split_whitespace().nth(1).unwrap_or_default();
                    assert!(
                        table == "vc.chunk_vec" || table == "vc.path_vec",
                        "{plan}\n{sql}"
                    );
                }
            }
            assert!(plan.contains("_vec"), "{plan}");
        }
        let plan = plan_of(&store, hrafn::query::KEY_CHUNKS_SQL, 2).await;
        assert!(plan.contains("SEARCH c "), "{plan}");
        assert!(
            !plan.lines().any(|l| l.trim_start().starts_with("SCAN")),
            "{plan}"
        );
    })
}

/// Embeds every key the fixture's store lacks: a chunk's vector from CHUNK, a path's from PATH (by its path). How many
/// files' path keys it embedded.
async fn embed_with(
    store: &CodeStore,
    c: &VectorCache,
    chunk: &dyn Fn(&str) -> Vec<f32>,
    path: &dyn Fn(&str) -> Vec<f32>,
) -> usize {
    let want = hrafn::missing(store, c, 1000).await.unwrap();
    let mut paths = 0;
    for kind in [KeyKind::Chunk, KeyKind::Path] {
        let rows: Vec<([u8; 32], Vec<f32>)> = want
            .iter()
            .filter(|(k, _, _)| *k == kind)
            .map(|(_, key, text)| {
                let v = match kind {
                    KeyKind::Chunk => chunk(text),
                    KeyKind::Path => path(text.lines().next().unwrap_or_default()),
                };
                (*key, v)
            })
            .collect();
        if kind == KeyKind::Path {
            // the files' path keys (directories', `dir/`, come too while DIR_WEIGHT is above 0)
            paths = want
                .iter()
                .filter(|(k, _, t)| {
                    *k == kind && !t.lines().next().unwrap_or_default().ends_with('/')
                })
                .count();
        }
        if !rows.is_empty() {
            c.put(kind, DIMS as u32, &rows).await.unwrap();
        }
    }
    paths
}

/// Pattern D (Hrafn redesign Task 9). Every chunk has one vector, so the chunk term ties them all; the question is
/// near one file's path only: that file's chunk comes first, through the vector route alone. With the path's weight at
/// 0 the tie stands, and the hub's file is not first.
#[test]
fn path_vector_lifts_the_file_named_by_the_query() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let paths = embed_with(&store, &c, &|_| vec![1.0, 0.0, 0.0, 0.0], &|p| {
            if p == "core/drgnx-hub.el" {
                vec![0.0, 1.0, 0.0, 0.0]
            } else {
                vec![0.0, 0.0, 1.0, 0.0]
            }
        })
        .await;
        let wanted = fixture().iter().filter(|f| !f.generated).count();
        assert_eq!(paths, wanted, "one path key per file that has vectors");
        let qv: [f32; 4] = [0.6, 0.8, 0.0, 0.0];
        let now = unchanged(texts);
        let ask = |w: f32| {
            let q = Query {
                path_weight: w,
                ..q("completely unrelated words", Scope::All)
            };
            let now = &now;
            let (store, c) = (&store, &c);
            async move {
                search(store, &q, hrafn::View::Base, Some((c, &qv)), now)
                    .await
                    .unwrap()
            }
        };
        let a = ask(hrafn::query::PATH_WEIGHT).await;
        assert_eq!(a.hits[0].path, "core/drgnx-hub.el", "{:?}", a.hits);
        assert_eq!(a.hits[0].routes, ["vector"]);
        let flat = ask(0.0).await;
        assert_ne!(flat.hits[0].path, "core/drgnx-hub.el", "{:?}", flat.hits);
    })
}

/// Pattern D (Hrafn redesign Task 9, schema 12). One text in two files of one parse key is one key, one vector and one
/// chunk row, so one hit (under its first path): content is shared, not copied per file.
#[test]
fn one_key_in_two_files_is_one_hit() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let same =
            ";;; util.el --- shared helpers\n\n(defun util-clamp (x)\n  \"Clamp X.\"\n  x)\n";
        let other =
            ";;; other.el --- something else\n\n(defun other-thing ()\n  \"Other.\"\n  nil)\n";
        let files = [
            ("lib/a/util.el", same),
            ("lib/b/util.el", same),
            ("other.el", other),
        ];
        let listed: Vec<Listed> = files
            .iter()
            .map(|(p, t)| Listed {
                path: (*p).into(),
                blob: format!("blob-{}", t.len()),
                class: Class::Code,
                lang: Lang::parse("elisp"),
                generated: false,
                embed: true,
                size: t.len() as u64,
                digest: None,
                parsed: true,
            })
            .collect();
        let by_path: HashMap<&str, &str> = files.iter().copied().collect();
        refresh(
            &store,
            &listed,
            &hrafn::read_with({
                let by_path = by_path.clone();
                move |_, p| {
                    by_path
                        .get(p)
                        .map(|t| t.as_bytes().to_vec())
                        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                }
            }),
            &[],
        )
        .await
        .unwrap();
        let c = cache(dir.path()).await;
        let want = hrafn::missing(&store, &c, 100).await.unwrap();
        let chunks: Vec<_> = want
            .iter()
            .filter(|(k, _, _)| *k == KeyKind::Chunk)
            .collect();
        assert_eq!(chunks.len(), 2, "one key for the shared text: {chunks:?}");
        embed_with(
            &store,
            &c,
            &|t| {
                if t.contains("util-clamp") {
                    vec![1.0, 0.0, 0.0, 0.0]
                } else {
                    vec![0.0, 1.0, 0.0, 0.0]
                }
            },
            &|_| vec![0.0, 0.0, 0.0, 1.0],
        )
        .await;
        let a = search(
            &store,
            &q("completely unrelated words", Scope::All),
            hrafn::View::Base,
            Some((&c, &[1.0, 0.0, 0.0, 0.0])),
            &hrafn::now_with(move |_, p| by_path.get(p).map(|t| t.to_string())),
        )
        .await
        .unwrap();
        let first_two: Vec<&str> = a.hits.iter().take(2).map(|h| h.path.as_str()).collect();
        assert_eq!(first_two, ["lib/a/util.el", "other.el"], "{:?}", a.hits);
        assert!(a.hits.iter().take(2).all(|h| h.routes == ["vector"]));
    })
}

/// Pattern D. The lag every answer carries is counted on an index: a scan of the chunk table reads every chunk's text
/// (100 ms of each query at 50,000 chunks, twice more with a model).
#[test]
fn the_lag_counts_are_passes_over_an_index() {
    saman::block_on_current(async {
        let (dir, store, _texts) = indexed().await;
        let c = cache(dir.path()).await;
        for sql in [
            hrafn::index::LAG_TOTAL_SQL,
            hrafn::index::LAG_KEYS_SQL,
            hrafn::index::LAG_HELD_SQL,
        ] {
            let plan = plan_vc(&store, &c, sql, usize::from(sql.contains("?1"))).await;
            for line in plan.lines().filter(|l| l.trim().starts_with("SCAN")) {
                assert!(line.contains("COVERING INDEX"), "{line}\n{plan}");
            }
        }
    })
}

/// Pattern D. A path or symbol-name question reads the small tables (`file`, an index of symbol names), not the chunk
/// table with its text or a scan of every symbol: 7 ms per path token and 18 ms per name at 50,000 chunks.
#[test]
fn path_and_name_routes_do_not_scan_chunks_or_symbols() {
    saman::block_on_current(async {
        let (_dir, store, _texts) = indexed().await;
        for sql in [hrafn::query::PATH_ANY_SQL, hrafn::query::PATH_NAME_SQL] {
            let plan = plan_of(&store, sql, if sql.contains("?2") { 2 } else { 1 }).await;
            // the base's rows of `file`, by its primary key's first column (the view's tree)
            assert!(
                plan.contains("SEARCH f USING PRIMARY KEY (tree=?)"),
                "{plan}"
            );
            assert!(!plan.contains("SCAN c"), "{plan}");
        }
        let plan = plan_of(&store, hrafn::query::NAME_PREFIX_SQL, 1).await;
        assert!(plan.contains("symbol_name_nc"), "{plan}");
        assert!(!plan.contains("SCAN"), "{plan}");
    })
}

/// The plan of SQL with BINDS parameters bound, one line per step.
async fn plan_of(store: &CodeStore, sql: &str, binds: usize) -> String {
    let sql = format!("explain query plan {sql}");
    store
        .handle()
        .read(move |c| {
            let mut st = c.prepare(&sql)?;
            let rows = st
                .query_map(
                    rusqlite::params_from_iter(vec!["x"; binds.max(st.parameter_count())]),
                    |r| r.get::<_, String>(3),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows.join("\n"))
        })
        .await
        .unwrap()
}

/// [`plan_of`] with the cache C attached (`vc`), for the SQL that reads vectors.
async fn plan_vc(store: &CodeStore, c: &VectorCache, sql: &str, binds: usize) -> String {
    let sql = format!("explain query plan {sql}");
    store
        .attach_cache(c.path(), move |c| {
            let mut st = c.prepare(&sql)?;
            let rows = st
                .query_map(
                    rusqlite::params_from_iter(vec!["x"; binds.max(st.parameter_count())]),
                    |r| r.get::<_, String>(3),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows.join("\n"))
        })
        .await
        .unwrap()
}

/// Pattern D. In a file that has not changed, no hit moves, whatever the chunk starts with (a blank line, an attribute):
/// the hit's lines are the chunk's own, and it is not marked as found again.
#[test]
fn an_unchanged_file_moves_no_hit() {
    saman::block_on_current(async {
        let text = "use std::fmt;\n\npub const FIRST_LIMIT: usize = 64;\n\n/// How long the second waits.\npub const SECOND_WAIT: u64 = 5;\n\n#[derive(Debug)]\nstruct ThirdArgs {\n    a: u32,\n}\n\nfn fourth_helper() -> u32 {\n    7\n}\n";
        let dir = tempfile::tempdir().unwrap();
        let store = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let listed = vec![Listed {
            path: "src/lib.rs".into(),
            blob: "b".into(),
            class: Class::Code,
            lang: Lang::RUST,
            generated: false,
            embed: true,
            size: text.len() as u64,
            digest: None,
            parsed: true,
        }];
        refresh(
            &store,
            &listed,
            &hrafn::read_with(move |_, _| Ok(text.as_bytes().to_vec())),
            &[],
        )
        .await
        .unwrap();
        let starts: Vec<(i64, String)> = store
            .handle()
            .read(|c| {
                let mut st = c.prepare(
                    "select s.name, c.line_start from symbol s join chunk c on c.id = s.chunk",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get::<_, i64>(1)?, r.get::<_, String>(0)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert!(starts.len() >= 4, "{starts:?}");
        for (line, name) in starts {
            let a = search(
                &store,
                &q(&name, Scope::All),
                hrafn::View::Base,
                None,
                &hrafn::now_with(move |_, _| Some(text.to_string())),
            )
            .await
            .unwrap();
            let h = &a.hits[0];
            assert_eq!(
                (h.line_start as i64, h.reanchored),
                (line, false),
                "{name}: {h:?}"
            );
        }
    })
}

/// Pattern D. The file grew three lines at its top since it was indexed: the hit's lines are found again and move.
#[test]
fn reanchors_moved_hit() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let still = search(
            &store,
            &q("drgnx-hub-call", Scope::All),
            hrafn::View::Base,
            None,
            &unchanged(texts.clone()),
        )
        .await
        .unwrap();
        let before = still.hits[0].clone();
        assert!(!before.reanchored);
        let now = texts.clone();
        let moved = hrafn::now_with(move |_, p| {
            now.get(p).map(|t| {
                if p == "core/drgnx-hub.el" {
                    format!(";; one\n;; two\n;; three\n{t}")
                } else {
                    t.to_string()
                }
            })
        });
        let after = search(
            &store,
            &q("drgnx-hub-call", Scope::All),
            hrafn::View::Base,
            None,
            &moved,
        )
        .await
        .unwrap();
        let hit = &after.hits[0];
        assert_eq!(hit.path, "core/drgnx-hub.el");
        assert!(hit.reanchored);
        assert_eq!(
            (hit.line_start, hit.line_end),
            (before.line_start + 3, before.line_end + 3)
        );
        // a file that is gone keeps the lines it had
        let gone = search(
            &store,
            &q("drgnx-hub-call", Scope::All),
            hrafn::View::Base,
            None,
            &hrafn::now_with(|_, _| None),
        )
        .await
        .unwrap();
        assert_eq!(gone.hits[0].line_start, before.line_start);
        assert!(!gone.hits[0].reanchored);
    })
}

/// Pattern D. The ranks of three queries with vectors off, frozen: a change to a route, a weight or the demotion
/// shows here.
#[test]
fn golden_ranks_vectors_off() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let now = unchanged(texts);
        let mut got = Vec::new();
        for text in ["timer", "run BODY with a timer", "hub answer"] {
            let a = search(&store, &q(text, Scope::All), hrafn::View::Base, None, &now)
                .await
                .unwrap();
            got.push((
                text,
                a.hits
                    .iter()
                    .map(|h| h.path.as_str().to_string())
                    .collect::<Vec<_>>(),
            ));
        }
        let golden: Vec<(&str, Vec<&str>)> = vec![
            (
                "timer",
                vec![
                    "core/drgnx-timer.el",
                    // its heading "Timers" is a symbol since markdown headings are (Task 28)
                    "docs/timers.md",
                    "core/drgnx-macro.el",
                    "core/drgnx-var.el",
                    "core/drgnx-loaddefs.el",
                    "test/drgnx-timer-test.el",
                ],
            ),
            (
                "run BODY with a timer",
                vec![
                    "core/drgnx-macro.el",
                    "core/drgnx-timer.el",
                    "docs/timers.md",
                    "core/drgnx-var.el",
                    "core/drgnx-loaddefs.el",
                    "test/drgnx-timer-test.el",
                ],
            ),
            ("hub answer", vec!["core/drgnx-hub.el"]),
        ];
        assert_eq!(
            format!("{got:#?}"),
            format!("{golden:#?}"),
            "the frozen ranks differ"
        );
    })
}

/// FILES (path, text, class) indexed; the store and the texts.
async fn indexed_with(
    files: &[(&'static str, &'static str, Class)],
) -> (
    tempfile::TempDir,
    CodeStore,
    HashMap<&'static str, &'static str>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    let listed: Vec<Listed> = files
        .iter()
        .map(|(p, t, class)| Listed {
            path: (*p).into(),
            blob: format!("blob-{p}"),
            class: *class,
            lang: hrafn::classify(p, t.as_bytes()).0,
            generated: false,
            embed: true,
            size: t.len() as u64,
            digest: None,
            parsed: true,
        })
        .collect();
    let texts: HashMap<&str, &str> = files.iter().map(|(p, t, _)| (*p, *t)).collect();
    let by_path = texts.clone();
    refresh(
        &store,
        &listed,
        &hrafn::read_with(move |_, p| {
            by_path
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }),
        &[],
    )
    .await
    .unwrap();
    (dir, store, texts)
}

/// Pattern D. A query that is one exact identifier or setting key (it holds `-`, `_`, `:`, `/` or `.`) puts the chunks
/// that hold it literally first, after its definitions: a data form in a test fixture that names it, above the code
/// that only shares its words; a key in a string, above the code whose words it shares.
#[test]
fn an_exact_identifier_or_key_ranks_its_literal_chunks_first() {
    saman::block_on_current(async {
        let files = [
            (
                "core/browser.el",
                ";;; browser.el --- the agents' browser\n\n(defun drgnx-browser-memory-watch (high)\n  \"Watch the agents' browser memory; stop it past HIGH.\"\n  (ignore high))\n",
                Class::Code,
            ),
            (
                "core/agents.el",
                ";;; agents.el --- agents\n\n(defun drgnx-agents-memory (agents)\n  \"The memory the AGENTS' browser holds, high or low.\"\n  (ignore agents))\n",
                Class::Code,
            ),
            (
                "test/fixtures/settings/defaults.el",
                "(drgnx-settings\n (drgnx-agents-session-memory \"4G\")\n (drgnx-agents-browser-memory-high 80)\n (drgnx-agents-history t))\n",
                Class::Test,
            ),
            (
                "src/fresh.rs",
                "/// How long a query may embed the edits.\npub fn fresh_limit(v: &Values) -> u64 {\n    v.get(\"search.fresh-ms\").unwrap_or(150)\n}\n",
                Class::Code,
            ),
            (
                "src/search.rs",
                "/// The search is fresh: every query sees the edits, in ms.\npub fn search_fresh(ms: u64) -> bool {\n    ms > 0\n}\n",
                Class::Code,
            ),
        ];
        let (_dir, store, texts) = indexed_with(&files).await;
        let now = unchanged(texts);
        for (query, want) in [
            (
                "drgnx-agents-browser-memory-high",
                "test/fixtures/settings/defaults.el",
            ),
            ("search.fresh-ms", "src/fresh.rs"),
        ] {
            let a = search(
                &store,
                &q(query, Scope::Code),
                hrafn::View::Base,
                None,
                &now,
            )
            .await
            .unwrap();
            assert_eq!(
                a.hits.first().map(|h| h.path.as_str()),
                Some(want),
                "{query}: {:?}",
                a.hits
            );
            assert!(a.hits[0].routes.contains(&"exact"), "{:?}", a.hits[0]);
        }
    })
}

/// Pattern D. A query of three words or more that a chunk holds as written (a log message, an error text, a test row's
/// name) puts that chunk first, above chunks that only share its words more often (batch 3: `entity vectors made`
/// ranked the module about entity vectors above the one line that logs it; batch 4: `work.db is open`, and a row's
/// string in a test module ranked below the chunk before it).
#[test]
fn a_phrase_of_three_words_or_more_ranks_the_chunks_that_hold_it_first() {
    saman::block_on_current(async {
        let files = [
            (
                "src/db.rs",
                "/// Opens work.db, the work's db: the work db is open once, and work.db is read.\npub fn open_work_db(path: &str) -> bool {\n    path.is_empty()\n}\n",
                Class::Code,
            ),
            (
                "src/hub.rs",
                "/// The hub's start.\npub fn serve(path: &str) {\n    tracing::info!(path, \"work.db is open\");\n}\n",
                Class::Code,
            ),
            (
                "src/grants.rs",
                "/// A grant: a project grant or a global grant, each grant is a grant of the user's.\npub fn grant_of(project: bool) -> bool {\n    project\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn rows() {\n        let rows = [(\"a project grant is not a global grant\", 1)];\n        assert_eq!(rows.len(), 1);\n    }\n}\n",
                Class::Code,
            ),
            (
                "src/embed.rs",
                "//! Entity vectors: the entity vectors are made by the gateway's providers.\n\n/// Makes the entity vectors, made from each entity's text: entity vectors, made once.\npub fn fill_entity_vectors(entity: &str) -> usize {\n    entity.len()\n}\n",
                Class::Code,
            ),
            (
                "src/server.rs",
                "/// One step of the background pass.\npub fn embed_idle(embedded: usize, denied: usize) {\n    tracing::info!(embedded, denied, \"entity vectors made\");\n}\n",
                Class::Code,
            ),
            (
                "src/tracker.rs",
                "/// How far the vectors of the entities are behind.\npub fn vectors_behind(entities: usize) -> usize {\n    entities\n}\n",
                Class::Code,
            ),
        ];
        let (_dir, store, texts) = indexed_with(&files).await;
        let now = unchanged(texts);
        // the file and the line that holds the phrase: the first hit's lines hold it
        for (query, want, line) in [
            ("entity vectors made", "src/server.rs", 3),
            ("work.db is open", "src/hub.rs", 3),
            ("a project grant is not a global grant", "src/grants.rs", 10),
        ] {
            let a = search(
                &store,
                &q(query, Scope::Code),
                hrafn::View::Base,
                None,
                &now,
            )
            .await
            .unwrap();
            assert!(
                a.hits
                    .first()
                    .is_some_and(|h| h.path == want && h.line_start <= line && line <= h.line_end),
                "{query}: {:?}",
                a.hits
            );
            assert!(a.hits[0].routes.contains(&"exact"), "{:?}", a.hits[0]);
        }
    })
}

/// Pattern D. A call as written, through its type's path and with its parenthesis (`TreeSpec::main(`), finds the
/// chunks that make the call, before the chunks that only share its words.
#[test]
fn a_path_call_as_written_finds_its_callers() {
    saman::block_on_current(async {
        let files = [
            (
                "src/watch.rs",
                "pub struct TreeSpec {\n    pub root: String,\n}\n\nimpl TreeSpec {\n    /// The main tree of ROOT.\n    pub fn main(root: &str) -> TreeSpec {\n        TreeSpec { root: root.into() }\n    }\n}\n",
                Class::Code,
            ),
            (
                "src/other.rs",
                "/// The main spec: a TreeSpec's main tree, the main one.\npub fn main_spec() -> bool {\n    true\n}\n",
                Class::Code,
            ),
            (
                "src/methods.rs",
                "pub fn open(root: &str) -> usize {\n    let spec = TreeSpec::main(root);\n    spec.root.len()\n}\n",
                Class::Code,
            ),
        ];
        let (_dir, store, texts) = indexed_with(&files).await;
        let a = search(
            &store,
            &q("TreeSpec::main(", Scope::Code),
            hrafn::View::Base,
            None,
            &unchanged(texts),
        )
        .await
        .unwrap();
        assert_eq!(
            a.hits.first().map(|h| h.path.as_str()),
            Some("src/methods.rs"),
            "{:?}",
            a.hits
        );
        assert!(a.hits[0].routes.contains(&"exact"), "{:?}", a.hits[0]);
    })
}

/// Pattern D. A text file of an extension no grammar knows is indexed as plain text: its words are found.
#[test]
fn a_file_with_no_grammar_is_searched_as_text() {
    saman::block_on_current(async {
        let files = [(
            "etc/engine.conf.tmpl",
            "listen = 127.0.0.1\nwarm-engine-marker = always\n",
            Class::Code,
        )];
        assert_eq!(
            hrafn::classify(files[0].0, files[0].1.as_bytes()).0,
            Lang::TEXT
        );
        let (_dir, store, texts) = indexed_with(&files).await;
        let a = search(
            &store,
            &q("warm-engine-marker", Scope::Code),
            hrafn::View::Base,
            None,
            &unchanged(texts),
        )
        .await
        .unwrap();
        assert_eq!(
            a.hits.first().map(|h| h.path.as_str()),
            Some("etc/engine.conf.tmpl"),
            "{:?}",
            a.hits
        );
    })
}

/// A reranker that scores the later documents higher: the last one first.
struct Backwards;

impl hrafn::rerank::Reranker for Backwards {
    fn score<'a>(
        &'a self,
        _: &'a str,
        docs: &'a [String],
    ) -> hrafn::rerank::BoxFuture<'a, Result<Vec<f32>, hrafn::rerank::RerankError>> {
        Box::pin(async move { Ok((0..docs.len()).map(|i| i as f32).collect()) })
    }
}

/// A reranker that is down.
struct Down;

impl hrafn::rerank::Reranker for Down {
    fn score<'a>(
        &'a self,
        _: &'a str,
        _: &'a [String],
    ) -> hrafn::rerank::BoxFuture<'a, Result<Vec<f32>, hrafn::rerank::RerankError>> {
        Box::pin(async { Err(hrafn::rerank::RerankError("connection refused".into())) })
    }
}

/// Pattern D (one-engine design §3 L3.4). `search_reranked` asks the search for the top [`hrafn::rerank::TOP`], puts
/// the reranker's order on it and cuts the answer back to the question's `k`; without a reranker it is `search`, and a
/// reranker that fails leaves the fused order and says why.
#[test]
fn search_reranked_reorders_the_top_cuts_to_k_and_keeps_the_answer_when_it_fails() {
    use hrafn::rerank::search_reranked;
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let now = unchanged(texts);
        let mut query = q("timer", Scope::All);
        query.k = 3;
        let plain = search(&store, &query, hrafn::View::Base, None, &now)
            .await
            .unwrap();
        assert_eq!(plain.hits.len(), 3, "{:?}", plain.hits);
        let none = search_reranked(&store, &query, hrafn::View::Base, None, &now, None)
            .await
            .unwrap();
        assert_eq!(none.hits, plain.hits, "no reranker: the search");
        let back = search_reranked(
            &store,
            &query,
            hrafn::View::Base,
            None,
            &now,
            Some(&Backwards),
        )
        .await
        .unwrap();
        assert_eq!(back.hits.len(), 3, "cut to k: {:?}", back.hits);
        assert!(back.hits.iter().all(|h| h.routes.contains(&"rerank")));
        assert_ne!(
            back.hits[0].path, plain.hits[0].path,
            "the reranker's last is first: {:?}",
            back.hits
        );
        let down = search_reranked(&store, &query, hrafn::View::Base, None, &now, Some(&Down))
            .await
            .unwrap();
        assert_eq!(down.hits, plain.hits, "the fused order stays");
        assert!(
            down.notices
                .iter()
                .any(|n| n.kind() == hrafn::NoticeKind::Rerank
                    && n.detail().contains("connection refused")),
            "{:?}",
            down.notices
        );
        assert!(
            down.lag_line().contains("rerank: "),
            "the line names it: {}",
            down.lag_line()
        );
    })
}

/// A memory chunk of PATH whose vector is V.
fn mem_chunk(path: &str, line: u32, text: &str, v: &[f32]) -> hrafn::query::MemChunk {
    let (mut vec, ints, scale) = hrafn::cache::quantize_around(v, None);
    vec.extend(ints.into_iter().map(|i| i as u8));
    hrafn::query::MemChunk {
        path: path.into(),
        line_start: line,
        line_end: line + 2,
        symbol: None,
        class: "code".into(),
        generated: false,
        embed_text: text.into(),
        row: hrafn::cache::QuantRow {
            key: [7; 32],
            bits: 8,
            vec,
            scale,
        },
    }
}

/// The hidden paths' stored chunks leave the answer, and the memory chunk of such a path ranks by its own vector, with
/// its own text and lines.
#[test]
fn a_memory_chunk_ranks_by_its_vector_and_the_stored_chunks_of_its_path_leave() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let want = hrafn::missing(&store, &c, 100).await.unwrap();
        let hub = want
            .iter()
            .find(|(k, _, t)| *k == KeyKind::Chunk && t.contains("drgnx-hub-call"))
            .unwrap()
            .1;
        c.put(KeyKind::Chunk, 4, &[(hub, vec![0.0, 1.0, 0.0, 0.0])])
            .await
            .unwrap();
        let extra = hrafn::query::Extra {
            hidden: ["core/drgnx-hub.el".to_owned()].into(),
            chunks: vec![mem_chunk(
                "core/drgnx-hub.el",
                10,
                "(defun the-new-text ())",
                &[1.0, 0.0, 0.0, 0.0],
            )],
            paths: None,
        };
        let a = hrafn::query::search_with(
            &store,
            &q("completely unrelated words", Scope::All),
            hrafn::View::Base,
            Some((&c, &[1.0, 0.0, 0.0, 0.0])),
            &unchanged(texts),
            std::sync::Arc::new(extra),
        )
        .await
        .unwrap();
        let first = &a.hits[0];
        assert_eq!(
            (first.path.as_str(), first.line_start, first.line_end),
            ("core/drgnx-hub.el", 10, 12),
            "{:?}",
            a.hits
        );
        assert_eq!(first.routes, ["vector"]);
        assert!(first.preview.contains("the-new-text"), "{}", first.preview);
        assert!(!first.reanchored);
        assert!(
            a.hits.iter().all(|h| !h.preview.contains("drgnx-hub-call")),
            "{:?}",
            a.hits
        );
    })
}

/// A hidden path is in no list: not as the definition of a name, not by its keywords, not by its path.
#[test]
fn a_hidden_path_leaves_the_name_keyword_and_path_lists() {
    saman::block_on_current(async {
        let (_dir, store, texts) = indexed().await;
        let now = unchanged(texts);
        let query = q("drgnx-timer-fire", Scope::All);
        let extra = hrafn::query::Extra {
            hidden: ["core/drgnx-timer.el".to_owned()].into(),
            chunks: Vec::new(),
            paths: None,
        };
        let a = hrafn::query::search_with(
            &store,
            &query,
            hrafn::View::Base,
            None,
            &now,
            std::sync::Arc::new(extra),
        )
        .await
        .unwrap();
        assert!(!a.hits.is_empty());
        assert!(
            a.hits.iter().all(|h| h.path != "core/drgnx-timer.el"),
            "{:?}",
            a.hits
        );
    })
}

/// A chunk of a text that no store holds has the key that the same text in a stored file has, so its vector is the
/// cached one.
#[test]
fn the_chunks_of_an_unstored_text_have_the_keys_that_the_store_embeds() {
    saman::block_on_current(async {
        let (dir, store, texts) = indexed().await;
        let c = cache(dir.path()).await;
        let stored: Vec<[u8; 32]> = hrafn::missing(&store, &c, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|(k, ..)| *k == KeyKind::Chunk)
            .map(|(_, key, _)| key)
            .collect();
        let got = hrafn::index::unstored_chunks(
            &store.parsers().current(),
            "core/drgnx-hub.el",
            texts["core/drgnx-hub.el"].as_bytes(),
            None,
        )
        .await
        .unwrap();
        assert!(
            got.iter().any(|u| u.embed_text.contains("drgnx-hub-call")),
            "{got:?}"
        );
        for u in &got {
            assert!(stored.contains(&u.key), "{u:?}");
            assert!(u.line_start >= 1 && u.class == "code", "{u:?}");
        }
    })
}

/// Pattern D. Questions that run while the vectors are written, again and again: a question that is asked after a write was
/// answered counts that write, whatever the questions that began before it kept.
#[test]
fn a_question_after_a_write_never_takes_what_an_older_one_kept() {
    saman::Executor::new(4).unwrap().drive(async {
        let (dir, store, _) = indexed().await;
        let c = cache(dir.path()).await;
        let behind = async || {
            lag(&store, Some(&c), hrafn::View::Base)
                .await
                .unwrap()
                .chunks_behind
        };
        let mut left = behind().await;
        let keys: Vec<[u8; 32]> = hrafn::missing(&store, &c, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|(kind, _, _)| *kind == KeyKind::Chunk)
            .map(|(_, key, _)| key)
            .collect();
        assert_eq!(keys.len(), left as usize, "each chunk has a key of its own");
        for round in 0..20 {
            for key in &keys {
                let row = [(*key, vec![1.0, 0.0, 0.0, 0.0])];
                let (put, _, _) = tokio::join!(c.put(KeyKind::Chunk, 4, &row), behind(), behind());
                put.unwrap();
                left = left.saturating_sub(1);
                assert_eq!(behind().await, left, "round {round}");
            }
        }
    });
}

/// A store of 12 code files with `zulualpha`, 4 of them with `yankeebeta` too, and 12 docs with both and `xraygamma`.
async fn groups() -> (
    tempfile::TempDir,
    CodeStore,
    HashMap<&'static str, &'static str>,
) {
    let mut files: Vec<(&'static str, &'static str, Class)> = Vec::new();
    for i in 0..12 {
        let beta = if i < 4 { " yankeebeta" } else { "" };
        files.push((
            format!("core/c{i:02}.el").leak(),
            format!("(defun c{i:02}-run ()\n  \"Run the zulualpha{beta} step {i}.\"\n  {i})\n")
                .leak(),
            Class::Code,
        ));
        files.push((
            format!("docs/d{i:02}.md").leak(),
            format!("# Note {i}\n\nThe zulualpha, the yankeebeta and the xraygamma of note {i}.\n")
                .leak(),
            Class::Docs,
        ));
    }
    indexed_with(&files).await
}

/// The code hits of `Auto` are those of `Code`: same files, lines, scores and order, with and without vectors and with
/// and without a reranker. The docs take no place of theirs, and the reranker leaves the docs as they are.
#[test]
fn the_code_hits_of_auto_are_those_of_code() {
    saman::block_on_current(async {
        // the second store has more code hits than the limit, and docs beside them: a docs hit that took part in the
        // order would push code out of the limit
        for (d, store, texts) in [indexed().await, groups().await] {
            let now = unchanged(texts);
            let c = cache(d.path()).await;
            let spread = |t: &str| {
                let mut v = vec![0.0_f32; DIMS];
                for (i, b) in t.bytes().enumerate() {
                    v[i % DIMS] += f32::from(b % 7) - 3.0;
                }
                v
            };
            embed_with(&store, &c, &spread, &spread).await;
            let rows = |hits: &[hrafn::query::Hit], docs: bool| -> Vec<(String, u32, u32, f64)> {
                hits.iter()
                    .filter(|h| h.docs == docs)
                    .map(|h| (h.path.clone(), h.line_start, h.line_end, h.score))
                    .collect()
            };
            let mut seen_docs = 0;
            for text in [
                "timer",
                "timer fires",
                "drgnx-timer-fire",
                "drgnx-with-timer",
                "drgnx-timer-table",
                "drgnx-hub-call",
                "drgnx-ai-embed",
                "when is the timer due",
                "send a method to the hub",
                "embed texts",
                "live timers table",
                "run the timer",
                "fires when due",
                "provider of the embed role",
                "macros",
                "tests",
                "the function runs it",
                "params and answer",
                "body with a timer",
                "due",
                "zulualpha",
                "yankeebeta",
            ] {
                let v = spread(text);
                for vectors in [false, true] {
                    let qvec = vectors.then_some((&c, v.as_slice()));
                    let ask = async |scope, rr: Option<&dyn hrafn::rerank::Reranker>| {
                        hrafn::rerank::search_reranked(
                            &store,
                            &q(text, scope),
                            hrafn::View::Base,
                            qvec,
                            &now,
                            rr,
                        )
                        .await
                        .unwrap()
                        .hits
                    };
                    let mut docs = Vec::new();
                    for rr in [None, Some(&Backwards as &dyn hrafn::rerank::Reranker)] {
                        let code = ask(Scope::Code, rr).await;
                        let auto = ask(Scope::Auto, rr).await;
                        assert_eq!(rows(&auto, false), rows(&code, false), "{text} {vectors}");
                        seen_docs += auto.iter().filter(|h| h.docs).count();
                        docs.push(rows(&auto, true));
                    }
                    assert_eq!(
                        docs[0], docs[1],
                        "{text} {vectors}: the reranker moved the docs"
                    );
                }
            }
            assert!(seen_docs > 0, "no question had a docs hit");
        }
    });
}

/// Three docs hits after code that fills the limit; more when the code does not fill it.
#[test]
fn auto_adds_three_docs_or_fills_the_limit() {
    saman::block_on_current(async {
        let (_d, store, texts) = groups().await;
        let now = unchanged(texts);
        for (text, k, code, docs) in [
            ("zulualpha", 10, 10, 3),
            ("yankeebeta", 10, 4, 6),
            ("xraygamma", 10, 0, 10),
            ("zulualpha", 1, 1, 1),
        ] {
            let mut ask = q(text, Scope::Auto);
            ask.k = k;
            let a = search(&store, &ask, hrafn::View::Base, None, &now)
                .await
                .unwrap();
            let marked: Vec<bool> = a.hits.iter().map(|h| h.docs).collect();
            let want: Vec<bool> = (0..code + docs).map(|i| i >= code).collect();
            assert_eq!(marked, want, "{text} {k}: {:?}", a.hits);
            assert!(
                a.hits.iter().all(|h| h.path.starts_with("docs/") == h.docs),
                "{:?}",
                a.hits
            );
        }
    });
}

/// COUNT files `DIR/nN.EXT` of CLASS, each with the text that TEXT gives for N.
fn many(
    dir: &str,
    ext: &str,
    class: Class,
    count: usize,
    text: impl Fn(usize) -> String,
) -> Vec<(&'static str, &'static str, Class)> {
    (0..count)
        .map(|n| {
            let path: &'static str = Box::leak(format!("{dir}/n{n}.{ext}").into_boxed_str());
            let text: &'static str = Box::leak(text(n).into_boxed_str());
            (path, text, class)
        })
        .collect()
}

fn strong(n: usize) -> String {
    format!("(defun noise-{n} ()\n  \"Wait longer each time before trying again.\"\n  {n})\n")
}

const WEAK: &str = "(defun hold-wait (n)\n  \"The pause grows with each try.\"\n  n)\n";
const QUESTION: &str = "wait longer each time before trying again";

/// The hits of TEXT in SCOPE, over the files that PATH keeps (none: all of them).
async fn narrowed(
    store: &CodeStore,
    now: &hrafn::NowText,
    (text, scope): (&str, Scope),
    path: Option<&str>,
    qvec: Option<&VectorCache>,
) -> Vec<String> {
    let paths =
        path.map(|p| std::sync::Arc::new(hrafn::files::PathGlobs::new(&[p.to_owned()], &[])));
    let extra = hrafn::query::Extra {
        paths,
        ..Default::default()
    };
    let a = hrafn::query::search_with(
        store,
        &q(text, scope),
        hrafn::View::Base,
        qvec.map(|c| (c, &[1.0f32, 0.0, 0.0, 0.0][..])),
        now,
        std::sync::Arc::new(extra),
    )
    .await
    .unwrap();
    a.hits.into_iter().map(|h| h.path).collect()
}

/// A question about one file or folder is ranked over its chunks, however many chunks outside it hold the words
/// better. The same text in a file that the filter does not keep is not the hit's.
#[test]
fn a_path_filter_goes_before_every_limit() {
    saman::block_on_current(async {
        let mut files = many("noise", "el", Class::Code, 150, strong);
        files.push(("core/engine_hold.el", WEAK, Class::Code));
        files.push(("zz/copy.el", WEAK, Class::Code));
        let (_d, store, texts) = indexed_with(&files).await;
        let now = unchanged(texts);
        let ask = (QUESTION, Scope::Code);
        let all = narrowed(&store, &now, ask, None, None).await;
        assert!(all.iter().all(|p| p.starts_with("noise/")), "{all:?}");
        for path in ["core/engine_hold.el", "core/", "zz/copy.el"] {
            let got = narrowed(&store, &now, ask, Some(path), None).await;
            let want = if path == "core/" {
                "core/engine_hold.el"
            } else {
                path
            };
            assert_eq!(got, [want], "{path}");
        }
        // a name's definitions are filtered before their list is cut too
        let name = ("noise", Scope::Code);
        let got = narrowed(&store, &now, name, Some("noise/n149.el"), None).await;
        assert_eq!(got, ["noise/n149.el"]);
    });
}

/// The same holds above [`hrafn::query::SMALL`] chunks, where candidate lists are kept: they are lists of the filter's
/// chunks alone, by words and by vectors.
#[test]
fn a_filter_over_many_chunks_keeps_its_own_candidate_lists() {
    saman::block_on_current(async {
        let filler = hrafn::query::SMALL + 100;
        let mut files = many("big", "el", Class::Code, filler, |n| {
            format!("(defun filler-{n} ()\n  {n})\n")
        });
        files.extend(many("other", "el", Class::Code, 150, strong));
        files.push(("big/engine_hold.el", WEAK, Class::Code));
        let (dir, store, texts) = indexed_with(&files).await;
        let now = unchanged(texts);
        let ask = (QUESTION, Scope::Code);
        let got = narrowed(&store, &now, ask, Some("big/"), None).await;
        assert_eq!(
            got.first().map(String::as_str),
            Some("big/engine_hold.el"),
            "{got:?}"
        );

        let c = cache(dir.path()).await;
        let want = hrafn::missing(&store, &c, 10_000).await.unwrap();
        let rows: Vec<([u8; 32], Vec<f32>)> = want
            .iter()
            .filter(|(k, _, _)| *k == KeyKind::Chunk)
            .map(|(_, key, text)| {
                let v = if text.contains("Wait longer") {
                    vec![1.0, 0.0, 0.0, 0.0]
                } else if text.contains("hold-wait") {
                    vec![0.9, 0.1, 0.0, 0.0]
                } else {
                    vec![-1.0, 0.0, 1.0, 0.0]
                };
                (*key, v)
            })
            .collect();
        c.put(KeyKind::Chunk, 4, &rows).await.unwrap();
        let ask = ("zzzz", Scope::Code);
        let got = narrowed(&store, &now, ask, Some("big/"), Some(&c)).await;
        assert_eq!(
            got.first().map(String::as_str),
            Some("big/engine_hold.el"),
            "{got:?}"
        );
    });
}

/// A scope that names a part of the files goes before the limit, and the default scope does not answer "nothing" when
/// other files took all the places of the lists.
#[test]
fn a_scope_goes_before_every_limit() {
    saman::block_on_current(async {
        let mut files = many("noise", "el", Class::Code, 150, strong);
        files.push((
            "docs/pause.md",
            "# The pause\n\nIt grows with each try.\n",
            Class::Docs,
        ));
        let (_d, store, texts) = indexed_with(&files).await;
        let now = unchanged(texts);
        let got = narrowed(&store, &now, (QUESTION, Scope::Docs), None, None).await;
        assert_eq!(got, ["docs/pause.md"]);

        let mut files = many("docs", "md", Class::Docs, 150, |n| {
            format!("# Note {n}\n\nWait longer each time before trying again.\n")
        });
        files.push(("core/engine_hold.el", WEAK, Class::Code));
        let (_d, store, texts) = indexed_with(&files).await;
        let now = unchanged(texts);
        let got = narrowed(&store, &now, (QUESTION, Scope::Code), None, None).await;
        assert_eq!(got, ["core/engine_hold.el"]);
    });
}

/// A scope that the caller names answers as before `Auto` came: these files, in this order.
#[test]
fn an_explicit_scope_gives_the_same_bytes_as_before() {
    saman::block_on_current(async {
        let (_d, store, texts) = groups().await;
        let now = unchanged(texts);
        let code: Vec<String> = [4, 5, 6, 7, 8, 9, 10, 11, 0, 1]
            .map(|i| format!("core/c{i:02}.el"))
            .into();
        let docs: Vec<String> = (0..10).map(|i| format!("docs/d{i:02}.md")).collect();
        for (scope, want) in [
            (Scope::Code, &code),
            (Scope::Tests, &Vec::new()),
            (Scope::Docs, &docs),
            (Scope::All, &code),
        ] {
            let a = search(
                &store,
                &q("zulualpha", scope),
                hrafn::View::Base,
                None,
                &now,
            )
            .await
            .unwrap();
            let paths: Vec<&str> = a.hits.iter().map(|h| h.path.as_str()).collect();
            assert_eq!(paths, *want, "{scope:?}");
            assert!(a.hits.iter().all(|h| !h.docs), "{scope:?}");
        }
    });
}
