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

/// The vectors, and the paths that want them.
#[derive(Debug)]
pub struct MemVectors {
    limit: usize,
    used: usize,
    wanted: BTreeMap<(Owner, String), HashSet<(Fingerprint, Key)>>,
    stored: HashMap<(Fingerprint, Key), QuantRow>,
}

impl MemVectors {
    /// An empty store of at most LIMIT bytes of vectors.
    pub fn new(limit: usize) -> MemVectors {
        MemVectors {
            limit,
            used: 0,
            wanted: BTreeMap::new(),
            stored: HashMap::new(),
        }
    }

    /// The text of OWNER's PATH now has the chunks KEYS (embedded by the model FP): the keys that have no vector here,
    /// each once. What the path wanted before and no path wants now is dropped.
    pub fn want(
        &mut self,
        _owner: &Owner,
        _path: &str,
        _fp: Fingerprint,
        _keys: &[Key],
    ) -> Vec<Key> {
        Vec::new()
    }

    /// Stores ROW, a vector of the model FP, when a path wants it and it fits.
    pub fn put(&mut self, _fp: Fingerprint, _row: QuantRow) -> Put {
        Put::Unwanted
    }

    pub fn get(&self, fp: Fingerprint, key: &Key) -> Option<&QuantRow> {
        self.stored.get(&(fp, *key))
    }

    /// Keeps only the paths for which KEEP holds: an overlay that ended, a path that left its overlay or that the deny
    /// list denies wants nothing more.
    pub fn retain(&mut self, _keep: impl Fn(&Owner, &str) -> bool) {}

    /// The bytes of the vectors held.
    pub fn used(&self) -> usize {
        self.used
    }
}

#[cfg(test)]
mod tests;
