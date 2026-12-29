//! What every query reads that only a change of the store moves: the lag counts, the vectors' sign bits and the
//! reference graphs (`graph.rs`), kept so a query between two index writes reads neither again. At 100,000 chunks the
//! scan of the vectors was 28 ms of each query. The vectors' sign bits outlive a write: a change is followed (new keys
//! looked up, new vectors appended), never read whole again.
//!
//! **The key of a kept value is a version, and its writer owns the version.** A store's own thread counts its commits
//! ([`urdr::Handle::version`]); a question takes the versions of the code store and of the vector cache first ([`Now`])
//! and begins its read after that. So a kept value ([`Kept`]) is never older than its key, and a value whose key a
//! question's versions have passed is a miss. The queries read on several connections, so nothing here comes from a
//! connection's own state.
//!
//! **The lock is held to take a value or to put one, never while SQL runs**: a long question by meaning keeps no other
//! question waiting. Two questions that miss at the same time make the value twice, and the newer one stays.

use crate::tree::View;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use urdr::Version;

/// The content keys of a store or a cache.
pub(crate) type Keys = HashSet<[u8; 32]>;

/// The counts of a view's lag that need a pass over the store.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Counts {
    pub chunks_total: u32,
    pub chunks_behind: u32,
    pub files_behind: u32,
    pub differing_files: Option<u32>,
}

/// The versions that a read begins after: the code store's, and the vector cache's when the read attaches one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Now {
    pub store: Version,
    pub cache: Option<Version>,
}

/// A value and the versions its read began after.
#[derive(Clone, Debug)]
pub(crate) struct Kept<T> {
    pub at: Now,
    pub value: T,
}

impl Now {
    /// Whether what was made at SELF holds all that a read at NOW has to have.
    pub fn reaches(self, now: Now) -> bool {
        self.store.reaches(now.store) && self.reaches_cache(now)
    }

    /// [`reaches`](Self::reaches) for the vector cache alone.
    pub fn reaches_cache(self, now: Now) -> bool {
        match (self.cache, now.cache) {
            (_, None) => true,
            (Some(had), Some(now)) => had.reaches(now),
            (None, Some(_)) => false,
        }
    }
}

impl<T: Clone> Kept<T> {
    /// The value, when it holds all that NOW asks for.
    pub fn for_read(&self, now: Now) -> Option<T> {
        self.at.reaches(now).then(|| self.value.clone())
    }
}

/// VALUE put in SLOT, unless a newer one is there (a read that began earlier ended later).
fn put<T>(slot: &mut Option<Kept<T>>, new: Kept<T>) {
    if slot.as_ref().is_none_or(|had| !had.at.reaches(new.at)) {
        *slot = Some(new);
    }
}

/// A model's vectors of one size: each key, and its sign bits (`BYTES` a vector, in the keys' order). About 32 bytes
/// plus a bit a dimension per vector: 8 MB for 100,000 vectors of 384 dimensions. They are read whole once; after that
/// a change is followed, not read again (Hrafn Task 37): the store's keys that came are looked up and those that went
/// are dropped (`ours`), and the cache's vectors written since (`last_used` from `mark` on) are appended.
#[derive(Clone)]
pub(crate) struct Signs {
    pub model: String,
    pub dims: usize,
    pub bytes: usize,
    /// The centre the bits were taken around (`query::centre_tag`; 0: zero): another one reads them again.
    pub centre: u64,
    pub keys: Vec<[u8; 32]>,
    pub bits: Vec<u8>,
    /// The store's embeddable keys as of the last read.
    pub ours: Arc<Keys>,
    /// The keys held here (those of `keys`).
    pub have: Keys,
    /// The cache's highest `last_used` read.
    pub mark: i64,
}

/// The bytes of the sign bits that the memos of this process keep (the memory's owner `search signs`).
static SIGN_BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The bytes of every kept sign table of this process.
#[must_use]
pub fn kept_sign_bytes() -> u64 {
    SIGN_BYTES.bytes()
}

impl Signs {
    /// The keys, the bits and the two key sets.
    fn held_bytes(&self) -> usize {
        (self.keys.len() + self.have.len() + self.ours.len()) * size_of::<[u8; 32]>()
            + self.bits.len()
    }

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

/// The kept values. Each is put with the versions of the read that made it, and one that is behind a question's versions
/// is a miss.
#[derive(Default)]
pub(crate) struct Memo {
    /// The lag of a view for a model (none: no vectors are asked for).
    counts: HashMap<(Option<String>, View), Kept<Counts>>,
    /// The sign bits, published as one value: who follows a change puts the next one in its place.
    signs: Option<Kept<Arc<Signs>>>,
    /// What [`SIGN_BYTES`] counts of `signs`.
    signs_counted: Option<draugr::heap::Held>,
    /// How often the sign bits were read whole (every vector of the cache): [`crate::query::sign_loads`].
    pub sign_loads: u64,
    pub graphs: crate::graph::Graphs,
}

impl Memo {
    /// The lag kept under KEY, when it holds all that NOW asks for.
    pub fn counts(&self, key: &(Option<String>, View), now: Now) -> Option<Counts> {
        self.counts.get(key)?.for_read(now)
    }

    /// COUNTS of KEY, read at NOW. The counts that a write of the store made old go: no question asks for them again.
    pub fn put_counts(&mut self, key: (Option<String>, View), now: Now, counts: Counts) {
        self.counts.retain(|_, k| k.at.store.reaches(now.store));
        let mut slot = self.counts.remove(&key);
        put(
            &mut slot,
            Kept {
                at: now,
                value: counts,
            },
        );
        if let Some(kept) = slot {
            self.counts.insert(key, kept);
        }
    }

    /// The sign bits as they are, whatever their versions: the caller follows what changed since.
    pub fn signs(&self) -> Option<Kept<Arc<Signs>>> {
        self.signs.clone()
    }

    pub fn put_signs(&mut self, now: Now, signs: Arc<Signs>) {
        // another model, size or centre takes the place of the one before it, whichever is newer
        if self
            .signs
            .as_ref()
            .is_some_and(|had| !had.value.is_of(&signs))
        {
            self.signs = None;
        }
        put(
            &mut self.signs,
            Kept {
                at: now,
                value: signs,
            },
        );
        let bytes = self.signs.as_ref().map_or(0, |k| k.value.held_bytes());
        match &mut self.signs_counted {
            Some(held) => held.resize(bytes),
            None => self.signs_counted = Some(SIGN_BYTES.hold(bytes)),
        }
    }
}

impl Signs {
    /// Whether these are bits of the same model, size and centre as OTHER's.
    fn is_of(&self, other: &Signs) -> bool {
        (&self.model, self.dims, self.bytes, self.centre)
            == (&other.model, other.dims, other.bytes, other.centre)
    }
}

pub(crate) type Shared = Arc<Mutex<Memo>>;

pub(crate) fn lock(m: &Shared) -> MutexGuard<'_, Memo> {
    saman::lock(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(store: u64, cache: Option<u64>) -> Now {
        Now {
            store: Version::of(1, store),
            cache: cache.map(|n| Version::of(2, n)),
        }
    }

    fn counts(n: u32) -> Counts {
        Counts {
            chunks_total: n,
            ..Counts::default()
        }
    }

    // [D] pure: a kept count is a miss after a write of either store, and a late read never puts an older one back
    #[test]
    fn a_kept_count_is_a_miss_after_each_write() {
        let key = (Some("m".to_owned()), View::Base);
        let mut m = Memo::default();
        m.put_counts(key.clone(), at(5, Some(3)), counts(10));
        assert_eq!(m.counts(&key, at(5, Some(3))), Some(counts(10)));
        assert_eq!(
            m.counts(&key, at(4, Some(3))),
            Some(counts(10)),
            "a question that began before has a newer value"
        );
        assert_eq!(
            m.counts(&key, at(6, Some(3))),
            None,
            "the store was written"
        );
        assert_eq!(m.counts(&key, at(5, Some(4))), None, "a vector came");
        m.put_counts(key.clone(), at(6, Some(4)), counts(11));
        m.put_counts(key.clone(), at(5, Some(4)), counts(10));
        assert_eq!(
            m.counts(&key, at(6, Some(4))),
            Some(counts(11)),
            "a read that began earlier and ended later puts nothing back"
        );
    }

    // [D] pure: the versions of two opens of one file say nothing about each other
    #[test]
    fn the_versions_of_another_open_are_a_miss() {
        let key = (None, View::Base);
        let mut m = Memo::default();
        m.put_counts(key.clone(), at(5, None), counts(10));
        let again = Now {
            store: Version::of(9, 1),
            cache: None,
        };
        assert_eq!(m.counts(&key, again), None);
    }

    // [D] pure: the sign bits say their bytes, and say none when the memo goes
    #[test]
    fn the_signs_say_their_bytes() {
        let mut signs = Signs {
            model: "m".to_owned(),
            dims: 1024,
            bytes: 128,
            centre: 0,
            keys: Vec::new(),
            bits: Vec::new(),
            ours: Arc::default(),
            have: Keys::default(),
            mark: 0,
        };
        for i in 0..1_000u32 {
            let mut key = [0; 32];
            key[..4].copy_from_slice(&i.to_le_bytes());
            signs.push(key, &[0; 128]);
        }
        let before = kept_sign_bytes();
        let mut m = Memo::default();
        m.put_signs(at(5, None), Arc::new(signs));
        // 128,000 bytes of bits, and the keys in their two lists
        assert_eq!(kept_sign_bytes() - before, 128_000 + 2_000 * 32);
        drop(m);
        assert_eq!(kept_sign_bytes(), before);
    }
}
