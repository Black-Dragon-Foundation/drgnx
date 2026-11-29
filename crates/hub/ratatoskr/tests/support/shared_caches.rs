//! A test process's vector caches by state directory: `Caches::shared(state)` is the one [`Caches`] of a state while
//! any test holds it. The hub itself holds its own ([`Caches::new`]); this set is only for tests that make several
//! states in one process.

use ratatoskr::search::caches::{CacheSet, Caches};
use std::path::Path;
use std::sync::{Arc, LazyLock};

static SET: LazyLock<CacheSet> = LazyLock::new(CacheSet::default);

pub trait Shared {
    fn shared(state: &Path) -> Arc<Caches>;
}

impl Shared for Caches {
    fn shared(state: &Path) -> Arc<Caches> {
        SET.of(state)
    }
}
