//! The file listings of the unit jobs that have not ended: the store keeps one until its job ends. A listing names every
//! file of a tree, so it is the largest thing that a waiting or running job holds, and the jobs of one check share it.

use forseti::passkey::TreeFile;
use std::collections::HashMap;
use std::sync::Arc;

/// The bytes of every kept listing of this process (the memory's owner `job queue`).
static BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The bytes of the file listings of the jobs that have not ended.
#[must_use]
pub fn job_queue_bytes() -> u64 {
    BYTES.bytes()
}

struct Listing {
    files: Arc<Vec<TreeFile>>,
    _held: draugr::heap::Held,
}

/// The listings by job. One that several jobs share is counted once.
#[derive(Default)]
pub(crate) struct UnitFiles(HashMap<String, Arc<Listing>>);

impl UnitFiles {
    pub(crate) fn get(&self, job: &str) -> Option<Arc<Vec<TreeFile>>> {
        self.0.get(job).map(|l| Arc::clone(&l.files))
    }

    pub(crate) fn insert(&mut self, job: String, files: Arc<Vec<TreeFile>>) {
        let shared = self.0.values().find(|l| Arc::ptr_eq(&l.files, &files));
        let listing = shared.map(Arc::clone).unwrap_or_else(|| {
            let strings: usize = files
                .iter()
                .map(|f| f.path.capacity() + f.blob.capacity())
                .sum();
            Arc::new(Listing {
                _held: BYTES.hold(strings + files.capacity() * size_of::<TreeFile>()),
                files,
            })
        });
        self.0.insert(job, listing);
    }

    pub(crate) fn remove(&mut self, job: &str) {
        self.0.remove(job);
    }
}
