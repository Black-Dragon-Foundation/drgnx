//! The view-aware query (H16 overlay design §4): a query names the base or a worktree's view, and every route sees
//! only the rows of that view, before its `limit`; the lag is the view's.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::query::{Query, Scope, search};
use hrafn::{
    Class, CodeStore, DoorKind, FileRow, Lang, Listed, TreeId, VectorCache, View, lag, refresh,
};
use std::collections::HashMap;
use std::io;

/// The fingerprint every vector here is of.
const FP: &str = "7ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee5";
const DIMS: usize = 4;

/// The vector cache of [`FP`] under DIR, opened on the blocking class.
async fn cache(dir: &tempfile::TempDir) -> VectorCache {
    crate::open_writer_on(dir.path().join("vectors"), FP, "{}")
        .await
        .unwrap()
}

/// The base's files: path and text.
const BASE: &[(&str, &str)] = &[
    (
        "src/p.rs",
        "fn base_only_fn() {\n    zebra();\n}\n\nfn shared_fn() {\n    giraffe();\n}\n",
    ),
    ("src/q.rs", "fn other_fn() {\n    okapi();\n}\n"),
];

fn listed(path: &str, text: &str) -> Listed {
    Listed {
        path: path.into(),
        blob: format!("b-{}", text.len()),
        class: Class::Code,
        lang: Lang::Rust,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

/// A store with the base built from BASE, and two trees.
async fn store() -> (tempfile::TempDir, CodeStore, TreeId, TreeId) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    let l: Vec<Listed> = BASE.iter().map(|(p, t)| listed(p, t)).collect();
    let texts: HashMap<&str, &str> = BASE.iter().copied().collect();
    refresh(
        &s,
        &l,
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
    let t = s
        .tree_open("t", "/w/t", "/g/t", DoorKind::Cli)
        .await
        .unwrap();
    let t2 = s
        .tree_open("t2", "/w/t2", "/g/t2", DoorKind::Cli)
        .await
        .unwrap();
    (dir, s, t, t2)
}

/// TREE's version of PATH with TEXT, written the way the overlay writes it (tier 1's own chunker).
async fn put(s: &CodeStore, tree: TreeId, path: &str, text: &str) {
    let l = listed(path, text);
    let (p, t) = (path.to_string(), text.to_string());
    let (chunks, symbols) = crate::on_class(move |b| {
        hrafn::chunk::chunk_file(
            b,
            crate::set(b),
            &p,
            Lang::Rust,
            false,
            &t,
            hrafn::chunk::BUDGET,
        )
    })
    .await;
    let chunks: Vec<hrafn::ChunkIn> = chunks
        .into_iter()
        .map(|c| {
            let (_, key) = hrafn::chunk::embed_text_and_key(&c);
            hrafn::ChunkIn {
                start: c.start,
                end: c.end,
                line_start: c.line_start,
                line_end: c.line_end,
                symbol: c.symbol,
                key,
                embed: c.embed,
                embed_text: c.embed_text,
                symbols: c.fts.symbols,
                doc: c.fts.doc,
                body: c.fts.body,
            }
        })
        .collect();
    let symbols: Vec<hrafn::SymbolIn> = symbols
        .into_iter()
        .map(|y| hrafn::SymbolIn {
            name: y.name,
            kind: y.kind,
            start: y.start,
            end: y.end,
            chunk: y.chunk as usize,
            definer: y.definer,
            doc1: y.doc1,
            line_start: y.line_start,
            line_end: y.line_end,
            sig: y.sig,
        })
        .collect();
    let row = FileRow {
        path: path.into(),
        blob: Some(l.blob),
        class: "code".into(),
        lang: "rust".into(),
        generated: false,
        size: text.len() as u64,
        indexed_at: 1,
        parsed: true,
    };
    s.write_file(View::Tree(tree), row, chunks, symbols)
        .await
        .unwrap();
}

async fn tombstone(s: &CodeStore, tree: TreeId, path: &str) {
    s.write_file(View::Tree(tree), FileRow::tombstone(path), vec![], vec![])
        .await
        .unwrap();
}

fn q(text: &str) -> Query {
    Query {
        text: text.into(),
        scope: Scope::All,
        k: 10,
        path_weight: hrafn::query::PATH_WEIGHT,
        dir_weight: hrafn::query::DIR_WEIGHT,
    }
}

/// A reader that finds no file.
fn none() -> hrafn::NowText {
    hrafn::now_with(|_, _| None)
}

/// The (path, preview) of each hit of TEXT in VIEW.
async fn hits(s: &CodeStore, view: View, text: &str) -> Vec<(String, String)> {
    search(s, &q(text), view, None, &none())
        .await
        .unwrap()
        .hits
        .into_iter()
        .map(|h| (h.path, h.preview))
        .collect()
}

/// Whether a hit is in PATH with TEXT in its preview.
fn in_file(hits: &[(String, String)], path: &str, text: &str) -> bool {
    hits.iter()
        .any(|(p, preview)| p == path && preview.contains(text))
}

/// Pattern D. A query in T finds T's text of p, never the base's; the base view is as it was.
#[test]
fn overlay_shadows_base_path() {
    saman::block_on_current(async {
        let (_d, s, t, _t2) = store().await;
        put(&s, t, "src/p.rs", "fn tree_only_fn() {\n    yak();\n}\n").await;
        let tv = View::Tree(t);
        assert!(hits(&s, tv, "zebra").await.is_empty(), "the base's keyword");
        // `fn` alone matches every file's body: what matters is which file and which text
        assert!(
            !in_file(&hits(&s, tv, "base_only_fn").await, "src/p.rs", "zebra"),
            "the base's symbol"
        );
        assert!(hits(&s, tv, "giraffe").await.is_empty());
        let y = hits(&s, tv, "yak").await;
        assert_eq!(y.len(), 1, "{y:?}");
        assert!(y[0].1.contains("yak"));
        let n = hits(&s, tv, "tree_only_fn").await;
        assert!(n.first().is_some_and(|h| h.0 == "src/p.rs"), "{n:?}");
        assert_eq!(
            hits(&s, tv, "okapi").await.len(),
            1,
            "an unshadowed base file"
        );
        // the base view
        assert!(hits(&s, View::Base, "yak").await.is_empty());
        assert!(!in_file(
            &hits(&s, View::Base, "tree_only_fn").await,
            "src/p.rs",
            "yak"
        ));
        assert_eq!(hits(&s, View::Base, "zebra").await.len(), 1);
        assert_eq!(hits(&s, View::Base, "base_only_fn").await[0].0, "src/p.rs");
    })
}

/// The ranked file query's paths for TEXT in VIEW.
async fn ranked(s: &CodeStore, view: View, text: &str) -> Vec<String> {
    hrafn::rank::files(s, view, text, 10).await.unwrap()
}

/// Pattern D. p deleted in T (a tombstone): no hit, no path row and no ranked file in T; the base still has it.
#[test]
fn tombstone_hides_base_file() {
    saman::block_on_current(async {
        let (_d, s, t, _t2) = store().await;
        tombstone(&s, t, "src/p.rs").await;
        let tv = View::Tree(t);
        assert!(hits(&s, tv, "zebra").await.is_empty());
        assert!(!in_file(
            &hits(&s, tv, "base_only_fn").await,
            "src/p.rs",
            ""
        ));
        assert!(hits(&s, tv, "src/p.rs").await.is_empty(), "the path route");
        assert_eq!(hits(&s, tv, "src/q.rs").await.len(), 1);
        assert!(!hits(&s, View::Base, "src/p.rs").await.is_empty());
        assert_eq!(ranked(&s, tv, "rs").await, ["src/q.rs"]);
        assert_eq!(ranked(&s, View::Base, "rs").await, ["src/p.rs", "src/q.rs"]);
    })
}

/// Pattern D. A new untracked file is found in its tree, not in the base or in another tree.
#[test]
fn untracked_file_only_in_its_tree() {
    saman::block_on_current(async {
        let (_d, s, t, t2) = store().await;
        put(
            &s,
            t,
            "src/new.rs",
            "fn brand_new_fn() {\n    narwhal();\n}\n",
        )
        .await;
        assert_eq!(hits(&s, View::Tree(t), "narwhal").await.len(), 1);
        assert_eq!(hits(&s, View::Tree(t), "src/new.rs").await.len(), 1);
        for v in [View::Base, View::Tree(t2)] {
            assert!(hits(&s, v, "narwhal").await.is_empty(), "{v:?}");
            assert!(
                !in_file(&hits(&s, v, "brand_new_fn").await, "src/new.rs", ""),
                "{v:?}"
            );
            assert!(hits(&s, v, "src/new.rs").await.is_empty(), "{v:?}");
            assert!(
                !ranked(&s, v, "new")
                    .await
                    .contains(&"src/new.rs".to_string()),
                "{v:?}"
            );
        }
        assert_eq!(ranked(&s, View::Tree(t), "new").await, ["src/new.rs"]);
    })
}

/// Pattern D. The ranked file query: a basename that starts with the query first, then one that holds it, then a
/// path that holds it; shorter first among equals; at most N.
#[test]
fn ranks_basename_prefix_first() {
    let base: Vec<String> = [
        "lib/xmap.rs",
        "map/a.rs",
        "src/map.rs",
        "src/mapping/x.rs",
        "z/roadmap.rs",
    ]
    .iter()
    .map(|p| p.to_string())
    .collect();
    let d = hrafn::rank::Delta::default();
    assert_eq!(
        hrafn::rank::rank(&base, &d, "map", 10),
        [
            "src/map.rs",
            "lib/xmap.rs",
            "z/roadmap.rs",
            "map/a.rs",
            "src/mapping/x.rs"
        ]
    );
    assert_eq!(
        hrafn::rank::rank(&base, &d, "MAP", 2),
        ["src/map.rs", "lib/xmap.rs"]
    );
}

/// Pattern D. A vector whose key only the base's shadowed p uses gives no hit in T (the vector route takes the first
/// visible chunk of a key, and there is none); in the base, T's content gives no hit.
#[test]
fn vector_hit_resolves_to_a_visible_chunk() {
    saman::block_on_current(async {
        let (d, s, t, _t2) = store().await;
        let c = cache(&d).await;
        put(&s, t, "src/p.rs", "fn tree_only_fn() {\n    yak();\n}\n").await;
        let keys: Vec<([u8; 32], Vec<f32>)> = hrafn::missing(&s, &c, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|(kind, _, _)| *kind == hrafn::KeyKind::Chunk)
            .enumerate()
            .map(|(i, (_, k, _))| {
                let mut v = vec![0.0; DIMS];
                v[i % DIMS] = 1.0;
                (k, v)
            })
            .collect();
        c.put(hrafn::KeyKind::Chunk, DIMS as u32, &keys)
            .await
            .unwrap();
        for (_, v) in &keys {
            let base = search(
                &s,
                &q("unrelated words"),
                View::Base,
                Some((&c, v)),
                &none(),
            )
            .await
            .unwrap();
            let tree = search(
                &s,
                &q("unrelated words"),
                View::Tree(t),
                Some((&c, v)),
                &none(),
            )
            .await
            .unwrap();
            for h in &tree.hits {
                assert!(
                    !(h.path == "src/p.rs" && h.preview.contains("zebra")),
                    "a shadowed base chunk in T: {:?}",
                    tree.hits
                );
                assert!(!h.preview.contains("giraffe"), "{:?}", tree.hits);
            }
            assert!(!base.hits.iter().any(|h| h.preview.contains("yak")));
        }
    })
}

/// Pattern D. A hit in T is found again in T's file as it is now (the caller's reader of T's root), at T's lines.
#[test]
fn reanchor_reads_the_tree_root() {
    saman::block_on_current(async {
        let (_d, s, t, _t2) = store().await;
        let tree_text = "fn tree_only_fn() {\n    yak();\n}\n";
        put(&s, t, "src/p.rs", tree_text).await;
        let now_t = format!("// moved\n// down\n{tree_text}");
        let read_t = hrafn::now_with(move |_, p| (p == "src/p.rs").then(|| now_t.clone()));
        let a = search(&s, &q("tree_only_fn"), View::Tree(t), None, &read_t)
            .await
            .unwrap();
        assert!(!a.hits.is_empty(), "T's symbol found in T");
        let h = &a.hits[0];
        assert_eq!(h.path, "src/p.rs");
        assert!(h.reanchored, "{h:?}");
        assert_eq!(h.line_start, 3, "{h:?}");
    })
}

/// Pattern D. The lag is the view's: the base's does not count a tree's content; a tree's counts its own rows'
/// chunks and leaves out the base chunks it shadows, and says how many files differ.
#[test]
fn view_lag_counts_the_views_content() {
    saman::block_on_current(async {
        let (d, s, t, _t2) = store().await;
        let c = cache(&d).await;
        // every base chunk embedded
        let keys: Vec<([u8; 32], Vec<f32>)> = hrafn::missing(&s, &c, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|(kind, _, _)| *kind == hrafn::KeyKind::Chunk)
            .map(|(_, k, _)| (k, vec![1.0; DIMS]))
            .collect();
        c.put(hrafn::KeyKind::Chunk, DIMS as u32, &keys)
            .await
            .unwrap();
        let base_total = lag(&s, Some(&c), View::Base).await.unwrap().chunks_total;
        put(
            &s,
            t,
            "src/new.rs",
            "fn brand_new_fn() {\n    narwhal();\n}\n",
        )
        .await;
        tombstone(&s, t, "src/q.rs").await;
        let b = lag(&s, Some(&c), View::Base).await.unwrap();
        assert_eq!(
            (b.chunks_total, b.chunks_behind, b.files_behind),
            (base_total, 0, 0)
        );
        assert_eq!(b.differing_files, None);
        let l = lag(&s, Some(&c), View::Tree(t)).await.unwrap();
        assert_eq!(l.files_behind, 1, "{l:?}");
        assert!(l.chunks_behind >= 1, "{l:?}");
        assert_eq!(l.differing_files, Some(2));
        // q.rs's chunks are not in T's total
        assert!(l.chunks_total < base_total + l.chunks_behind, "{l:?}");
        // an answer that asked for no vectors says the same of the rows, and does not go over the chunks for it
        let rows = hrafn::rows_lag(&s, View::Tree(t)).await.unwrap();
        assert_eq!(
            (rows.differing_files, rows.dirty_files, &rows.built_from),
            (Some(2), l.dirty_files, &l.built_from)
        );
        let base = hrafn::rows_lag(&s, View::Base).await.unwrap();
        assert_eq!(base.differing_files, None);
        let word = q("tree_only_fn");
        let a = search(&s, &word, View::Base, None, &hrafn::now_with(|_, _| None))
            .await
            .unwrap();
        assert_eq!((a.model, a.lag.chunks_total), (None, 0));
    })
}

/// The plan of SQL, one line per step, with BINDS parameters bound (text, then the view's tree).
async fn plan_of(s: &CodeStore, sql: &'static str, binds: usize) -> String {
    s.handle()
        .read(move |c| {
            let mut st = c.prepare(&format!("explain query plan {sql}"))?;
            let n = st.parameter_count().max(binds);
            let vals: Vec<rusqlite::types::Value> = (0..n)
                .map(|i| {
                    if i + 1 == n {
                        rusqlite::types::Value::Integer(1)
                    } else {
                        rusqlite::types::Value::Text("x".into())
                    }
                })
                .collect();
            let rows = st
                .query_map(rusqlite::params_from_iter(vals), |r| r.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows.join("\n"))
        })
        .await
        .unwrap()
}

/// Pattern D (plan). Every route, in both views, the view's lag and the references read `chunk`, `symbol`, `ref` and
/// `file` by an index:
/// no line scans one of them (a virtual table's scan is the FTS index; a covering index scan reads no row), and
/// `file` is reached by its primary key `(tree, path)`.
#[test]
fn overlay_predicates_use_indexes() {
    saman::block_on_current(async {
        let (_d, s, t, _t2) = store().await;
        put(&s, t, "src/new.rs", "fn brand_new_fn() {}\n").await;
        let routes = [
            hrafn::query::PINNED_SQL,
            hrafn::query::NAME_EXACT_SQL,
            hrafn::query::NAME_PREFIX_SQL,
            hrafn::query::NAME_TRIGRAM_SQL,
            hrafn::query::PATH_ANY_SQL,
            hrafn::query::PATH_NAME_SQL,
            hrafn::query::VISIBLE_SQL,
            hrafn::query::KEY_CHUNKS_SQL,
            hrafn::query::META_SQL,
            hrafn::refs::REFS_SQL,
            hrafn::index::LAG_TOTAL_SQL,
            hrafn::index::LAG_KEYS_SQL,
            hrafn::index::LAG_TREE_SQL,
        ];
        for sql in routes {
            let plan = plan_of(&s, sql, 0).await;
            for line in plan.lines() {
                let line = line.trim();
                // a scan of a table (by its name or the routes' aliases) that no covering index serves
                let table = line
                    .strip_prefix("SCAN ")
                    .and_then(|r| r.split_whitespace().next());
                let scans = matches!(
                    table,
                    Some(
                        "chunk"
                            | "symbol"
                            | "file"
                            | "ref"
                            | "c"
                            | "s"
                            | "f"
                            | "o"
                            | "t"
                            | "b"
                            | "r"
                    )
                ) && !line.contains("COVERING INDEX");
                assert!(!scans, "{line}\n{plan}\n{sql}");
            }
            assert!(
                plan.contains("PRIMARY KEY (tree=") || plan.contains("file_parse (parse=?)"),
                "file by (tree, path):\n{plan}\n{sql}"
            );
        }
        let plan = plan_of(&s, hrafn::refs::REFS_SQL, 0).await;
        assert!(
            plan.contains("ref_name (name=?)"),
            "references by name:\n{plan}"
        );
        // a name's usages rank the rows on the index alone, the view's pairs filtered by its graph (no `file` join)
        let plan = plan_of(&s, hrafn::refs::COUNTS_SQL, 0).await;
        assert!(
            plan.contains("COVERING INDEX ref_name (name=?)"),
            "usages' counts by name:\n{plan}"
        );
        // the keyword ranking reads the FTS index only; the view is applied to its candidates by VISIBLE_SQL
        let plan = plan_of(&s, hrafn::query::KEYWORD_RANK_SQL, 0).await;
        assert!(
            plan.lines()
                .filter(|l| l.contains("SCAN ") || l.contains("SEARCH "))
                .all(|l| l.contains("chunk_fts VIRTUAL TABLE")),
            "{plan}"
        );
        // each question reads which files wait for their parse: from the few rows that do, never from every row of the tree
        for sql in [hrafn::snapshot::OWED_PATHS_SQL, hrafn::live::OWED_SQL] {
            let plan = plan_of(&s, sql, 0).await;
            assert!(plan.contains("INDEX file_owed (tree="), "{plan}\n{sql}");
            assert!(!plan.contains("SCAN "), "{plan}\n{sql}");
        }
    })
}
