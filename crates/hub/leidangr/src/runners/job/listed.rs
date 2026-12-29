//! The artifact list of an ended job: packed, and one pack for every job that used the same list.
//! A live job shares its list as it is (`Arc`). When the job ends, its list is packed here and the list goes with the last
//! live job that holds it. A read of an ended job unpacks it again: jobs.db has the same list in `job_blob`, and this is
//! the copy that the job's owner thread can read with no file.

use forseti::ArtifactUse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

/// The level of the packing: the fastest one, as a load packs every list.
const LEVEL: i32 = 1;

/// The bytes of every packed list of this process (the memory's owner `artifact lists`).
static BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The bytes of the artifact lists that ended jobs hold.
#[must_use]
pub fn artifact_list_bytes() -> u64 {
    BYTES.bytes()
}

/// The list of an ended job.
#[derive(Clone, Debug)]
pub(crate) enum List {
    Empty,
    Packed(Arc<Pack>),
    /// A list that could not be packed stays as it is.
    Whole(Arc<Vec<ArtifactUse>>),
}

pub(crate) struct Pack {
    bytes: Box<[u8]>,
    /// The list that was made from these bytes last, while somebody holds it: a read shares it, and holds nothing.
    open: Mutex<Weak<Vec<ArtifactUse>>>,
    _held: draugr::heap::Held,
}

impl std::fmt::Debug for Pack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pack({} bytes)", self.bytes.len())
    }
}

impl List {
    /// The list: the one that somebody holds, else unpacked. None: it can't be read back, which is said in the log.
    pub(crate) fn open(&self) -> Option<Arc<Vec<ArtifactUse>>> {
        match self {
            List::Empty => Some(Arc::default()),
            List::Whole(l) => Some(Arc::clone(l)),
            List::Packed(p) => {
                let mut open = saman::lock(&p.open);
                if let Some(l) = open.upgrade() {
                    return Some(l);
                }
                let read = zstd::stream::decode_all(&p.bytes[..])
                    .map_err(|e| e.to_string())
                    .and_then(|b| {
                        serde_json::from_slice::<Vec<ArtifactUse>>(&b).map_err(|e| e.to_string())
                    });
                match read {
                    Ok(l) => {
                        let l = Arc::new(l);
                        *open = Arc::downgrade(&l);
                        Some(l)
                    }
                    Err(e) => {
                        tracing::error!("runners: a packed artifact list does not read: {e}");
                        None
                    }
                }
            }
        }
    }
}

/// The packs of the lists of a job store's ended jobs: equal lists are one pack. It holds none of them.
#[derive(Default)]
pub(crate) struct Shelf {
    /// By the address of a list that somebody holds: the jobs of one check share their list, and it is packed once.
    by_list: HashMap<usize, (Weak<Vec<ArtifactUse>>, Weak<Pack>)>,
    /// By the digest of its JSON: equal lists of two checks are one pack.
    by_digest: HashMap<String, Weak<Pack>>,
}

impl Shelf {
    pub(crate) fn keep(&mut self, list: Arc<Vec<ArtifactUse>>) -> List {
        if list.is_empty() {
            return List::Empty;
        }
        let at = Arc::as_ptr(&list) as usize;
        if let Some((of, pack)) = self.by_list.get(&at)
            && of.upgrade().is_some()
            && let Some(pack) = pack.upgrade()
        {
            return List::Packed(pack);
        }
        let json = match serde_json::to_vec(&*list) {
            Ok(json) => json,
            Err(e) => {
                tracing::warn!("runners: an artifact list is not packed: {e}");
                return List::Whole(list);
            }
        };
        let digest = super::blobs::digest_of(&json);
        let pack = match self.by_digest.get(&digest).and_then(Weak::upgrade) {
            Some(pack) => pack,
            None => {
                let bytes = match zstd::bulk::compress(&json, LEVEL) {
                    Ok(bytes) => bytes.into_boxed_slice(),
                    Err(e) => {
                        tracing::warn!("runners: an artifact list is not packed: {e}");
                        return List::Whole(list);
                    }
                };
                let pack = Arc::new(Pack {
                    open: Mutex::new(Arc::downgrade(&list)),
                    _held: BYTES.hold(bytes.len()),
                    bytes,
                });
                self.by_digest.insert(digest, Arc::downgrade(&pack));
                pack
            }
        };
        self.by_list
            .insert(at, (Arc::downgrade(&list), Arc::downgrade(&pack)));
        List::Packed(pack)
    }

    /// Entries of packs that are gone go (after a prune).
    pub(crate) fn sweep(&mut self) {
        self.by_list
            .retain(|_, (l, p)| l.strong_count() > 0 && p.strong_count() > 0);
        self.by_digest.retain(|_, p| p.strong_count() > 0);
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D): lists as values; no file, no clock.
    use super::*;
    use serde_json::json;

    fn list(n: usize, tag: &str) -> Arc<Vec<ArtifactUse>> {
        Arc::new(
            (0..n)
                .map(|i| {
                    serde_json::from_value(json!({
                        "name": format!("{tag}-{i}"), "kind": "image", "use_": "image",
                        "key": format!("{i:064}"),
                    }))
                    .unwrap()
                })
                .collect(),
        )
    }

    #[test]
    fn equal_lists_are_one_pack_and_give_the_same_list_back() {
        let mut shelf = Shelf::default();
        let a = list(50, "a");
        let want = (*a).clone();
        let (one, two) = (shelf.keep(Arc::clone(&a)), shelf.keep(list(50, "a")));
        let (List::Packed(p), List::Packed(q)) = (&one, &two) else {
            panic!("{one:?} {two:?}");
        };
        assert!(Arc::ptr_eq(p, q), "one pack for equal lists");
        // while somebody holds the list, a read is that list
        assert!(Arc::ptr_eq(&one.open().unwrap(), &a));
        drop(a);
        let read = two.open().unwrap();
        assert_eq!(*read, want);
        assert!(
            Arc::ptr_eq(&read, &one.open().unwrap()),
            "one unpack while held"
        );
        assert!(artifact_list_bytes() > 0);
        drop((read, one, two));
        shelf.sweep();
        assert_eq!(artifact_list_bytes(), 0, "a pack goes with its last job");
        assert!(shelf.by_list.is_empty() && shelf.by_digest.is_empty());
    }

    #[test]
    fn other_lists_are_other_packs_and_no_list_is_packed_twice() {
        let mut shelf = Shelf::default();
        let (a, b) = (list(3, "a"), list(3, "b"));
        let (one, two) = (shelf.keep(a), shelf.keep(b));
        let (List::Packed(p), List::Packed(q)) = (&one, &two) else {
            panic!("{one:?} {two:?}");
        };
        assert!(!Arc::ptr_eq(p, q));
        assert!(matches!(shelf.keep(Arc::default()), List::Empty));
    }
}
