//! Tier 1 (the incremental index: chunks, FTS and symbols for the files whose blob changed) and the store side of
//! tier 2 (`missing`, the cache's `put`, `hold`, `lag`); in `fresh`, when tier 1 runs.
//!
//! test-pattern: the store tests and the git ones are pure (D): no clock and no timing; the store thread answers in
//! order and `git` runs to its exit. `fresh::git_event_waits_for_index_lock` is every-order (A) over the settle core.

use hrafn::{
    Class, CodeStore, KeyKind, Lang, Listed, Refresh, VectorCache, hold, lag, missing,
    missing_with, path_key, path_text, refresh,
};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The fingerprint every vector here is of.
const FP: &str = "5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed";
const DIMS: usize = 4;

fn el(path: &str, blob: &str) -> Listed {
    Listed {
        path: path.into(),
        blob: blob.into(),
        class: Class::Code,
        lang: Lang::parse("elisp"),
        generated: false,
        embed: true,
        size: 1,
        digest: None,
        parsed: true,
    }
}

/// The files' bytes by path, and how often each was read.
struct Tree {
    files: Mutex<HashMap<String, String>>,
    reads: AtomicU32,
}

impl Tree {
    fn new(files: &[(&str, &str)]) -> Arc<Tree> {
        Arc::new(Tree {
            files: Mutex::new(
                files
                    .iter()
                    .map(|(p, t)| (p.to_string(), t.to_string()))
                    .collect(),
            ),
            reads: AtomicU32::new(0),
        })
    }

    fn set(&self, path: &str, text: &str) {
        saman::lock(&self.files).insert(path.into(), text.into());
    }

    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        saman::lock(&self.files)
            .get(path)
            .map(|t| t.clone().into_bytes())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn reads(&self) -> u32 {
        self.reads.swap(0, Ordering::SeqCst)
    }
}

/// A repo store and the vector cache of [`FP`] beside it: `<dir>/code/a.db` and `<dir>/vectors/`.
struct Fx {
    dir: tempfile::TempDir,
    s: CodeStore,
    c: VectorCache,
}

impl std::ops::Deref for Fx {
    type Target = CodeStore;
    fn deref(&self) -> &CodeStore {
        &self.s
    }
}

async fn store() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    eitri::fs::create_dir_all_async(dir.path().join("code"))
        .await
        .unwrap();
    let s = crate::open_store_on(&dir.path().join("code/a.db"))
        .await
        .unwrap();
    let c = crate::open_writer_on(&dir.path().join("vectors"), FP, "{}")
        .await
        .unwrap();
    Fx { dir, s, c }
}

impl Fx {
    /// Another repo store over the same cache.
    async fn other(&self, id: &str) -> CodeStore {
        crate::open_store_on(self.dir.path().join(format!("code/{id}.db")))
            .await
            .unwrap()
    }
}

async fn run(s: &Fx, tree: &Arc<Tree>, listed: &[Listed]) -> Refresh {
    run_in(&s.s, &s.c, tree, listed).await
}

async fn run_in(s: &CodeStore, c: &VectorCache, tree: &Arc<Tree>, listed: &[Listed]) -> Refresh {
    let tree = Arc::clone(tree);
    let read = hrafn::read_with(move |_, p| tree.read(p));
    refresh(s, listed, &read, &[c]).await.unwrap()
}

type Missing = Vec<(KeyKind, [u8; 32], String)>;

/// A unit vector per key of KIND, made from the key's first bytes: the store does not care what it holds.
fn vectors(keys: &Missing, kind: KeyKind) -> Vec<([u8; 32], Vec<f32>)> {
    keys.iter()
        .filter(|(k, _, _)| *k == kind)
        .map(|(_, k, _)| {
            let v: Vec<f32> = k[..DIMS].iter().map(|b| f32::from(*b) + 1.0).collect();
            let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            (*k, v.into_iter().map(|x| x / n).collect())
        })
        .collect()
}

/// Embeds everything tier 2 would: what `missing` gives goes back through the cache's `put`, each kind on its own.
/// How many chunk keys it embedded.
async fn embed_all(s: &Fx) -> usize {
    embed_all_in(&s.s, &s.c).await
}

async fn embed_all_in(s: &CodeStore, c: &VectorCache) -> usize {
    let keys = missing(s, c, 1000).await.unwrap();
    for kind in [KeyKind::Chunk, KeyKind::Path] {
        let rows = vectors(&keys, kind);
        if !rows.is_empty() {
            c.put(kind, DIMS as u32, &rows).await.unwrap();
        }
    }
    keys.iter().filter(|(k, _, _)| *k == KeyKind::Chunk).count()
}

/// The chunk keys tier 2 is offered (the path keys left out).
async fn chunk_keys(s: &Fx) -> Missing {
    chunk_keys_in(&s.s, &s.c).await
}

async fn chunk_keys_in(s: &CodeStore, c: &VectorCache) -> Missing {
    missing(s, c, 1000)
        .await
        .unwrap()
        .into_iter()
        .filter(|(k, _, _)| *k == KeyKind::Chunk)
        .collect()
}

/// The files and directories whose path keys tier 2 is offered: the first line of each path text.
fn offered_paths(keys: &Missing) -> Vec<String> {
    keys.iter()
        .filter(|(k, _, _)| *k == KeyKind::Path)
        .map(|(_, _, t)| t.lines().next().unwrap_or_default().to_string())
        .collect()
}

/// A row whose length is not the fingerprint's dims is an error, and nothing of the batch is written.
#[test]
fn wrong_dims_are_refused_on_write() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("a.el", "(defun a () 1)\n"), ("b.el", "(defun b () 2)\n")]);
        run(&s, &tree, &[el("a.el", "a1"), el("b.el", "b1")]).await;
        let keys = chunk_keys(&s).await;
        assert!(keys.len() >= 2);
        let mut rows = vectors(&keys, KeyKind::Chunk);
        rows[1].1.push(0.5); // one row of 5 in a batch of 4
        let err =
            s.c.put(KeyKind::Chunk, DIMS as u32, &rows)
                .await
                .unwrap_err();
        assert!(
            err.to_string().contains("5 dims") && err.to_string().contains("4"),
            "{err}"
        );
        assert_eq!(
            chunk_keys(&s).await.len(),
            keys.len(),
            "nothing of the batch was written"
        );
        s.c.put(KeyKind::Chunk, DIMS as u32, &vectors(&keys, KeyKind::Chunk))
            .await
            .unwrap();
        assert!(chunk_keys(&s).await.is_empty());
    })
}

/// Pattern D (Task 12). Two repos with one identical file share its vectors through the cache: once the first has
/// embedded it, the second's tier 2 is offered no chunk of it, only its own file's chunks and its paths.
#[test]
fn two_repos_share_one_vector() {
    saman::block_on_current(async {
        let s = store().await;
        let shared =
            ";;; util.el --- shared helpers\n\n(defun util-clamp (x)\n  \"Clamp X.\"\n  x)\n";
        let tree = Tree::new(&[
            ("lisp/util.el", shared),
            ("a.el", A),
            ("util.el", shared),
            ("b.el", B),
        ]);
        run(&s, &tree, &[el("lisp/util.el", "u"), el("a.el", "a1")]).await;
        assert!(embed_all(&s).await >= 2);
        let b = s.other("b").await;
        let r = run_in(&b, &s.c, &tree, &[el("util.el", "u"), el("b.el", "b1")]).await;
        let b_only = keys_of(&b, "b.el").await;
        assert_eq!(
            r.keys_missing as usize,
            b_only.len(),
            "only b.el's chunks lack vectors: {r:?}"
        );
        let offered: Vec<[u8; 32]> = chunk_keys_in(&b, &s.c)
            .await
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        let want: Vec<[u8; 32]> = b_only.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            offered, want,
            "nothing of the shared file is embedded again"
        );
        let mut paths = offered_paths(&missing_with(&b, &s.c, 1000, false).await.unwrap());
        paths.sort();
        assert_eq!(paths, ["b.el", "util.el"], "the second repo's own paths");
        assert_eq!(embed_all_in(&b, &s.c).await, b_only.len());
        assert_eq!(
            lag(&b, Some(&s.c), hrafn::View::Base)
                .await
                .unwrap()
                .chunks_behind,
            0
        );
    })
}

/// Pattern D (Task 12). A branch switch that changes one file and adds another embeds exactly their chunks: every
/// other key is in the cache already.
#[test]
fn branch_switch_embeds_only_the_diff() {
    saman::block_on_current(async {
        let s = store().await;
        let c_text = ";;; c.el\n(defun c-one () \"C.\" 3)\n";
        let tree = Tree::new(&[("a.el", A), ("b.el", B), ("c.el", c_text)]);
        run(
            &s,
            &tree,
            &[el("a.el", "a1"), el("b.el", "b1"), el("c.el", "c1")],
        )
        .await;
        embed_all(&s).await;
        assert!(missing(&s, &s.c, 1000).await.unwrap().is_empty());
        tree.set("b.el", ";;; b.el\n(defvar b-var 2 \"Another var.\")\n");
        tree.set("d.el", ";;; d.el\n(defun d-new () \"New.\" 4)\n");
        let r = run(
            &s,
            &tree,
            &[
                el("a.el", "a1"),
                el("b.el", "b2"),
                el("c.el", "c1"),
                el("d.el", "d1"),
            ],
        )
        .await;
        let mut want: Vec<[u8; 32]> = keys_of(&s, "b.el")
            .await
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        want.extend(keys_of(&s, "d.el").await.into_iter().map(|(k, _)| k));
        want.sort();
        let mut offered: Vec<[u8; 32]> = chunk_keys(&s)
            .await
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        offered.sort();
        assert_eq!(offered, want);
        assert_eq!(r.keys_missing as usize, want.len());
        assert_eq!(
            offered_paths(&missing_with(&s, &s.c, 1000, false).await.unwrap()),
            ["d.el"],
            "the one new path"
        );
    })
}

/// Pattern D (no migrations before the launch). A store of another schema version (here an old one, with its vectors
/// in its own `vec` table) is not migrated: it is made anew at the schema's version, and the next pass rebuilds it
/// from the tree, every key embedded again into the cache.
#[test]
fn a_store_of_another_schema_is_rebuilt() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("old.db");
        {
            let c = urdr::open_fixture(&file).unwrap();
            c.execute_batch(
                "create table meta(key text primary key, value text not null);
                 insert into meta(key, value) values ('schema', '7');
                 create table vec(model text, kind integer, dims integer, key blob, bits integer, vec blob,
                   scale real, last_used integer);
                 insert into vec values ('m', 0, 4, x'00', 8, x'00', 1.0, 1);",
            )
            .unwrap();
        }
        let s = crate::open_store_on(&file).await.unwrap();
        let (tables, schema): (i64, Option<String>) = s
            .handle()
            .read(|c| {
                Ok((
                    c.query_row(
                        "select count(*) from sqlite_master where name = 'vec'",
                        [],
                        |r| r.get(0),
                    )?,
                    urdr::meta(c, "schema")?,
                ))
            })
            .await
            .unwrap();
        // made anew: the schema's version, and nothing of the old file
        let latest = hrafn::schema::SCHEMA_VERSION.to_string();
        assert_eq!((tables, schema), (0, Some(latest)));
        let cache = crate::open_writer_on(&dir.path().join("vectors"), FP, "{}")
            .await
            .unwrap();
        let tree = Tree::new(&[("a.el", A), ("b.el", B)]);
        let r = run_in(&s, &cache, &tree, &[el("a.el", "a1"), el("b.el", "b1")]).await;
        assert_eq!(r.keys_missing, r.chunks_written, "every chunk embeds again");
        assert_eq!(embed_all_in(&s, &cache).await as u32, r.chunks_written);
    })
}

/// Pattern D. Catches: a first pass over many files left a log of 34.6 GB beside a store of 0.6 GB. The log has a limit, and
/// the pass waits for its cut, also while questions read all the time.
#[test]
fn a_first_pass_keeps_the_log_of_the_store_small_while_questions_read() {
    const MIB: u64 = 1 << 20;
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("code.db");
        let s = Arc::new(crate::open_store_on(&file).await.unwrap());
        s.observe_pressure(urdr::pressure::Event::JudgeBy(urdr::pressure::Limits {
            wal_warn: 2 * MIB,
            wal_clear: MIB,
            wal_hard: 4 * MIB,
            ..urdr::pressure::Limits::DEFAULT
        }))
        .await
        .unwrap();
        let text = |f: usize| -> String {
            (0..120)
                .map(|n| {
                    format!(
                        "word{} of file{f} line{}\n",
                        (f * 31 + n * 7) % 977,
                        f * 1000 + n
                    )
                })
                .collect()
        };
        let files: Vec<Listed> = (0..1200)
            .map(|f| Listed {
                lang: Lang::TEXT,
                size: text(f).len() as u64,
                ..el(&format!("d{}/f{f}.txt", f % 40), &format!("b{f}"))
            })
            .collect();
        // the log's size is looked at with each file that the pass reads
        let (largest, wal) = (Arc::new(AtomicU64::new(0)), dir.path().join("code.db-wal"));
        let seen = largest.clone();
        let read = hrafn::read_with(move |b, p| {
            let size = eitri::fs::metadata(b, &wal).map_or(0, |m| m.len());
            seen.fetch_max(size, Ordering::SeqCst);
            let f = p.rsplit('f').next().and_then(|n| n.strip_suffix(".txt"));
            Ok(text(f.unwrap().parse().unwrap()).into_bytes())
        });
        // always a question on some state of the store: the log cannot begin again by itself
        let stop = Arc::new(AtomicBool::new(false));
        let questions: Vec<_> = (0..3)
            .map(|_| {
                let (s, stop) = (s.clone(), stop.clone());
                saman::spawn("hrafn-test-ask", async move {
                    while !stop.load(Ordering::SeqCst) {
                        s.handle()
                            .read(|c| {
                                Ok(c.query_row(
                                    "with recursive n(i) as (select 1 union all select i + 1 from n where i < 100000)
                                     select count(*) + (select count(*) from file) from n",
                                    [],
                                    |r| r.get::<_, i64>(0),
                                )?)
                            })
                            .await
                            .unwrap();
                    }
                })
            })
            .collect();
        let done = refresh(&s, &files, &read, &[]).await.unwrap();
        stop.store(true, Ordering::SeqCst);
        for q in questions {
            q.await.unwrap();
        }
        assert_eq!(done.files_changed, 1200);
        let largest = largest.load(Ordering::SeqCst);
        assert!(largest > 0, "the log was looked at");
        assert!(
            largest <= 16 * MIB,
            "the log's limit is 4 MiB, and it had {largest} bytes"
        );
    })
}

/// Pattern D. The way back from a newer build: its store has a higher number, so this build makes the store anew, empty, and
/// the next pass fills it.
#[test]
fn a_store_of_a_newer_schema_is_made_anew_and_the_next_pass_fills_it() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("newer.db");
        let cache = crate::open_writer_on(&dir.path().join("vectors"), FP, "{}")
            .await
            .unwrap();
        let tree = Tree::new(&[("a.el", A)]);
        let mut s = crate::open_store_on(&file).await.unwrap();
        run_in(&s, &cache, &tree, &[el("a.el", "a1")]).await;
        let newer = (hrafn::schema::SCHEMA_VERSION + 1).to_string();
        s.meta_set("schema", &newer).await.unwrap();
        crate::restart_store(&mut s).await;
        assert!(
            s.snapshot(hrafn::View::Base)
                .await
                .unwrap()
                .get("a.el")
                .is_none()
        );
        let number = s.meta_get("schema").await.unwrap();
        assert_eq!(number, Some(hrafn::schema::SCHEMA_VERSION.to_string()));
        run_in(&s, &cache, &tree, &[el("a.el", "a1")]).await;
        assert!(
            s.snapshot(hrafn::View::Base)
                .await
                .unwrap()
                .get("a.el")
                .is_some()
        );
    })
}

/// Pattern D (Task 13). `hold` reports the store's live key set to the cache as a diff: what a refresh added is held,
/// what it dropped is not, and a key another store holds stays held.
#[test]
fn hold_reports_the_live_key_set() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("a.el", A), ("b.el", B)]);
        run(&s, &tree, &[el("a.el", "a1"), el("b.el", "b1")]).await;
        embed_all(&s).await;
        let root = tempfile::tempdir().unwrap();
        hold(&s, &s.c, root.path(), 1000).await.unwrap();
        let a: Vec<[u8; 32]> = keys_of(&s, "a.el")
            .await
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        let b: Vec<[u8; 32]> = keys_of(&s, "b.el")
            .await
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert!(
            s.c.referenced(KeyKind::Chunk, &a)
                .await
                .unwrap()
                .iter()
                .all(|h| *h)
        );
        assert!(
            s.c.referenced(KeyKind::Chunk, &b)
                .await
                .unwrap()
                .iter()
                .all(|h| *h)
        );
        assert_eq!(
            s.c.referenced(KeyKind::Path, &[path_key("a.el"), path_key("b.el")])
                .await
                .unwrap(),
            [true, true]
        );
        // b.el goes: its keys are no one's after the next report
        run(&s, &tree, &[el("a.el", "a1")]).await;
        hold(&s, &s.c, root.path(), 2000).await.unwrap();
        assert!(
            s.c.referenced(KeyKind::Chunk, &b)
                .await
                .unwrap()
                .iter()
                .all(|h| !*h)
        );
        assert_eq!(
            s.c.referenced(KeyKind::Path, &[path_key("b.el")])
                .await
                .unwrap(),
            [false]
        );
        assert!(
            s.c.referenced(KeyKind::Chunk, &a)
                .await
                .unwrap()
                .iter()
                .all(|h| *h)
        );
        s.c.collect(0).await.unwrap();
        assert!(
            s.c.has(KeyKind::Chunk, &b)
                .await
                .unwrap()
                .iter()
                .all(|h| !*h)
        );
        assert!(
            s.c.has(KeyKind::Chunk, &a)
                .await
                .unwrap()
                .iter()
                .all(|h| *h)
        );
    })
}

/// The `(key, embed_text)` of PATH's chunks, in order.
async fn keys_of(s: &CodeStore, path: &str) -> Vec<([u8; 32], String)> {
    let path = path.to_string();
    s.handle()
        .read(move |c| {
            let mut q =
                c.prepare("select c.key, c.embed_text from file f join chunk c on c.parse = f.parse where f.tree = 0 and f.path = ?1 order by c.id")?;
            let rows = q
                .query_map([&path], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .map(|(k, t)| (<[u8; 32]>::try_from(k.as_slice()).unwrap(), t))
                .collect())
        })
        .await
        .unwrap()
}

/// Pattern D. A store made before a name was one of a secret file holds that file's chunks and symbols: the next pass
/// takes them out, with no change of the file, also where a `no-embed` rule had written them.
#[test]
fn the_next_pass_drops_the_content_of_a_file_that_is_secret_by_its_name_now() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("credentials.json", A), (".keys/auth.json", B), ("a.el", A)]);
        // as the older admission listed them: parsed, one with vectors and one without
        let mut quiet = el(".keys/auth.json", "b1");
        quiet.embed = false;
        run(
            &s,
            &tree,
            &[el("credentials.json", "c1"), quiet, el("a.el", "a1")],
        )
        .await;
        assert!(!keys_of(&s, "credentials.json").await.is_empty());
        assert!(!keys_of(&s, ".keys/auth.json").await.is_empty());
        assert_eq!(
            s.meta_get("secret_names").await.unwrap(),
            Some(stig::secret::version())
        );

        // as the admission lists them now: the same blobs, the two secret ones unparsed
        let unparsed = |path: &str, blob: &str| Listed {
            embed: false,
            parsed: false,
            ..el(path, blob)
        };
        let now = [
            unparsed("credentials.json", "c1"),
            unparsed(".keys/auth.json", "b1"),
            el("a.el", "a1"),
        ];
        // a store that has seen this list does not look again: the file that had no vectors keeps its chunks
        run(&s, &tree, &now).await;
        assert!(!keys_of(&s, ".keys/auth.json").await.is_empty());
        // one that last saw an older list does
        s.meta_set("secret_names", "an older list").await.unwrap();
        tree.reads();
        run(&s, &tree, &now).await;
        assert_eq!(keys_of(&s, "credentials.json").await, []);
        assert_eq!(keys_of(&s, ".keys/auth.json").await, []);
        assert!(!keys_of(&s, "a.el").await.is_empty());
        assert_eq!(tree.reads(), 0, "no secret file is read for this");
        let left: i64 = s
            .handle()
            .read(|c| {
                Ok(c.query_row(
                    "select (select count(*) from chunk where parse not in (select parse from file where parse is not null))
                          + (select count(*) from symbol where parse not in (select parse from file where parse is not null))",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(left, 0, "no chunk and no symbol without a file row");
    })
}

/// Pattern D (Hrafn redesign Task 8). One text under two paths is one chunk key, made of the text alone: tier 2 is
/// offered it once.
#[test]
fn same_text_two_paths_one_key() {
    saman::block_on_current(async {
        let s = store().await;
        let text = ";;; shared.el --- A helper both crates carry\n\n(defun shared-help ()\n  \"Help.\"\n  1)\n";
        let tree = Tree::new(&[("a/shared.el", text), ("b/lisp/copy.el", text)]);
        run(
            &s,
            &tree,
            &[el("a/shared.el", "same"), el("b/lisp/copy.el", "same")],
        )
        .await;
        let (a, b) = (
            keys_of(&s, "a/shared.el").await,
            keys_of(&s, "b/lisp/copy.el").await,
        );
        assert!(!a.is_empty());
        assert_eq!(a, b, "the same chunks, keys and texts under both paths");
        for (key, t) in &a {
            assert_eq!(*key, hrafn::chunk_key(t), "a key is its text's");
        }
        assert_eq!(chunk_keys(&s).await.len(), a.len(), "each key offered once");
    })
}

/// Pattern D (Hrafn redesign Task 8). The path is in no chunk's embedded text and in no FTS column (chunk rows are
/// keyed by content, not by path), but the path route still finds it.
#[test]
fn path_route_finds_the_path_though_no_chunk_has_it() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("core/drgnx-walrus.el", A)]);
        run(&s, &tree, &[el("core/drgnx-walrus.el", "w1")]).await;
        let chunks = keys_of(&s, "core/drgnx-walrus.el").await;
        for (_, t) in &chunks {
            assert!(!t.contains("walrus") && !t.contains("core/"), "{t:?}");
        }
        let a = hrafn::search(
            &s,
            &hrafn::Query {
                text: "drgnx-walrus.el".into(),
                scope: hrafn::Scope::All,
                k: 5,
                path_weight: hrafn::query::PATH_WEIGHT,
                dir_weight: hrafn::query::DIR_WEIGHT,
            },
            hrafn::View::Base,
            None,
            &hrafn::now_with(|_, _| None),
        )
        .await
        .unwrap();
        assert_eq!(a.hits[0].path, "core/drgnx-walrus.el", "{:?}", a.hits);
        assert!(a.hits[0].routes.contains(&"path"), "{:?}", a.hits[0].routes);
    })
}

/// Pattern D (Hrafn redesign Task 9). The directories' keys are offered only when their weight counts: with none, no
/// directory is embedded; with them, each directory once, after its file's key. Every path key is its path text's.
#[test]
fn dir_weight_zero_embeds_no_directories() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("core/sub/a.el", A), ("b.el", B)]);
        run(&s, &tree, &[el("core/sub/a.el", "a1"), el("b.el", "b1")]).await;
        let without = missing_with(&s, &s.c, 1000, false).await.unwrap();
        let mut files = offered_paths(&without);
        files.sort();
        assert_eq!(files, ["b.el", "core/sub/a.el"]);
        let with = missing_with(&s, &s.c, 1000, true).await.unwrap();
        let mut all = offered_paths(&with);
        all.sort();
        assert_eq!(all, ["b.el", "core/", "core/sub/", "core/sub/a.el"]);
        for (kind, key, text) in &with {
            if *kind == KeyKind::Path {
                let p = text.lines().next().unwrap();
                assert_eq!(*text, path_text(p));
                assert_eq!(*key, path_key(p));
            }
        }
        // a limit is the batch's size, path keys counted: two files' chunk keys and path keys do not fit in two
        let two = missing_with(&s, &s.c, 2, true).await.unwrap();
        assert_eq!(two.len(), 2, "{two:?}");
        if hrafn::query::DIR_WEIGHT <= 0.0 {
            assert_eq!(missing(&s, &s.c, 1000).await.unwrap(), without);
        }
    })
}

/// Pattern D (Hrafn redesign Task 15, MP-14). The chunks of the paths named in the order come first, in that order; the
/// rest follow in chunk order, and nothing is offered twice.
#[test]
fn missing_ordered_puts_the_named_paths_first() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("core/sub/a.el", A), ("b.el", B)]);
        run(&s, &tree, &[el("core/sub/a.el", "a1"), el("b.el", "b1")]).await;
        let first_chunk = |keys: &[(KeyKind, [u8; 32], String)]| {
            keys.iter()
                .find(|(k, _, _)| *k == KeyKind::Chunk)
                .map(|(_, _, t)| t.clone())
                .unwrap()
        };
        let b_first = hrafn::missing_ordered(&s, &s.c, 1000, false, &["b.el".to_string()])
            .await
            .unwrap();
        let a_first = hrafn::missing_ordered(&s, &s.c, 1000, false, &["core/sub/a.el".to_string()])
            .await
            .unwrap();
        assert!(first_chunk(&b_first).contains("b-var"), "{b_first:?}");
        assert!(first_chunk(&a_first).contains("a-one"), "{a_first:?}");
        // the same keys either way, none twice
        let keys = |v: &[(KeyKind, [u8; 32], String)]| {
            let mut k: Vec<_> = v.iter().map(|(kind, key, _)| (*kind as u8, *key)).collect();
            k.sort();
            k
        };
        assert_eq!(keys(&b_first), keys(&a_first));
        let mut once = keys(&b_first);
        once.dedup();
        assert_eq!(once.len(), b_first.len(), "no key twice");
        // a limit counts the ordered ones first
        let one = hrafn::missing_ordered(&s, &s.c, 1, false, &["b.el".to_string()])
            .await
            .unwrap();
        assert_eq!(one.len(), 1);
        assert!(first_chunk(&one).contains("b-var"), "{one:?}");
    })
}

/// Pattern D. A filler that keeps the last chunk id of a window reads the next window for the cost of the window: the
/// scan of a window after the cursor does not grow with the vectors already in the cache (the scan from the start was
/// 52 ms at the first batch and 550 ms at 7,000 vectors, and held the engine up).
#[test]
fn a_window_after_the_cursor_costs_the_window_not_the_index() {
    saman::block_on_current(async move {
        let s = store().await;
        let texts: Vec<(String, String)> = (0..60)
            .map(|i| (format!("f{i}.el"), format!("(defvar f{i}-var {i})\n")))
            .collect();
        let tree = Tree::new(
            &texts
                .iter()
                .map(|(p, t)| (p.as_str(), t.as_str()))
                .collect::<Vec<_>>(),
        );
        let listed: Vec<Listed> = texts.iter().map(|(p, _)| el(p, p)).collect();
        run(&s, &tree, &listed).await;
        let (mut after, mut steps, mut chunks) = (0, Vec::new(), 0);
        loop {
            let w = hrafn::missing_window(&s, &s.c, 4, false, &[], after)
                .await
                .unwrap();
            if w.items.is_empty() {
                break;
            }
            steps.push(w.steps);
            chunks += w
                .items
                .iter()
                .filter(|(k, _, _)| *k == KeyKind::Chunk)
                .count();
            after = w.last_id.unwrap_or(after);
            for kind in [KeyKind::Chunk, KeyKind::Path] {
                let rows = vectors(&w.items, kind);
                if !rows.is_empty() {
                    s.c.put(kind, DIMS as u32, &rows).await.unwrap();
                }
            }
        }
        assert!(chunks >= 60, "every chunk was offered once: {chunks}");
        assert!(steps.len() >= 10, "{steps:?}");
        let (first, last) = (steps[0], *steps.last().unwrap());
        assert!(first > 0, "the steps are counted: {steps:?}");
        assert!(
            last <= first * 3,
            "the last window cost {last} steps, the first {first}: {steps:?}"
        );
    })
}

/// Pattern D (Hrafn redesign Task 9). A path's text keeps the path whole and adds its words: split on `/ _ - .` and
/// at camelCase boundaries.
#[test]
fn path_text_is_the_path_and_its_words() {
    assert_eq!(
        path_text("crates/hub/hrafn-embed/src/QueueTest_v2.rs"),
        "crates/hub/hrafn-embed/src/QueueTest_v2.rs\ncrates hub hrafn embed src Queue Test v2 rs"
    );
    assert_eq!(
        path_text("HTTPServer.java"),
        "HTTPServer.java\nHTTP Server java"
    );
    assert_eq!(path_text("core/"), "core/\ncore");
    assert_ne!(path_key("a/b.el"), path_key("a/c.el"));
    assert_ne!(path_key("a/b.el"), hrafn::chunk_key(&path_text("a/b.el")));
}

async fn ids_of(s: &CodeStore, path: &str) -> Vec<i64> {
    let path = path.to_string();
    s.handle()
        .read(move |c| {
            let mut q = c.prepare("select c.id from file f join chunk c on c.parse = f.parse where f.tree = 0 and f.path = ?1 order by c.id")?;
            let ids = q
                .query_map([&path], |r| r.get(0))?
                .collect::<Result<Vec<i64>, _>>()?;
            Ok(ids)
        })
        .await
        .unwrap()
}

const A: &str = ";;; a.el\n(defun a-one () \"One.\" 1)\n\n(defun a-two () \"Two.\" 2)\n";
const B: &str = ";;; b.el\n(defvar b-var 1 \"A var.\")\n";

/// Pattern D.
#[test]
fn second_refresh_touches_nothing() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("a.el", A), ("b.el", B)]);
        let listed = [el("a.el", "blob-a"), el("b.el", "blob-b")];
        let first = run(&s, &tree, &listed).await;
        assert_eq!(first.files_changed, 2);
        assert!(first.chunks_written >= 2);
        assert_eq!(first.keys_missing, first.chunks_written);
        assert_eq!(tree.reads(), 2);
        let ids = ids_of(&s, "a.el").await;

        let second = run(&s, &tree, &listed).await;
        assert_eq!(
            (second.files_changed, second.chunks_written),
            (0, 0),
            "{second:?}"
        );
        assert_eq!(second.keys_missing, first.keys_missing);
        assert_eq!(tree.reads(), 0, "an unchanged blob is not even read");
        assert_eq!(ids_of(&s, "a.el").await, ids);
        let l = lag(&s, Some(&s.c), hrafn::View::Base).await.unwrap();
        assert_eq!(l.chunks_behind, first.keys_missing);
        assert_eq!(l.files_behind, 2);
    })
}

/// Pattern D. A branch switch and back: content keys make the second switch embed nothing.
#[test]
fn branch_back_and_forth_embeds_nothing() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("a.el", A)]);
        run(&s, &tree, &[el("a.el", "main")]).await;
        let on_main = embed_all(&s).await;
        assert!(on_main >= 1);

        let other = ";;; a.el\n(defun a-other () \"Other.\" 3)\n";
        tree.set("a.el", other);
        let switched = run(&s, &tree, &[el("a.el", "topic")]).await;
        assert_eq!(switched.files_changed, 1);
        assert_eq!(embed_all(&s).await, 1, "only the topic branch's chunk");

        tree.set("a.el", A);
        let back = run(&s, &tree, &[el("a.el", "main")]).await;
        assert_eq!(back.files_changed, 1, "the rows are rebuilt");
        assert_eq!(back.keys_missing, 0, "and nothing is embedded again");
        assert!(missing(&s, &s.c, 1000).await.unwrap().is_empty());
        assert_eq!(
            lag(&s, Some(&s.c), hrafn::View::Base)
                .await
                .unwrap()
                .chunks_behind,
            0
        );
    })
}

/// Pattern D.
#[test]
fn changed_file_only_rewritten() {
    saman::block_on_current(async {
        let s = store().await;
        let tree = Tree::new(&[("a.el", A), ("b.el", B)]);
        run(&s, &tree, &[el("a.el", "a1"), el("b.el", "b1")]).await;
        let b_ids = ids_of(&s, "b.el").await;
        let a_ids = ids_of(&s, "a.el").await;
        tree.reads();

        tree.set("a.el", ";;; a.el\n(defun a-one () \"One, changed.\" 1)\n");
        let r = run(&s, &tree, &[el("a.el", "a2"), el("b.el", "b1")]).await;
        assert_eq!(r.files_changed, 1);
        assert_eq!(tree.reads(), 1);
        assert_eq!(ids_of(&s, "b.el").await, b_ids, "b.el's rows untouched");
        assert_ne!(ids_of(&s, "a.el").await, a_ids);

        // a file gone from the list goes from the store
        let r = run(&s, &tree, &[el("a.el", "a2")]).await;
        assert_eq!(r.files_changed, 1);
        assert!(ids_of(&s, "b.el").await.is_empty());
    })
}

/// The first lines of a file's chunks, as stored.
async fn line_starts(s: &CodeStore, path: &str) -> Vec<i64> {
    let path = path.to_string();
    s.handle()
        .read(move |c| {
            let mut st = c.prepare("select c.line_start from file f join chunk c on c.parse = f.parse where f.tree = 0 and f.path = ?1 order by c.id")?;
            let rows = st
                .query_map([&path], |r| r.get(0))?
                .collect::<Result<Vec<i64>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

/// Pattern D. An index made by the chunker that numbered a chunk's first line one too early (version 1) is chunked
/// again, though no file changed: its lines are the corrected ones.
#[test]
fn an_index_of_the_old_chunker_is_chunked_again() {
    saman::block_on_current(async {
        let s = store().await;
        let text = ";;; a.el\n\n(defun a-one () \"One.\" 1)\n\n(defun a-two () \"Two.\" 2)\n";
        let tree = Tree::new(&[("a.el", text)]);
        let listed = [el("a.el", "a1")];
        run(&s, &tree, &listed).await;
        let right = line_starts(&s, "a.el").await;
        assert!(!right.is_empty());
        // the old chunker's rows: the same chunks, each first line one too early, under its version number
        // an old store's rows, written from outside the hub (the store's own writer never writes these)
        urdr::open_fixture(s.path())
            .unwrap()
            .execute_batch("update chunk set line_start = line_start - 1")
            .unwrap();
        s.meta_set("chunker_version", "1").await.unwrap();
        assert_ne!(line_starts(&s, "a.el").await, right);

        run(&s, &tree, &listed).await;
        assert_eq!(line_starts(&s, "a.el").await, right);
    })
}

mod fresh {
    use super::*;
    use hrafn::fresh::diff;
    use hrafn::{Config, GitCli, list};
    use std::path::Path;

    fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
        crate::gitfx::git(b, dir, args);
    }

    /// Under the temp dir's real path: a root with a link in its path is refused (macOS's /var is one).
    fn repo(b: &saman::Blocking, files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir_in(eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap())
            .unwrap();
        git(b, dir.path(), &["init", "-q"]);
        for (p, c) in files {
            eitri::replace_file(b, &dir.path().join(p), c.as_bytes()).unwrap();
        }
        git(b, dir.path(), &["add", "-A"]);
        git(b, dir.path(), &["commit", "-q", "-m", "one"]);
        dir
    }

    /// [`repo`] for an async test, on [`crate::on_class`].
    async fn repo_async(files: &[(&str, &str)]) -> tempfile::TempDir {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect();
        crate::on_class(move |b| {
            let files: Vec<(&str, &str)> = files
                .iter()
                .map(|(p, c)| (p.as_str(), c.as_str()))
                .collect();
            repo(b, &files)
        })
        .await
    }

    /// The listing of DIR, on the blocking class.
    async fn listed(dir: &Path, config: &Config) -> Vec<Listed> {
        let (dir, config) = (dir.to_path_buf(), config.clone());
        crate::on_class(move |b| list(b, &dir, &GitCli, &config, &|_, _| true))
            .await
            .unwrap()
    }

    async fn index(_b: &saman::Blocking, s: &Fx, dir: &Path, l: &[Listed]) -> Refresh {
        let dir = dir.to_path_buf();
        let read = hrafn::read_with(move |b, p| eitri::fs::read(b, dir.join(p)));
        refresh(s, l, &read, &[&s.c]).await.unwrap()
    }

    /// Pattern D.
    #[test]
    fn uncommitted_edit_counts() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let d = repo_async(&[("a.el", A)]).await;
                let s = store().await;
                let first = listed(d.path(), &Config::default()).await;
                index(b, &s, d.path(), &first).await;

                eitri::replace_file_async(
                    &d.path().join("a.el"),
                    format!("{A}(defun a-three () 3)\n").as_bytes(),
                )
                .await
                .unwrap();
                let edited = listed(d.path(), &Config::default()).await;
                assert_ne!(
                    edited[0].blob, first[0].blob,
                    "the working tree's content counts"
                );
                let r = index(b, &s, d.path(), &edited).await;
                assert_eq!(r.files_changed, 1);
                assert!(r.keys_missing > 0);
            })
        })
        .unwrap();
    }

    /// Sixty Lisp files: half with a `name.el --- Title` first line, half with only the file name and the cookie.
    fn sixty() -> Vec<(String, String)> {
        (0..60)
            .map(|i| {
                let first = if i % 2 == 0 {
                    format!(";;; f{i}.el --- Helpers number {i}  -*- lexical-binding: t; -*-")
                } else {
                    format!(";;; f{i}.el -*- lexical-binding: t; -*-")
                };
                (
                    format!("lisp/f{i}.el"),
                    format!("{first}\n\n(defun f{i}-run ()\n  \"Run helper {i}.\"\n  {i})\n"),
                )
            })
            .collect()
    }

    /// A repository of [`sixty`] files, indexed with every key embedded, then 50 of them moved by `git mv` (half into
    /// another directory under their name, half renamed too) and indexed again. The new paths.
    async fn moved(b: &saman::Blocking) -> (tempfile::TempDir, Fx, Vec<String>) {
        let files = sixty();
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let d = {
            let dir = tempfile::tempdir_in(
                eitri::fs::canonicalize_async(&std::env::temp_dir())
                    .await
                    .unwrap(),
            )
            .unwrap();
            git(b, dir.path(), &["init", "-q"]);
            for (p, c) in &refs {
                let f = dir.path().join(p);
                eitri::fs::create_dir_all_async(f.parent().unwrap())
                    .await
                    .unwrap();
                eitri::replace_file_async(&f, c.as_bytes()).await.unwrap();
            }
            git(b, dir.path(), &["add", "-A"]);
            git(b, dir.path(), &["commit", "-q", "-m", "one"]);
            dir
        };
        let s = store().await;
        index(b, &s, d.path(), &listed(d.path(), &Config::default()).await).await;
        assert!(embed_all(&s).await >= 60);
        assert!(missing(&s, &s.c, 1000).await.unwrap().is_empty());
        eitri::fs::create_dir_all_async(d.path().join("moved"))
            .await
            .unwrap();
        let mut new = Vec::new();
        for i in 0..50 {
            let to = if i % 2 == 0 {
                format!("moved/f{i}.el")
            } else {
                format!("moved/renamed{i}.el")
            };
            git(b, d.path(), &["mv", &format!("lisp/f{i}.el"), &to]);
            new.push(to);
        }
        git(b, d.path(), &["commit", "-q", "-m", "move"]);
        let r = index(b, &s, d.path(), &listed(d.path(), &Config::default()).await).await;
        assert!(r.files_changed >= 50, "{r:?}");
        (d, s, new)
    }

    /// Pattern D (Hrafn redesign Task 8). 50 files moved: every chunk keeps its key, so no chunk is embedded again.
    #[test]
    fn a_move_embeds_no_chunk() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let (_d, s, _new) = moved(b).await;
                assert_eq!(chunk_keys(&s).await.len(), 0);
                let behind = lag(&s, Some(&s.c), hrafn::View::Base)
                    .await
                    .unwrap()
                    .chunks_behind;
                assert_eq!(behind, 0, "and the lag counts no chunk behind");
            })
        })
        .unwrap();
    }

    /// Pattern D (Hrafn redesign Task 9). 50 files moved: tier 2 is offered exactly one path key per new path, and
    /// nothing else (no chunk, no path that did not change).
    #[test]
    fn a_move_embeds_one_path_key_per_new_path() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let (_d, s, new) = moved(b).await;
                let keys = missing_with(&s, &s.c, 1000, false).await.unwrap();
                let mut offered = offered_paths(&keys);
                offered.sort();
                let mut want = new.clone();
                want.sort();
                assert_eq!(offered, want);
                assert_eq!(keys.len(), 50, "path keys only");
            })
        })
        .unwrap();
    }

    /// Pattern D.
    #[test]
    fn excluded_only_commit_is_not_stale() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let d = repo_async(&[("a.el", A), ("notes.txt", "one\n")]).await;
                let config = Config {
                    user: hrafn::rules::RuleSet {
                        ignore: vec!["*.txt".into()],
                        ..Default::default()
                    },
                    ..Config::default()
                };
                let s = store().await;
                index(b, &s, d.path(), &listed(d.path(), &config).await).await;

                eitri::replace_file_async(&d.path().join("notes.txt"), b"two\n")
                    .await
                    .unwrap();
                git(b, d.path(), &["commit", "-q", "-am", "notes only"]);
                let now = listed(d.path(), &config).await;
                assert!(
                    diff(&s, &now.clone().into(), 1000)
                        .await
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(index(b, &s, d.path(), &now).await.files_changed, 0);
            })
        })
        .unwrap();
    }

    /// Pattern D. Without watches, the query's own diff of blobs finds the edit.
    #[test]
    fn no_watches_falls_back_to_the_hash_diff() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let d = repo_async(&[("a.el", A), ("b.el", B)]).await;
                let s = store().await;
                index(b, &s, d.path(), &listed(d.path(), &Config::default()).await).await;
                assert!(
                    diff(&s, &listed(d.path(), &Config::default()).await.into(), 1000)
                        .await
                        .unwrap()
                        .is_empty()
                );

                eitri::replace_file_async(&d.path().join("b.el"), b";;; b.el\n(defvar b-var 2)\n")
                    .await
                    .unwrap();
                eitri::fs::remove_file_async(d.path().join("a.el"))
                    .await
                    .unwrap();
                let now = listed(d.path(), &Config::default()).await;
                let changes = diff(&s, &now.clone().into(), 1000).await.unwrap();
                assert_eq!(changes.changed, ["b.el"]);
                assert_eq!(changes.gone, ["a.el"]);
                // the diff is bounded: past its limit it says so, and the caller refreshes everything
                let capped = diff(&s, &now.clone().into(), 1).await.unwrap();
                assert!(capped.capped);
                assert_eq!(index(b, &s, d.path(), &now).await.files_changed, 2);
            })
        })
        .unwrap();
    }
}
