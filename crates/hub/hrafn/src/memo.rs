//! What every query reads that only a change of the store moves: the lag counts, the vectors' sign bits and the
//! reference graphs (`graph.rs`). Kept for
//! one store generation (the store thread's own changes and other connections' commits), so a query between two index
//! writes reads neither again. At 100,000 chunks the lag probes were 38 ms and the scan of the vectors 28 ms of each
//! query. The vectors' sign bits outlive a generation: a change is followed (new keys looked up, new vectors appended),
//! never read whole again.

use crate::tree::View;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

/// The counts of a view's lag that need a pass over the store.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Counts {
    pub chunks_total: u32,
    pub chunks_behind: u32,
    pub files_behind: u32,
    pub differing_files: Option<u32>,
}

/// A model's vectors of one size: each key, and its sign bits (`BYTES` a vector, in the keys' order). About 32 bytes
/// plus a bit a dimension per vector: 8 MB for 100,000 vectors of 384 dimensions. They are read whole once; after that
/// a change is followed, not read again (Hrafn Task 37): the store's keys that came are looked up and those that went
/// are dropped (`ours`), and the cache's vectors written since (`last_used` past `mark`) are appended.
pub(crate) struct Signs {
    pub model: String,
    pub dims: usize,
    pub bytes: usize,
    /// The centre the bits were taken around (`query::centre_tag`; 0: zero): another one reads them again.
    pub centre: u64,
    pub keys: Vec<[u8; 32]>,
    pub bits: Vec<u8>,
    /// The store's embeddable keys as of the last read.
    pub ours: HashSet<[u8; 32]>,
    /// The keys held here (those of `keys`).
    pub have: HashSet<[u8; 32]>,
    /// The cache's highest `last_used` read.
    pub mark: i64,
}

impl Signs {
    pub fn get(&self, i: usize) -> &[u8] {
        &self.bits[i * self.bytes..(i + 1) * self.bytes]
    }

    /// KEY's sign bits (BITS, `bytes` of them) added at the end.
    pub fn push(&mut self, key: [u8; 32], bits: &[u8]) {
        if self.have.insert(key) {
            self.keys.push(key);
            self.bits.extend_from_slice(&bits[..self.bytes]);
        }
    }

    /// The keys that are no longer the store's dropped (the rest keep their order).
    pub fn keep_ours(&mut self) {
        if self.have.iter().all(|k| self.ours.contains(k)) {
            return;
        }
        let (keys, bits) = (
            std::mem::take(&mut self.keys),
            std::mem::take(&mut self.bits),
        );
        self.have.clear();
        for (i, key) in keys.into_iter().enumerate() {
            if self.ours.contains(&key) {
                self.have.insert(key);
                self.keys.push(key);
                self.bits
                    .extend_from_slice(&bits[i * self.bytes..(i + 1) * self.bytes]);
            }
        }
    }
}

/// What moved since the sign bits were last brought up to date.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Behind {
    /// The store was written: its keys may have come or gone.
    pub store: bool,
    /// The cache's writer committed: vectors may have come.
    pub cache: bool,
}

#[derive(Default)]
pub(crate) struct Memo {
    generation: Option<(u64, i64)>,
    /// The attached vector cache's file and its `data_version` (`store::ensure_vc`).
    vectors: Option<Option<(String, i64)>>,
    pub lag: HashMap<(Option<String>, View), Counts>,
    pub signs: Option<Signs>,
    /// What the sign bits have not followed yet.
    pub behind: Behind,
    /// How often the sign bits were read whole (every vector of the cache): [`crate::query::sign_loads`].
    pub sign_loads: u64,
    pub graphs: crate::graph::Graphs,
}

impl Memo {
    /// The memo as of the store's state now: emptied when anything was written since it was filled. The lag goes too
    /// when another cache is attached or the cache's writer committed; the graphs, which read no vector, stay then. The
    /// sign bits are kept and marked [`Behind`] (the query follows the change), unless another cache file is attached.
    pub fn at(&mut self, c: &Connection) -> rusqlite::Result<&mut Memo> {
        let now = Some(generation(c)?);
        let vectors = Some(attached(c)?);
        if self.generation != now {
            self.lag.clear();
            self.graphs.clear();
            self.behind.store = true;
            self.generation = now;
        }
        if self.vectors != vectors {
            self.lag.clear();
            let file = |v: &Option<Option<(String, i64)>>| v.clone().flatten().map(|(f, _)| f);
            if file(&self.vectors) == file(&vectors) {
                self.behind.cache = true;
            } else {
                self.signs = None;
            }
        }
        self.vectors = vectors;
        Ok(self)
    }
}

/// The store's generation: the changes this connection made (every write runs on the store thread's one connection) and
/// SQLite's `data_version`, which moves when another connection commits.
pub(crate) fn generation(c: &Connection) -> rusqlite::Result<(u64, i64)> {
    Ok((
        c.total_changes(),
        c.query_row("pragma data_version", [], |r| r.get(0))?,
    ))
}

/// The vector cache attached as `vc` (its file) and its `data_version`, which moves with every commit of its writer
/// (another process's connection); none when nothing is attached.
fn attached(c: &Connection) -> rusqlite::Result<Option<(String, i64)>> {
    let mut st = c.prepare("pragma database_list")?;
    let file: Option<String> = st
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .filter_map(Result::ok)
        .find(|(name, _)| name == "vc")
        .map(|(_, f)| f);
    match file {
        None => Ok(None),
        Some(f) => Ok(Some((
            f,
            c.query_row("pragma vc.data_version", [], |r| r.get(0))?,
        ))),
    }
}

pub(crate) type Shared = Arc<Mutex<Memo>>;

pub(crate) fn lock(m: &Shared) -> MutexGuard<'_, Memo> {
    saman::lock(m)
}
