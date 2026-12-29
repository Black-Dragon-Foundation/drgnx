//! The vectors of the chunks that agents' overlays changed (MCP plan §0 point 10, way A). They are in memory only: a
//! text of an overlay has no store row, and it goes from here when its overlay no longer holds it.
//!
//! This is the one owner. A vector is kept while some overlay path [wants](MemVectors::want) it: a path wants the keys
//! of its text now, an overlay that ends or a path that the deny list denies wants nothing, and a vector that arrives
//! after that is not stored. The bytes of the vectors have a limit; at the limit a vector is refused, and the answer
//! names its file as not ranked.
//!
//! The type has no lock and starts nothing: the search service holds it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use hrafn::cache::QuantRow;
use hrafn_embed::fingerprint::Fingerprint;

/// The key of a chunk's vector: the hash of the text that is embedded ([`hrafn::chunk::embed_text_and_key`]).
pub type Key = [u8; 32];

/// Whose overlay it is: one session's fork of one worktree.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Owner {
    pub session: String,
    pub worktree: PathBuf,
}

/// What became of a vector that [`MemVectors::put`] got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Put {
    Stored,
    /// No overlay path wants it any more.
    Unwanted,
    /// The memory limit: it is not stored.
    Full,
}

/// The bytes that a held vector costs beyond its values: its key, its scale and its map entry.
const OVERHEAD: usize = 64;

/// The bytes that ROW takes.
fn cost(row: &QuantRow) -> usize {
    row.vec.len() + OVERHEAD
}

/// The bytes of the unsaved texts and their vectors that this process keeps (the memory's owner `search overlays`).
pub(super) static OVERLAY_BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The vectors, and the paths that want them.
#[derive(Debug)]
pub struct MemVectors {
    limit: usize,
    used: usize,
    wanted: BTreeMap<(Owner, String), HashSet<(Fingerprint, Key)>>,
    stored: HashMap<(Fingerprint, Key), QuantRow>,
    /// The bytes of the last vector that did not fit.
    refused: Option<usize>,
    /// `used`, as [`OVERLAY_BYTES`] counts it.
    counted: draugr::heap::Held,
}

impl MemVectors {
    /// An empty store of at most LIMIT bytes of vectors.
    pub fn new(limit: usize) -> MemVectors {
        MemVectors {
            limit,
            used: 0,
            wanted: BTreeMap::new(),
            stored: HashMap::new(),
            refused: None,
            counted: OVERLAY_BYTES.hold(0),
        }
    }

    /// Whether a vector of the size that was last refused still does not fit.
    pub fn full(&self) -> bool {
        self.refused.is_some_and(|c| self.used + c > self.limit)
    }

    /// Whether a path wants the vector of KEY by the model FP.
    pub fn wanted(&self, fp: Fingerprint, key: &Key) -> bool {
        self.wanted.values().any(|w| w.contains(&(fp, *key)))
    }

    /// The overlays that want a vector, each once.
    pub fn owners(&self) -> Vec<Owner> {
        let mut owners: Vec<Owner> = self.wanted.keys().map(|(o, _)| o.clone()).collect();
        owners.dedup();
        owners
    }

    /// The text of OWNER's PATH now has the chunks KEYS (embedded by the model FP): the keys that have no vector here,
    /// each once. What the path wanted before and no path wants now is dropped.
    pub fn want(&mut self, owner: &Owner, path: &str, fp: Fingerprint, keys: &[Key]) -> Vec<Key> {
        let at = (owner.clone(), path.to_owned());
        if keys.is_empty() {
            self.wanted.remove(&at);
        } else {
            self.wanted
                .insert(at, keys.iter().map(|k| (fp, *k)).collect());
        }
        self.drop_unwanted();
        let mut seen = HashSet::new();
        keys.iter()
            .filter(|k| seen.insert(**k) && !self.stored.contains_key(&(fp, **k)))
            .copied()
            .collect()
    }

    /// Stores ROW, a vector of the model FP, when a path wants it and it fits.
    pub fn put(&mut self, fp: Fingerprint, row: QuantRow) -> Put {
        let at = (fp, row.key);
        if !self.wanted(fp, &row.key) {
            return Put::Unwanted;
        }
        let old = self.stored.get(&at).map_or(0, cost);
        let used = self.used - old + cost(&row);
        if used > self.limit {
            self.refused = Some(cost(&row));
            return Put::Full;
        }
        self.used = used;
        self.counted.resize(used);
        self.stored.insert(at, row);
        Put::Stored
    }

    pub fn get(&self, fp: Fingerprint, key: &Key) -> Option<&QuantRow> {
        self.stored.get(&(fp, *key))
    }

    /// Keeps only the paths for which KEEP holds: an overlay that ended, a path that left its overlay or that the deny
    /// list denies wants nothing more.
    pub fn retain(&mut self, keep: impl Fn(&Owner, &str) -> bool) {
        self.wanted.retain(|(owner, path), _| keep(owner, path));
        self.drop_unwanted();
    }

    fn drop_unwanted(&mut self) {
        let live: HashSet<&(Fingerprint, Key)> = self.wanted.values().flatten().collect();
        let used = &mut self.used;
        self.stored.retain(|at, row| {
            let kept = live.contains(at);
            if !kept {
                *used -= cost(row);
            }
            kept
        });
        self.counted.resize(self.used);
    }

    /// The bytes of the vectors held.
    pub fn used(&self) -> usize {
        self.used
    }
}

#[cfg(test)]
mod tests;
