//! The reference graph and its PageRank (`hrafn::graph`): files ranked by how the code refers to itself.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::graph::{RankAsk, cache_bytes, cache_entries, file_ranks, weight};
use hrafn::map::{MapAsk, repo_map, usages};
use hrafn::query::Scope;
use hrafn::{ChunkIn, CodeStore, FileRow, RefIn, SymbolIn, View};
use std::collections::{BTreeSet, HashMap};

fn row(path: &str, class: &str) -> FileRow {
    FileRow {
        path: path.into(),
        blob: Some(format!("b-{path}")),
        class: class.into(),
        lang: "rust".into(),
        generated: false,
        size: 1,
        indexed_at: 1,
        parsed: true,
    }
}

fn chunk() -> ChunkIn {
    ChunkIn {
        start: 0,
        end: 1,
        line_start: 1,
        line_end: 1,
        symbol: None,
        key: [0; 32],
        embed: false,
        embed_text: String::new(),
        symbols: String::new(),
        doc: String::new(),
        body: String::new(),
    }
}

fn sym(name: &str) -> SymbolIn {
    SymbolIn {
        name: name.into(),
        kind: "function".into(),
        start: 0,
        end: 1,
        chunk: 0,
        definer: "fn".into(),
        doc1: None,
        line_start: 1,
        line_end: 1,
        sig: format!("fn {name}()"),
    }
}

fn r(name: &str, n: u32) -> RefIn {
    RefIn {
        name: name.into(),
        n,
        lines: vec![1],
    }
}

/// PATH (CLASS) defining DEFS and referencing REFS, in the base.
async fn put(s: &CodeStore, path: &str, class: &str, defs: &[&str], refs: &[(&str, u32)]) {
    s.write_file_with_refs(
        View::Base,
        row(path, class),
        vec![chunk()],
        defs.iter().map(|d| sym(d)).collect(),
        refs.iter().map(|(n, k)| r(n, *k)).collect(),
    )
    .await
    .unwrap();
}

/// a → b (alpha ×4: 2), a → c (beta: 1), b → c (beta: 1), c → b (alpha ×9: 3); d defines delta and refers to
/// nothing (dangling); b's own use of alpha is dropped.
async fn four() -> (tempfile::TempDir, CodeStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    put(&s, "a.rs", "code", &[], &[("alpha", 4), ("beta", 1)]).await;
    put(&s, "b.rs", "code", &["alpha"], &[("beta", 1), ("alpha", 4)]).await;
    put(&s, "c.rs", "code", &["beta"], &[("alpha", 9)]).await;
    put(&s, "d.rs", "code", &["delta"], &[]).await;
    (dir, s)
}

fn get(ranks: &[(String, f64)], path: &str) -> f64 {
    ranks.iter().find(|(p, _)| p == path).map_or(-1.0, |r| r.1)
}

/// The values come from an independent power iteration run to 1e-15 (the plan's ledger has the script).
#[test]
fn pagerank_of_four_files_matches_hand_values() {
    saman::block_on_current(async {
        let (_d, s) = four().await;
        let (ranks, _) = file_ranks(&s, View::Base, &RankAsk::default())
            .await
            .unwrap();
        for (p, want) in [
            ("a.rs", 0.047619048),
            ("b.rs", 0.456027456),
            ("c.rs", 0.448734449),
            ("d.rs", 0.047619048),
        ] {
            assert!((get(&ranks, p) - want).abs() < 1e-6, "{p}: {ranks:?}");
        }
        assert_eq!(ranks[0].0, "b.rs", "best first");
    })
}

#[test]
fn focus_moves_rank_to_its_neighbours() {
    saman::block_on_current(async {
        let (_d, s) = four().await;
        let ask = RankAsk {
            focus: vec!["a.rs".into()],
            ..RankAsk::default()
        };
        let (ranks, _) = file_ranks(&s, View::Base, &ask).await.unwrap();
        for (p, want) in [
            ("a.rs", 0.15),
            ("b.rs", 0.436486486),
            ("c.rs", 0.413513514),
            ("d.rs", 0.0),
        ] {
            assert!((get(&ranks, p) - want).abs() < 1e-6, "{p}: {ranks:?}");
        }
    })
}

#[test]
fn weights_follow_the_name() {
    let eq = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(eq(weight("alpha", 4, 1, false), 2.0));
    assert!(eq(weight("alpha", 4, 1, true), 20.0), "named");
    for long in ["long_snake_name", "kebab-case-name", "camelCaseName"] {
        assert!(eq(weight(long, 1, 1, false), 10.0), "{long}");
    }
    assert!(
        eq(weight("ab_cdef", 1, 1, false), 1.0),
        "7 characters is not long"
    );
    assert!(eq(weight("_priv", 1, 1, false), 0.1), "private");
    assert!(
        eq(weight("alpha", 1, 6, false), 0.1),
        "defined in more than 5 files"
    );
    assert!(eq(weight("alpha", 1, 5, false), 1.0));
}

/// Scope code leaves tests and docs out of the walk and the answer.
#[test]
fn code_scope_leaves_tests_out() {
    saman::block_on_current(async {
        let (_d, s) = four().await;
        put(&s, "tests/t.rs", "test", &[], &[("beta", 100)]).await;
        let (all, _) = file_ranks(&s, View::Base, &RankAsk::default())
            .await
            .unwrap();
        assert!(get(&all, "tests/t.rs") > 0.0);
        let code = RankAsk {
            code_only: true,
            ..RankAsk::default()
        };
        let (ranks, _) = file_ranks(&s, View::Base, &code).await.unwrap();
        assert_eq!(get(&ranks, "tests/t.rs"), -1.0);
        assert!(
            (get(&ranks, "b.rs") - 0.456027456).abs() < 1e-6,
            "{ranks:?}"
        );
    })
}

/// The graph is built once per store state: reused until a write, built again after one.
#[test]
fn the_graph_is_cached_until_the_store_changes() {
    saman::block_on_current(async {
        let (_d, s) = four().await;
        let ask = RankAsk::default();
        assert!(file_ranks(&s, View::Base, &ask).await.unwrap().1, "built");
        assert!(!file_ranks(&s, View::Base, &ask).await.unwrap().1, "reused");
        put(&s, "e.rs", "code", &[], &[("delta", 1)]).await;
        let (ranks, built) = file_ranks(&s, View::Base, &ask).await.unwrap();
        assert!(built, "built again after a write");
        assert!(get(&ranks, "d.rs") > 0.047619048 + 1e-3, "{ranks:?}");
    })
}

/// Every change of the store frees its graphs, with no new question.
#[test]
fn a_commit_frees_the_graph() {
    saman::block_on_current(async {
        let (_d, s) = four().await;
        file_ranks(&s, View::Base, &RankAsk::default())
            .await
            .unwrap();
        assert!(cache_bytes(&s) > 0);
        put(&s, "e.rs", "code", &[], &[("delta", 1)]).await;
        assert_eq!(cache_bytes(&s), 0);
    })
}

/// 60 files that define and use one name: the graph holds 60 references and 60 definitions, not an edge for each pair.
#[test]
fn a_name_in_sixty_files_costs_sixty_entries() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        for i in 0..60 {
            put(
                &s,
                &format!("f{i:02}.rs"),
                "code",
                &["shared"],
                &[("shared", 1)],
            )
            .await;
        }
        file_ranks(&s, View::Base, &RankAsk::default())
            .await
            .unwrap();
        assert_eq!(cache_entries(&s), (60, 60));
    })
}

/// A file as the reference graph reads it. Its definitions are on line 1, and so are its references.
struct Model {
    path: String,
    class: &'static str,
    defs: Vec<&'static str>,
    refs: Vec<(&'static str, u32)>,
}

/// xorshift: the same stores on every run.
struct Seed(u64);

impl Seed {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// The names of the stores, and in how many files each is defined at most.
const NAMES: [(&str, usize); 7] = [
    ("nobody", 0),
    ("one", 1),
    ("five", 5),
    ("six", 6),
    ("sixty", 60),
    ("long_snake_name", 2),
    ("_private", 3),
];

/// The files of the store of SEED; every 20th has more than 60 of them.
fn model(seed: usize, rng: &mut Seed) -> Vec<Model> {
    let n = if seed.is_multiple_of(20) {
        64
    } else {
        7 + rng.below(8)
    };
    let mut files: Vec<Model> = (0..n)
        .map(|i| {
            let class = match rng.below(8) {
                0 => "test",
                1 => "docs",
                _ => "code",
            };
            Model {
                path: format!("f{i:02}.rs"),
                class,
                defs: Vec::new(),
                refs: Vec::new(),
            }
        })
        .collect();
    for (name, definers) in NAMES {
        let mut left: Vec<usize> = (0..n).collect();
        for _ in 0..definers.min(n) {
            let i = left.swap_remove(rng.below(left.len()));
            files[i].defs.push(name);
        }
    }
    for f in &mut files {
        for (name, _) in NAMES {
            // its own names too: a file often uses what it defines
            let often = if f.defs.contains(&name) { 2 } else { 4 };
            if rng.below(often) == 0 {
                f.refs.push((name, 1 + rng.below(9) as u32));
            }
        }
    }
    files
}

async fn store_of(files: &[Model]) -> (tempfile::TempDir, CodeStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    for f in files {
        put(&s, &f.path, f.class, &f.defs, &f.refs).await;
    }
    (dir, s)
}

/// The graph as it was before: an edge from a file to each other file that defines a name it references.
struct Pairs<'a> {
    files: &'a [Model],
    /// `(to, name, weight)` of each file's out-edges.
    out: Vec<Vec<(usize, &'static str, f64)>>,
}

impl<'a> Pairs<'a> {
    fn of(files: &'a [Model]) -> Pairs<'a> {
        let out = files
            .iter()
            .enumerate()
            .map(|(u, f)| {
                let mut edges = Vec::new();
                for &(name, n) in &f.refs {
                    let defs: Vec<usize> = (0..files.len())
                        .filter(|&v| files[v].defs.contains(&name))
                        .collect();
                    let w = weight(name, n, defs.len(), false) as f32 as f64;
                    edges.extend(defs.iter().filter(|&&v| v != u).map(|&v| (v, name, w)));
                }
                edges
            })
            .collect();
        Pairs { files, out }
    }

    fn active(&self, code_only: bool) -> Vec<bool> {
        self.files
            .iter()
            .map(|f| !code_only || f.class == "code")
            .collect()
    }

    fn w(name: &str, w: f64, named: &[String]) -> f64 {
        if named.iter().any(|n| n == name) {
            w * 10.0
        } else {
            w
        }
    }

    /// The out-edges of U to active files, with their weights and the sum of them.
    fn edges(
        &self,
        u: usize,
        active: &[bool],
        named: &[String],
    ) -> (Vec<(usize, &'static str, f64)>, f64) {
        let edges: Vec<_> = self.out[u]
            .iter()
            .filter(|e| active[e.0])
            .map(|&(v, name, w)| (v, name, Self::w(name, w, named)))
            .collect();
        let total = edges.iter().map(|e| e.2).sum();
        (edges, total)
    }

    fn pagerank(&self, code_only: bool, focus: &[String], named: &[String]) -> Vec<f64> {
        use hrafn::graph::{DAMPING, ITERATIONS, TOLERANCE};
        let active = self.active(code_only);
        let n = self.files.len();
        let chosen: Vec<usize> = (0..n)
            .filter(|&i| active[i] && focus.contains(&self.files[i].path))
            .collect();
        let live = active.iter().filter(|a| **a).count().max(1) as f64;
        let p: Vec<f64> = (0..n)
            .map(|i| match (active[i], chosen.is_empty()) {
                (true, true) => 1.0 / live,
                (true, false) if chosen.contains(&i) => 1.0 / chosen.len() as f64,
                _ => 0.0,
            })
            .collect();
        let mut r: Vec<f64> = active
            .iter()
            .map(|&a| if a { 1.0 / live } else { 0.0 })
            .collect();
        for _ in 0..ITERATIONS {
            let mut next = vec![0.0; n];
            let mut dangling = 0.0;
            for u in (0..n).filter(|&u| active[u]) {
                let (edges, total) = self.edges(u, &active, named);
                if total == 0.0 {
                    dangling += r[u];
                    continue;
                }
                for (v, _, w) in edges {
                    next[v] += DAMPING * r[u] / total * w;
                }
            }
            let base = DAMPING * dangling + (1.0 - DAMPING);
            for v in 0..n {
                next[v] += base * p[v];
            }
            let err: f64 = next.iter().zip(&r).map(|(a, b)| (a - b).abs()).sum();
            r = next;
            if err < TOLERANCE {
                break;
            }
        }
        r
    }

    fn definitions(
        &self,
        rank: &[f64],
        code_only: bool,
        named: &[String],
    ) -> HashMap<(usize, &'static str), f64> {
        let active = self.active(code_only);
        let mut out = HashMap::new();
        for u in (0..self.files.len()).filter(|&u| active[u] && rank[u] != 0.0) {
            let (edges, total) = self.edges(u, &active, named);
            for (v, name, w) in edges {
                *out.entry((v, name)).or_insert(0.0) += rank[u] * w / total;
            }
        }
        out
    }

    /// The files of a map that shows every definition: each with its rank and the names of it that the map shows.
    fn map(&self, ask: &MapAsk) -> Vec<(String, f64, BTreeSet<String>)> {
        let code_only = !ask.all;
        let rank = self.pagerank(code_only, &ask.focus, &ask.names);
        let mut defs: Vec<((usize, &str), f64)> = self
            .definitions(&rank, code_only, &ask.names)
            .into_iter()
            .filter(|((f, _), _)| !ask.focus.contains(&self.files[*f].path))
            .map(|((f, name), r)| {
                let boost = if ask.names.iter().any(|n| n == name) {
                    10.0
                } else {
                    1.0
                };
                ((f, name), r * boost)
            })
            .collect();
        defs.sort_by(|a, b| {
            steps(b.1).cmp(&steps(a.1)).then_with(|| {
                (&self.files[a.0.0].path, a.0.1).cmp(&(&self.files[b.0.0].path, b.0.1))
            })
        });
        let mut out: Vec<(String, f64, BTreeSet<String>)> = Vec::new();
        for ((f, name), _) in defs {
            let path = &self.files[f].path;
            match out.iter_mut().find(|o| &o.0 == path) {
                Some(o) => {
                    o.2.insert(name.into());
                }
                None => out.push((path.clone(), rank[f], BTreeSet::from([name.into()]))),
            }
        }
        out
    }

    /// The text of the files of a map, without its last line.
    fn text(&self, map: &[(String, f64, BTreeSet<String>)]) -> String {
        let mut text = String::new();
        for (path, _, names) in map {
            let f = self.files.iter().find(|f| &f.path == path).unwrap();
            text += &format!("{path}:\n");
            let mut last = None;
            for (i, d) in f.defs.iter().enumerate() {
                if !names.contains(*d) {
                    continue;
                }
                if last.is_some_and(|j| i > j + 1) {
                    text += "⋮\n";
                }
                last = Some(i);
                text += &format!("   1│ fn {d}()\n");
            }
        }
        text
    }
}

/// A rank as a whole number of 1e-12 steps: what two ranks are compared by.
fn steps(rank: f64) -> i64 {
    (rank * 1e12).round() as i64
}

/// What one store is asked: some focus files and named names, or none.
fn ask(files: &[Model], rng: &mut Seed) -> MapAsk {
    let mut focus = Vec::new();
    let mut names = Vec::new();
    for _ in 0..rng.below(3) {
        focus.push(files[rng.below(files.len())].path.clone());
    }
    for _ in 0..rng.below(3) {
        names.push(NAMES[rng.below(NAMES.len())].0.to_string());
    }
    MapAsk {
        budget: 1_000_000,
        focus,
        names,
        all: rng.below(2) == 0,
    }
}

const STORES: usize = 200;

/// The ranks of the files and of the definitions equal those of the graph with an edge for each pair of files.
#[test]
fn ranks_equal_the_pair_graph() {
    saman::block_on_current(async {
        let mut rng = Seed(0x9e37_79b9_7f4a_7c15);
        for seed in 0..STORES {
            let files = model(seed, &mut rng);
            let (_d, s) = store_of(&files).await;
            let reference = Pairs::of(&files);
            let ask = ask(&files, &mut rng);
            let code_only = !ask.all;
            let asked = RankAsk {
                focus: ask.focus.clone(),
                names: ask.names.clone(),
                code_only,
            };
            let (got, _) = file_ranks(&s, View::Base, &asked).await.unwrap();
            let rank = reference.pagerank(code_only, &ask.focus, &ask.names);
            let mut want: Vec<(&str, f64)> = files
                .iter()
                .zip(&rank)
                .filter(|(f, _)| !code_only || f.class == "code")
                .map(|(f, r)| (f.path.as_str(), *r))
                .collect();
            want.sort_by(|a, b| steps(b.1).cmp(&steps(a.1)).then_with(|| a.0.cmp(b.0)));
            assert_eq!(
                got.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(),
                want.iter().map(|w| w.0).collect::<Vec<_>>(),
                "store {seed}: {asked:?}"
            );
            for (g, w) in got.iter().zip(&want) {
                assert!((g.1 - w.1).abs() <= 1e-12, "store {seed}: {g:?} {w:?}");
            }
            let map = repo_map(&s, View::Base, &ask).await.unwrap();
            let want = reference.map(&ask);
            assert_eq!(
                map.files
                    .iter()
                    .map(|f| f.path.as_str())
                    .collect::<Vec<_>>(),
                want.iter().map(|w| w.0.as_str()).collect::<Vec<_>>(),
                "store {seed}: {ask:?}"
            );
            for (g, w) in map.files.iter().zip(&want) {
                assert!((g.rank - w.1).abs() <= 1e-12, "store {seed}: {}", g.path);
            }
        }
    })
}

/// A map and the usages of each name give the same text as with the graph of pairs.
#[test]
fn usages_and_map_give_the_same_text() {
    saman::block_on_current(async {
        let mut rng = Seed(0x2545_f491_4f6c_dd1d);
        for seed in 0..STORES / 4 {
            let files = model(seed, &mut rng);
            let (_d, s) = store_of(&files).await;
            let reference = Pairs::of(&files);
            let ask = ask(&files, &mut rng);
            let map = repo_map(&s, View::Base, &ask).await.unwrap();
            let body = reference.text(&reference.map(&ask));
            let shown = &map.text[..map.text.rfind("map: ").unwrap()];
            assert_eq!(shown, body, "store {seed}: {ask:?}");
            let rank = reference.pagerank(false, &[], &[]);
            for (name, _) in NAMES {
                let got = usages(&s, View::Base, name, Scope::All, files.len())
                    .await
                    .unwrap();
                let mut want: Vec<(bool, f64, &str, u32)> = files
                    .iter()
                    .zip(&rank)
                    .filter_map(|(f, r)| {
                        let mut n = f.refs.iter().find(|x| x.0 == name)?.1;
                        // the one line of its references is inside its own definition
                        if f.defs.contains(&name) {
                            n -= 1;
                        }
                        (n > 0).then(|| {
                            let rank = r * (1.0 + f64::from(n)).ln();
                            (f.class == "test", rank, f.path.as_str(), n)
                        })
                    })
                    .collect();
                want.sort_by(|a, b| {
                    a.0.cmp(&b.0)
                        .then_with(|| steps(b.1).cmp(&steps(a.1)))
                        .then_with(|| a.2.cmp(b.2))
                });
                assert_eq!(
                    got.usages
                        .iter()
                        .map(|u| (u.path.as_str(), u.n))
                        .collect::<Vec<_>>(),
                    want.iter().map(|w| (w.2, w.3)).collect::<Vec<_>>(),
                    "store {seed}: {name}"
                );
                for (g, w) in got.usages.iter().zip(&want) {
                    assert!((g.rank - w.1).abs() <= 1e-12, "store {seed}: {name} {g:?}");
                }
            }
        }
    })
}
