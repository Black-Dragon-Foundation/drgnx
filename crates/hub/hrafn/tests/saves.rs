//! The save path (speed design §2.6, §2.4, §5 tasks 7, 8, 10): a save is one small commit, found by the next query with
//! no pass; the watcher's sequence and the pass's mark keep a late write from undoing a newer one; paths the fast path
//! cannot vouch for wait for the pass; a pass's batches are bounded by bytes; and after any run of saves, deletes,
//! passes, merges, folds and restarts the index answers what the disk holds.
//!
//! test-pattern: pure (D): git runs to its exit in the checkout, the store thread answers in order; the merge and fold
//! steps are driven by the test, one at a time.

use crate::exact::Repo;
use hrafn::exact::{ExactQuery, need};
use hrafn::ngram::merge::{MergeStep, step};
use hrafn::save::{BURST, Save, SaveCtx, Saved, saved};
use hrafn::snapshot::Change;
use hrafn::state::{Cause, Pass};
use hrafn::store::FileRow;
use hrafn::{CodeStore, Config, GitCli, View};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) fn put(b: &saman::Blocking, root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, bytes).unwrap();
}

/// [`put`] from async code: on saman's `FS` class.
pub(crate) async fn put_async(root: &Path, rel: &str, bytes: &[u8]) {
    let (root, rel, bytes) = (root.to_path_buf(), rel.to_string(), bytes.to_vec());
    saman::blocking::FS
        .run("saves-test-put", move |b| put(b, &root, &rel, &bytes))
        .await
        .unwrap();
}

pub(crate) fn git(b: &saman::Blocking, root: &Path, args: &[&str]) {
    let o = crate::gitfx::out(b, root, args);
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        o.stderr_text().trim()
    );
}

/// The git blob id of the file REL as it is on disk now.
pub(crate) fn blob_of(b: &saman::Blocking, root: &Path, rel: &str) -> String {
    let o = crate::gitfx::out(b, root, &["hash-object", rel]);
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// R's saves of PATHS (each with its sequence), as the hub's watcher hands them over.
pub(crate) async fn save(r: &Repo, paths: &[(&str, u64)]) -> Saved {
    let saves: Vec<Save> = paths
        .iter()
        .map(|(p, seq)| Save {
            path: (*p).to_string(),
            seq: *seq,
        })
        .collect();
    let config = Config::default();
    let ctx = SaveCtx {
        root: &r.root,
        git: std::sync::Arc::new(GitCli),
        door: std::sync::Arc::new(GitCli),
        config: &config,
        allow: std::sync::Arc::new(|_: &saman::Blocking, _: &str| true),
        now_ms: 0,
    };
    saved(&r.store, &ctx, &saves).await.unwrap()
}

pub(crate) fn q(pattern: &str) -> ExactQuery {
    ExactQuery {
        pattern: pattern.into(),
        ..ExactQuery::default()
    }
}

/// The hits of QUERY through the index, and through no index, over the same snapshot: they must be one answer.
pub(crate) async fn both(r: &Repo, query: &ExactQuery) -> hrafn::exact::ExactAnswer {
    let n = r
        .store
        .snapshot_planned(View::Base, need(query))
        .await
        .unwrap();
    let with = crate::scan_on(&n.snap, &r.root, |_, _| true, query, n.narrow.as_ref())
        .await
        .unwrap();
    let without = crate::scan_on(&n.snap, &r.root, |_, _| true, query, None)
        .await
        .unwrap();
    assert_eq!(with, without, "{:?}: the index only narrows", query.pattern);
    with
}

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("a/one.txt", b"first file about haystack\n"),
        ("a/two.txt", b"second file about needles\n"),
        ("c/needle.md", b"a needle in a haystack\n"),
        ("c/other.md", b"nothing to see here\n"),
    ]
}

/// A save is found by the next query with no pass between: the row, the grams and the snapshot are one commit.
#[test]
fn a_save_is_found_by_the_next_query_with_no_pass() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            put_async(&r.root, "c/needle.md", b"a zanzibar needle\n").await;
            let s = save(&r, &[("c/needle.md", 1)]).await;
            assert_eq!(s.fast, ["c/needle.md"], "{s:?}");
            assert!(
                s.to_pass.is_empty() && s.refused.is_empty() && !s.full_pass,
                "{s:?}"
            );
            let snap = r.snap().await;
            assert_eq!(
                snap.get("c/needle.md").unwrap().blob,
                blob_of(b, &r.root, "c/needle.md")
            );
            let hit = both(&r, &q("zanzibar")).await;
            assert_eq!(hit.hits.len(), 1, "{hit:?}");
            assert!(hit.moved.is_empty(), "{hit:?}");
            assert!(
                both(&r, &q("haystack"))
                    .await
                    .hits
                    .iter()
                    .all(|h| h.path != "c/needle.md")
            );
            // the parse is owed, and the dirty row says an edit did it
            assert_eq!(r.store.owed_paths().await.unwrap(), ["c/needle.md"]);
            let dirty = hrafn::state::dirty(&r.store).await.unwrap();
            assert!(
                dirty
                    .iter()
                    .any(|d| d.path == "c/needle.md" && d.cause == Cause::Edit),
                "{dirty:?}"
            );
        });
    })
    .unwrap();
}

/// How many posting rows and fresh rows the index has.
async fn index_rows(r: &Repo) -> (i64, i64) {
    r.store
        .handle()
        .read(|c| {
            let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
            Ok((
                n("select count(*) from ngram_post")?,
                n("select count(*) from ngram_fresh")?,
            ))
        })
        .await
        .unwrap()
}

/// A save writes one row of the index and no posting row, however many grams its text has.
#[test]
fn a_save_writes_one_row_of_the_index_whatever_its_grams() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let (post, fresh) = index_rows(&r).await;
            let mut seed = 7u64;
            let text: String = (0..6000)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    char::from_digit(u32::try_from((seed >> 33) % 36).unwrap(), 36).unwrap()
                })
                .collect();
            put_async(
                &r.root,
                "c/needle.md",
                format!("zanzibar\n{text}\n").as_bytes(),
            )
            .await;
            assert_eq!(save(&r, &[("c/needle.md", 1)]).await.fast, ["c/needle.md"]);
            assert_eq!(index_rows(&r).await, (post, fresh + 1));
            assert_eq!(both(&r, &q("zanzibar")).await.hits.len(), 1);
        });
    })
    .unwrap();
}

/// A new tracked file and a deleted one are saves too.
#[test]
fn a_new_tracked_file_and_a_deleted_one_are_saves_too() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            put_async(&r.root, "n/new.txt", b"a freshword arrives\n").await;
            git(b, &r.root, &["add", "n/new.txt"]);
            eitri::fs::remove_file_async(r.root.join("a/one.txt"))
                .await
                .unwrap();
            let s = save(&r, &[("n/new.txt", 1), ("a/one.txt", 2)]).await;
            assert_eq!(s.fast, ["a/one.txt", "n/new.txt"], "{s:?}");
            let snap = r.snap().await;
            assert!(snap.get("a/one.txt").is_none(), "a deleted path is gone");
            assert!(snap.get("n/new.txt").is_some());
            let found = both(&r, &q("freshword")).await;
            assert_eq!(found.hits.len(), 1, "{found:?}");
            let gone = both(&r, &q("first file about")).await;
            assert!(gone.hits.is_empty() && gone.moved.is_empty(), "{gone:?}");
        });
    })
    .unwrap();
}

fn row(path: &str, blob: &str) -> FileRow {
    FileRow {
        path: path.into(),
        blob: Some(blob.into()),
        class: "docs".into(),
        lang: "markdown".into(),
        generated: false,
        size: 5,
        indexed_at: 0,
        parsed: true,
    }
}

async fn saved_row(store: &CodeStore, blob: &str, seq: u64) {
    store
        .apply(vec![Change::Saved {
            view: View::Base,
            row: row("c/needle.md", blob),
            grams: Some(hrafn::ngram::build_all(blob.as_bytes())),
            stat: None,
            seq,
            at: 0,
        }])
        .await
        .unwrap();
}

/// Two saves of one path applied out of order keep the newer, and still do after a pass served the dirty row (the
/// guard is the file row's `seq`, which a pass keeps).
#[test]
fn two_saves_applied_out_of_order_keep_the_newer() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let (newer, older) = ("a".repeat(40), "b".repeat(40));
            saved_row(&r.store, &newer, 5).await;
            saved_row(&r.store, &older, 3).await;
            assert_eq!(r.snap().await.get("c/needle.md").unwrap().blob, newer);
            // a pass writes the disk's content over the row, and the row's sequence is still 5
            r.index(b).await;
            let disk = blob_of(b, &r.root, "c/needle.md");
            assert_eq!(r.snap().await.get("c/needle.md").unwrap().blob, disk);
            saved_row(&r.store, &older, 4).await;
            assert_eq!(
                r.snap().await.get("c/needle.md").unwrap().blob,
                disk,
                "a save no newer than the row's is refused, the dirty row served or not"
            );
            saved_row(&r.store, &older, 6).await;
            assert_eq!(r.snap().await.get("c/needle.md").unwrap().blob, older);
        });
    })
    .unwrap();
}

/// A delete is a save too: an older save of the path that arrives after it does not bring the row back.
#[test]
fn an_older_save_after_a_delete_is_refused() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let blob = "c".repeat(40);
            r.store
                .apply(vec![Change::Gone {
                    view: View::Base,
                    path: "c/needle.md".into(),
                    seq: 5,
                }])
                .await
                .unwrap();
            assert!(r.snap().await.get("c/needle.md").is_none());
            saved_row(&r.store, &blob, 3).await;
            assert!(
                r.snap().await.get("c/needle.md").is_none(),
                "a save older than the delete is refused"
            );
            saved_row(&r.store, &blob, 6).await;
            assert!(r.snap().await.get("c/needle.md").is_some());
        });
    })
    .unwrap();
}

/// A pass that listed before a save does not overwrite it: the row's sequence is above the pass's mark.
#[test]
fn a_pass_listed_before_a_save_does_not_overwrite_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let listed = r.listed().await;
            let old = eitri::fs::read_async(r.root.join("c/needle.md"))
                .await
                .unwrap();
            put_async(&r.root, "c/needle.md", b"saved after the listing\n").await;
            let s = save(&r, &[("c/needle.md", 7)]).await;
            assert_eq!(s.fast, ["c/needle.md"]);
            let saved_blob = blob_of(b, &r.root, "c/needle.md");
            // the pass read the old bytes before the save (its listing's digest holds), and lists no sequence above 0
            let pass = Pass {
                cause: Cause::Edit,
                head: None,
                at: 0,
                mark: 0,
                served: 0,
            };
            let root = r.root.clone();
            let read_all = hrafn::read_with(move |b, p| {
                if p == "c/needle.md" {
                    Ok(old.clone())
                } else {
                    eitri::fs::read(b, root.join(p))
                }
            });
            hrafn::state::apply(&r.store, Ok(listed), &read_all, &[], &pass)
                .await
                .unwrap();
            assert_eq!(
                r.snap().await.get("c/needle.md").unwrap().blob,
                saved_blob,
                "the save stands"
            );
        });
    })
    .unwrap();
}

/// A path under `core.autocrlf`, a file over the size cap and a `.gitattributes` change are not fast saves: they wait
/// for the pass, and the exact scan reads what is out of date in its newer bytes (`newer`) until the pass has them.
#[test]
fn converting_paths_big_files_and_attribute_changes_wait_for_the_pass() {
    saman::entry(|b| {
        saman::block_on_current(async {
            // core.autocrlf: every text path converts
            let r = Repo::new(b, &files()).await;
            git(b, &r.root, &["config", "core.autocrlf", "true"]);
            put_async(&r.root, "c/needle.md", b"a crlf zanzibar\r\n").await;
            let s = save(&r, &[("c/needle.md", 1)]).await;
            assert_eq!(s.to_pass, ["c/needle.md"], "{s:?}");
            assert!(s.fast.is_empty(), "{s:?}");
            let a = r.scan(&q("zanzibar")).await;
            assert!(a.newer.contains(&"c/needle.md".to_string()), "{a:?}");
            assert!(a.hits.iter().any(|h| h.path == "c/needle.md"), "{a:?}");

            // a file over the cap
            let r = Repo::new(b, &files()).await;
            let big: String = (0..40_000)
                .map(|i| format!("line {i} of a big file\n"))
                .collect();
            assert!(big.len() > 256 * 1024);
            put_async(&r.root, "a/two.txt", big.as_bytes()).await;
            let s = save(&r, &[("a/two.txt", 1)]).await;
            assert_eq!(s.to_pass, ["a/two.txt"], "{s:?}");

            // a `.gitattributes` change moves every path's answers: a pass over everything is due
            let r = Repo::new(b, &files()).await;
            put_async(&r.root, ".gitattributes", b"*.md text\n").await;
            let s = save(&r, &[(".gitattributes", 1)]).await;
            assert!(s.full_pass, "{s:?}");
            assert!(s.fast.is_empty(), "{s:?}");
        });
    })
    .unwrap();
}

/// A saved file owes its parse until the pass writes its chunks, symbols and references.
#[test]
fn a_saved_file_owes_its_parse_until_the_pass() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            put_async(&r.root, "c/needle.md", b"# heading\n\nsome new text\n").await;
            save(&r, &[("c/needle.md", 1)]).await;
            let e = r.snap().await.get("c/needle.md").unwrap().clone();
            assert!(e.owed, "{e:?}");
            assert_eq!(r.store.owed_paths().await.unwrap(), ["c/needle.md"]);
            r.index(b).await;
            let e = r.snap().await.get("c/needle.md").unwrap().clone();
            assert!(!e.owed, "{e:?}");
            assert!(r.store.owed_paths().await.unwrap().is_empty());
        });
    })
    .unwrap();
}

/// At most [`BURST`] saves of a drain are single-file commands: the rest go to the pass.
#[test]
fn a_burst_over_the_cap_goes_to_the_pass() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let owned: Vec<(String, Vec<u8>)> = (0..300)
                .map(|i| (format!("b/f{i:03}.txt"), format!("file {i}\n").into_bytes()))
                .collect();
            let refs: Vec<(&str, &[u8])> = owned
                .iter()
                .map(|(p, b)| (p.as_str(), b.as_slice()))
                .collect();
            let r = Repo::new(b2, &refs).await;
            let mut paths: Vec<(String, u64)> = Vec::new();
            for i in 0..300 {
                let p = format!("b/f{i:03}.txt");
                put_async(&r.root, &p, format!("changed {i}\n").as_bytes()).await;
                paths.push((p, i + 1));
            }
            let refs: Vec<(&str, u64)> = paths.iter().map(|(p, s)| (p.as_str(), *s)).collect();
            let s = save(&r, &refs).await;
            assert_eq!(BURST, 256);
            assert_eq!(s.fast.len(), BURST, "{}", s.fast.len());
            assert_eq!(s.to_pass.len(), 300 - BURST);
        });
    })
    .unwrap();
}

/// A pass writes its files in batches bounded by bytes as well as by count, so one transaction stays short.
#[test]
fn a_pass_writes_in_batches_bounded_by_bytes() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let owned: Vec<(String, Vec<u8>)> = (0..12)
                .map(|i| {
                    let text: String = (0..20_000)
                        .map(|n| format!("word{i}x{n} filler\n"))
                        .collect();
                    (format!("big/f{i}.txt"), text.into_bytes())
                })
                .collect();
            assert!(owned.iter().all(|(_, b)| b.len() > 300_000));
            let refs: Vec<(&str, &[u8])> = owned
                .iter()
                .map(|(p, b)| (p.as_str(), b.as_slice()))
                .collect();
            let r = Repo::new(b2, &refs).await;
            hrafn::reset(&r.store).await.unwrap();
            let root = r.root.clone();
            let out = hrafn::refresh(
                &r.store,
                &r.listed().await,
                &hrafn::read_with(move |b, p| eitri::fs::read(b, root.join(p))),
                &[],
            )
            .await
            .unwrap();
            assert_eq!(hrafn::index::BATCH_BYTES, 1 << 20);
            let bytes: usize = owned.iter().map(|(_, b)| b.len()).sum();
            let least = (bytes / hrafn::index::BATCH_BYTES) as u32;
            assert!(
                out.batches >= least,
                "{} batches for {bytes} bytes (at least {least})",
                out.batches
            );
        });
    })
    .unwrap();
}

/// A small deterministic generator (the property must replay).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

const WORDS: [&str; 6] = ["alpha", "beta", "gamma", "delta", "omega", "sigma"];

fn text(rng: &mut Lcg) -> String {
    let mut out = String::new();
    for _ in 0..(1 + rng.next(5)) {
        let w = WORDS[rng.next(6) as usize];
        out.push_str(&format!("line {w}{} here {w}\n", rng.next(20)));
    }
    out
}

/// What a naive search over MODEL finds: (path, line) of every line holding WORD.
fn naive(model: &BTreeMap<String, String>, word: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    for (p, t) in model {
        for (i, l) in t.lines().enumerate() {
            if l.contains(word) {
                out.push((p.clone(), i as u32 + 1));
            }
        }
    }
    out
}

/// After every step of a run of saves, deletes, new files, passes, merges, folds and restarts the answer is what the
/// disk holds: with the index and without it alike, nothing `moved`.
#[test]
fn the_index_answers_what_the_disk_holds_after_any_run_of_steps() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let mut rng = Lcg(7);
            let mut model: BTreeMap<String, String> = BTreeMap::new();
            let initial: Vec<(String, Vec<u8>)> = (0..8)
                .map(|i| {
                    let t = text(&mut rng);
                    model.insert(format!("d/f{i}.txt"), t.clone());
                    (format!("d/f{i}.txt"), t.into_bytes())
                })
                .collect();
            let refs: Vec<(&str, &[u8])> = initial
                .iter()
                .map(|(p, b)| (p.as_str(), b.as_slice()))
                .collect();
            let mut r = Repo::new(b2, &refs).await;
            r.store.set_fold_min(2);
            // a few fresh blobs make a segment, so the run crosses flushes and merges
            r.store.set_fresh_min(4);
            let mut seq = 0u64;
            let mut next_new = 0;
            for stepno in 0..40 {
                let what = match rng.next(8) {
                    0..=2 => {
                        let i = rng.next(8);
                        let p = format!("d/f{i}.txt");
                        if model.contains_key(&p) {
                            let t = text(&mut rng);
                            put_async(&r.root, &p, t.as_bytes()).await;
                            model.insert(p.clone(), t);
                            seq += 1;
                            let s = save(&r, &[(&p, seq)]).await;
                            assert_eq!(s.fast, [p.as_str()], "step {stepno}: {s:?}");
                        }
                        "modify"
                    }
                    3 => {
                        let i = rng.next(8);
                        let p = format!("d/f{i}.txt");
                        if model.remove(&p).is_some() {
                            eitri::fs::remove_file_async(r.root.join(&p)).await.unwrap();
                            seq += 1;
                            let s = save(&r, &[(&p, seq)]).await;
                            assert_eq!(s.fast, [p.as_str()], "step {stepno}: {s:?}");
                        }
                        "delete"
                    }
                    4 => {
                        let p = format!("n/new{next_new}.txt");
                        next_new += 1;
                        let t = text(&mut rng);
                        put_async(&r.root, &p, t.as_bytes()).await;
                        git(b2, &r.root, &["add", &p]);
                        model.insert(p.clone(), t);
                        seq += 1;
                        let s = save(&r, &[(&p, seq)]).await;
                        assert_eq!(s.fast, [p.as_str()], "step {stepno}: {s:?}");
                        "new"
                    }
                    5 => {
                        r.index(b2).await;
                        "pass"
                    }
                    6 => {
                        for _ in 0..30 {
                            if step(&r.store).await.unwrap() == MergeStep::Idle {
                                break;
                            }
                        }
                        if let Some(f) = r.store.fold_begin(View::Base).await.unwrap() {
                            r.store.fold_swap(f).await.unwrap();
                        }
                        "merge and fold"
                    }
                    _ => {
                        crate::restart_store(&mut r.store).await;
                        r.store.set_fresh_min(4);
                        "restart"
                    }
                };
                for w in ["alpha", "beta1", "omega", "sigma19", "here"] {
                    let a = both(&r, &q(w)).await;
                    assert!(a.moved.is_empty(), "step {stepno} ({what}): {a:?}");
                    let got: Vec<(String, u32)> =
                        a.hits.iter().map(|h| (h.path.clone(), h.line)).collect();
                    let mut want = naive(&model, w);
                    want.sort();
                    let mut got = got;
                    got.sort();
                    got.dedup();
                    want.dedup();
                    assert_eq!(got, want, "step {stepno} ({what}): {w}");
                }
            }
        });
    })
    .unwrap();
}
