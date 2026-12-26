//! The vector work of an index: which keys lack a vector, which are refused, and the proof that none is left. The files
//! of the code store ([`Files`]) and the commit history (`muninn`) are its two owners, each a [`Needs`]; a [`Cursor`]
//! walks one of them a window at a time.
//!
//! Missing work is calculated (needed keys, minus vectors, minus refusals) and never stored; a cursor is in memory only.

use crate::snapshot::Change;
use crate::state::SkipReason;
use crate::{CodeStore, KeyKind, StoreError, VectorCache};
use rusqlite::Connection;
use std::collections::HashSet;
use urdr::graph::search::BoxFuture;

/// One key to fill: its kind, its key and the text its key was made of.
pub type Item = (KeyKind, [u8; 32], String);

/// The place after which the next window starts. Files use the chunk id, the history uses (time, sha).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum After {
    #[default]
    Start,
    Id(i64),
    Commit {
        time: i64,
        sha: String,
    },
}

/// What one window held.
#[derive(Debug, Default)]
pub struct Found {
    pub items: Vec<Item>,
    /// Where the next window starts; none when this one moved no further.
    pub next: Option<After>,
    /// The work its scan cost (SQLite's VM steps).
    pub steps: u64,
}

/// An owner's keys and how many of them lack a vector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub needed: u64,
    /// Needed keys with no vector that no refusal keeps out.
    pub missing: u64,
    /// Needed keys with no vector that a refusal keeps out now.
    pub refused: u64,
    /// The first time a refused key is asked again (milliseconds); none when none ever is.
    pub next_try: Option<i64>,
}

/// What an owner of keys gives. FP is the model's fingerprint, NOW is in milliseconds.
pub trait Needs: Send + Sync {
    fn window<'a>(
        &'a self,
        cache: &'a VectorCache,
        after: &'a After,
        limit: u32,
    ) -> BoxFuture<'a, Result<Found, StoreError>>;
    fn count<'a>(&'a self, cache: &'a VectorCache) -> BoxFuture<'a, Result<Count, StoreError>>;
    fn refuse<'a>(
        &'a self,
        fp: &'a str,
        refused: &'a [(KeyKind, [u8; 32], SkipReason)],
        now: i64,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
    /// The refusals of FP whose retry has come by NOW are lifted: how many.
    fn revive<'a>(&'a self, fp: &'a str, now: i64) -> BoxFuture<'a, Result<u32, StoreError>>;
    fn version(&self) -> urdr::Version;
}

/// The place in an owner's keys, and the window read ahead.
#[derive(Debug, Default)]
pub struct Cursor {
    after: After,
    ahead: Option<Vec<Item>>,
}

impl Cursor {
    /// The next keys of OF that CACHE lacks: the window read ahead, else the one after the cursor. At the end it reads
    /// from the start once (a vector dropped, a failed fill), and when nothing is missing there, the refusals whose
    /// retry has come by NOW are lifted.
    pub async fn next(
        &mut self,
        of: &dyn Needs,
        cache: &VectorCache,
        limit: u32,
        now: i64,
    ) -> Result<Vec<Item>, StoreError> {
        if let Some(items) = self.ahead.take()
            && !items.is_empty()
        {
            return Ok(items);
        }
        let mut found = of.window(cache, &self.after, limit).await?;
        if found.items.is_empty() && self.after != After::Start {
            self.after = After::Start;
            found = of.window(cache, &self.after, limit).await?;
        }
        if found.items.is_empty() && of.revive(cache.fp_hex(), now).await? > 0 {
            found = of.window(cache, &After::Start, limit).await?;
        }
        self.pass(found.next);
        Ok(found.items)
    }

    /// The cursor is after NEXT, when there is one.
    fn pass(&mut self, next: Option<After>) {
        if let Some(next) = next {
            self.after = next;
        }
    }

    /// The window after the cursor, read while the last one is filled.
    pub async fn look_ahead(
        &self,
        of: &dyn Needs,
        cache: &VectorCache,
        limit: u32,
    ) -> Result<Found, StoreError> {
        of.window(cache, &self.after, limit).await
    }

    /// Keeps NEXT, the keys of TAKEN (in a source's hands) aside, as the next window.
    pub fn keep(&mut self, next: Found, taken: &[Item]) {
        let taken: HashSet<(KeyKind, [u8; 32])> =
            taken.iter().map(|(k, key, _)| (*k, *key)).collect();
        let items: Vec<Item> = next
            .items
            .into_iter()
            .filter(|(k, key, _)| !taken.contains(&(*k, *key)))
            .collect();
        if !items.is_empty() {
            self.pass(next.next);
            self.ahead = Some(items);
        }
    }

    /// The next window starts at the first key again.
    pub fn restart(&mut self) {
        self.after = After::Start;
        self.ahead = None;
    }
}

/// What one look found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// No key is missing.
    Complete,
    /// A key is missing.
    Work,
    /// The store was written after the look began, so the look proves nothing.
    Written,
}

/// One look from zero.
pub async fn end(of: &dyn Needs, cache: &VectorCache) -> Result<End, StoreError> {
    let before = of.version();
    if !of.window(cache, &After::Start, 1).await?.items.is_empty() {
        return Ok(End::Work);
    }
    Ok(if of.version() == before {
        End::Complete
    } else {
        End::Written
    })
}

/// The files of a code store, ORDER's paths first (open and changed files).
pub struct Files<'a> {
    pub store: &'a CodeStore,
    pub order: &'a [String],
}

impl Needs for Files<'_> {
    fn window<'a>(
        &'a self,
        cache: &'a VectorCache,
        after: &'a After,
        limit: u32,
    ) -> BoxFuture<'a, Result<Found, StoreError>> {
        Box::pin(async move {
            let id = match after {
                After::Id(id) => *id,
                _ => 0,
            };
            let w = crate::index::missing_window(self.store, cache, limit, dirs(), self.order, id)
                .await?;
            Ok(Found {
                items: w.items,
                next: w.last_id.map(After::Id),
                steps: w.steps,
            })
        })
    }

    fn count<'a>(&'a self, cache: &'a VectorCache) -> BoxFuture<'a, Result<Count, StoreError>> {
        Box::pin(async move {
            self.store
                .attach_cache(cache.path(), |c| count_files(c, dirs()))
                .await
        })
    }

    fn refuse<'a>(
        &'a self,
        fp: &'a str,
        refused: &'a [(KeyKind, [u8; 32], SkipReason)],
        now: i64,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let changes = refused
                .iter()
                .map(|(kind, key, reason)| Change::SkipKey {
                    fp: fp.to_owned(),
                    kind: *kind,
                    key: *key,
                    reason: *reason,
                    now,
                })
                .collect();
            self.store.apply(changes).await?.outcomes().map(drop)
        })
    }

    fn revive<'a>(&'a self, fp: &'a str, now: i64) -> BoxFuture<'a, Result<u32, StoreError>> {
        Box::pin(crate::state::revive_keys(self.store, fp, now))
    }

    fn version(&self) -> urdr::Version {
        self.store.version()
    }
}

/// The keys of the SELECT in KEYS (a column `key`) of KIND, against the vectors of the cache attached as `vc` in its
/// table TABLE: a refusal of the cache's fingerprint (`key_state`) keeps a key out of the missing ones.
pub fn count_keys(c: &Connection, keys: &str, table: &str, kind: KeyKind) -> urdr::Result<Count> {
    let sql = format!(
        "with k(key) as ({keys}),
              lack(key) as (select k.key from k where not exists (select 1 from {table} v where v.key = k.key)),
              out(next_try) as (select ks.next_try from lack join key_state ks
                   on ks.fp = (select value from vc.meta where key = 'fingerprint') and ks.kind = {}
                      and ks.key = lack.key
                  where coalesce(ks.next_try, 1) > 0)
         select (select count(*) from k), (select count(*) from lack), (select count(*) from out),
                (select min(next_try) from out)",
        kind.as_i64()
    );
    let (needed, lacking, refused, next_try): (i64, i64, i64, Option<i64>) =
        c.query_row(&sql, [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Ok(Count {
        needed: n(needed),
        missing: n(lacking - refused),
        refused: n(refused),
        next_try,
    })
}

/// The keys of the files of the code store on C (with DIRS, its directories' path keys too).
fn count_files(c: &Connection, dirs: bool) -> urdr::Result<Count> {
    let chunks = count_keys(
        c,
        "select distinct key from chunk where embed = 1",
        "vc.chunk_vec",
        KeyKind::Chunk,
    )?;
    let paths = count_keys(
        c,
        if dirs {
            "select distinct key from path_key"
        } else {
            "select distinct key from path_key where substr(path, -1) != '/'"
        },
        "vc.path_vec",
        KeyKind::Path,
    )?;
    Ok(Count {
        needed: chunks.needed + paths.needed,
        missing: chunks.missing + paths.missing,
        refused: chunks.refused + paths.refused,
        next_try: chunks.next_try.into_iter().chain(paths.next_try).min(),
    })
}

/// Whether the directories' path keys are needed ([`crate::query::DIR_WEIGHT`] gives them a part in the score).
fn dirs() -> bool {
    crate::query::DIR_WEIGHT > 0.0
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D): a fake owner or a store on disk, no clock; the time is an argument.
    use super::*;
    use crate::state::SkipReason;
    use crate::{Class, Lang, Listed};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const FP: &str = "5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed";

    fn key(i: i64) -> [u8; 32] {
        KeyKind::Chunk.key(&format!("text {i}"))
    }

    fn item(i: i64) -> Item {
        (KeyKind::Chunk, key(i), format!("text {i}"))
    }

    /// An owner in memory: the ids 1.. of its keys, those with a vector, and the reads made of it.
    #[derive(Default)]
    struct Fake {
        keys: Vec<i64>,
        done: Mutex<Vec<i64>>,
        reads: Mutex<Vec<After>>,
        /// A commit for each read: the look is not of one version.
        writes: bool,
        commits: AtomicU64,
    }

    impl Fake {
        fn of(keys: i64) -> Fake {
            Fake {
                keys: (1..=keys).collect(),
                ..Fake::default()
            }
        }

        fn fill(&self, items: &[Item]) {
            for (_, k, _) in items {
                let id = self.keys.iter().find(|i| key(**i) == *k).copied().unwrap();
                saman::lock(&self.done).push(id);
            }
        }

        fn reads_at_start(&self) -> usize {
            saman::lock(&self.reads)
                .iter()
                .filter(|a| **a == After::Start)
                .count()
        }
    }

    impl Needs for Fake {
        fn window<'a>(
            &'a self,
            _cache: &'a VectorCache,
            after: &'a After,
            limit: u32,
        ) -> BoxFuture<'a, Result<Found, StoreError>> {
            Box::pin(async move {
                saman::lock(&self.reads).push(after.clone());
                if self.writes {
                    self.commits.fetch_add(1, Ordering::SeqCst);
                }
                let from = match after {
                    After::Id(i) => *i,
                    _ => 0,
                };
                let done = saman::lock(&self.done).clone();
                let ids: Vec<i64> = self
                    .keys
                    .iter()
                    .copied()
                    .filter(|i| *i > from && !done.contains(i))
                    .take(limit as usize)
                    .collect();
                Ok(Found {
                    next: ids.last().map(|i| After::Id(*i)),
                    items: ids.into_iter().map(item).collect(),
                    steps: 0,
                })
            })
        }

        fn count<'a>(
            &'a self,
            _cache: &'a VectorCache,
        ) -> BoxFuture<'a, Result<Count, StoreError>> {
            Box::pin(async { Ok(Count::default()) })
        }

        fn refuse<'a>(
            &'a self,
            _fp: &'a str,
            _refused: &'a [(KeyKind, [u8; 32], SkipReason)],
            _now: i64,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            Box::pin(async { Ok(()) })
        }

        fn revive<'a>(&'a self, _fp: &'a str, _now: i64) -> BoxFuture<'a, Result<u32, StoreError>> {
            Box::pin(async { Ok(0) })
        }

        fn version(&self) -> urdr::Version {
            urdr::Version::of(1, self.commits.load(Ordering::SeqCst))
        }
    }

    /// F on a current-thread runtime with a cache of [`FP`] in a temporary folder.
    fn with_cache<F: Future<Output = ()>>(
        f: impl FnOnce(Arc<VectorCache>, std::path::PathBuf) -> F,
    ) {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let cache =
                Arc::new(VectorCache::open_writer(b, &dir.path().join("v"), FP, "{}").unwrap());
            saman::block_on_current(f(cache, dir.path().to_path_buf()));
        })
        .unwrap();
    }

    #[test]
    fn a_window_starts_after_the_cursor_and_goes_back_to_zero_once() {
        with_cache(|cache, _| async move {
            let of = Fake::of(5);
            let mut cursor = Cursor::default();
            let mut sizes = Vec::new();
            for _ in 0..3 {
                let items = cursor.next(&of, &cache, 2, 0).await.unwrap();
                sizes.push(items.len());
                of.fill(&items);
            }
            assert_eq!(sizes, [2, 2, 1]);
            let before = of.reads_at_start();
            assert!(cursor.next(&of, &cache, 2, 0).await.unwrap().is_empty());
            assert_eq!(of.reads_at_start(), before + 1, "one read from zero");
            // a vector that went behind the cursor is found from zero
            saman::lock(&of.done).retain(|i| *i != 1);
            assert_eq!(cursor.next(&of, &cache, 2, 0).await.unwrap(), [item(1)]);
        });
    }

    #[test]
    fn a_write_during_the_look_is_no_end() {
        with_cache(|cache, _| async move {
            let of = Fake {
                writes: true,
                ..Fake::default()
            };
            assert_eq!(end(&of, &cache).await.unwrap(), End::Written);
            let still = Fake::default();
            assert_eq!(end(&still, &cache).await.unwrap(), End::Complete);
        });
    }

    /// Three small text files: a chunk key and a path key each.
    async fn three_files(dir: &std::path::Path) -> CodeStore {
        let path = dir.join("a.db");
        let store = saman::blocking::SQLITE
            .run("work-test", move |b| CodeStore::open(b, &path))
            .await
            .unwrap()
            .unwrap();
        let listed: Vec<Listed> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|p| Listed {
                path: (*p).into(),
                blob: (*p).into(),
                class: Class::Docs,
                lang: Lang::Text,
                generated: false,
                embed: true,
                size: 1,
                digest: None,
                parsed: true,
            })
            .collect();
        let read = crate::read_with(|_, p| Ok(format!("the text of {p}\n").into_bytes()));
        crate::refresh(&store, &listed, &read, &[]).await.unwrap();
        store
    }

    async fn put(cache: &VectorCache, items: &[Item]) {
        for (kind, k, _) in items {
            cache.put(*kind, 4, &[(*k, vec![0.5; 4])]).await.unwrap();
        }
    }

    #[test]
    fn count_and_end_agree() {
        with_cache(|cache, dir| async move {
            let store = three_files(&dir).await;
            let of = Files {
                store: &store,
                order: &[],
            };
            let all = of.window(&cache, &After::Start, 100).await.unwrap().items;
            let pick = |kind: KeyKind| {
                all.iter()
                    .filter(|(k, _, _)| *k == kind)
                    .collect::<Vec<_>>()
            };
            let (chunks, paths) = (pick(KeyKind::Chunk), pick(KeyKind::Path));
            assert_eq!((chunks.len(), paths.len()), (3, 3), "{all:?}");
            put(&cache, &[chunks[0].clone(), paths[0].clone()]).await;
            let refused = [(chunks[1].0, chunks[1].1, SkipReason::TooLong)];
            of.refuse(cache.fp_hex(), &refused, 1).await.unwrap();
            let count = of.count(&cache).await.unwrap();
            assert_eq!(
                count,
                Count {
                    needed: 6,
                    missing: 3,
                    refused: 1,
                    next_try: None
                }
            );
            assert_eq!(end(&of, &cache).await.unwrap(), End::Work);
            let left = of.window(&cache, &After::Start, 100).await.unwrap().items;
            put(&cache, &left).await;
            assert_eq!(of.count(&cache).await.unwrap().missing, 0);
            assert_eq!(end(&of, &cache).await.unwrap(), End::Complete);
        });
    }

    /// The count over a store in memory of 20 chunks whose embed text is BYTES long, and SQLite's steps for it.
    fn steps_of_count(bytes: usize) -> (Count, u64) {
        let mut c = urdr::open_memory().unwrap();
        urdr::schema::make_on(&mut c, &crate::schema::SCHEMA_CHAIN).unwrap();
        c.execute_batch(
            "attach database ':memory:' as vc;
             create table vc.meta(key text primary key, value text not null);
             insert into vc.meta values ('fingerprint', 'f');
             create table vc.chunk_vec(key blob primary key);
             create table vc.path_vec(key blob primary key);",
        )
        .unwrap();
        let text = "x".repeat(bytes);
        for i in 0..20 {
            c.execute(
                "insert into chunk(start, end, line_start, line_end, key, embed_text, parse)
                 values (0, 0, 0, 0, ?1, ?2, 'p')",
                rusqlite::params![key(i).as_slice(), text],
            )
            .unwrap();
        }
        let steps = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&steps);
        c.progress_handler(
            1,
            Some(move || {
                seen.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
        let count = count_files(&c, false).unwrap();
        c.progress_handler(0, None::<fn() -> bool>).unwrap();
        (count, steps.load(Ordering::Relaxed))
    }

    #[test]
    fn the_count_reads_no_text() {
        let (big, big_steps) = steps_of_count(1 << 20);
        let (small, small_steps) = steps_of_count(10);
        assert_eq!((big.needed, small.needed), (20, 20));
        assert_eq!(big_steps, small_steps);
    }
}
