//! What the streams, the undo and the git actions ask of the hub ([`Host`]).  The hub implements it on its front; these
//! services never name the front.  `stjorn`'s host gives the rest (the writer, the settings, the editors, the jobs).

use runstav::wire::Error;
use std::path::Path;
use std::sync::Arc;
use stjorn::host::Boxed;

/// What the edit history asks of the hub.
pub trait Host: einherjar::host::Host {
    fn bus(&self) -> &straumr::Bus;
    fn ref_watches(&self) -> &stjorn::refs::RefWatches;
    /// The hub's disks: every store joins them, so the pressure of a disk is one state for all.
    fn disks(&self) -> urdr::disk::Disks;
    /// The open index project of ROOT, for its watch events.  Narrow: this crate does not see the search service.
    fn index_project<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, Result<Arc<muninn::search::project::Project>, Error>>;
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn bus(&self) -> &straumr::Bus {
        (**self).bus()
    }
    fn ref_watches(&self) -> &stjorn::refs::RefWatches {
        (**self).ref_watches()
    }
    fn disks(&self) -> urdr::disk::Disks {
        (**self).disks()
    }
    fn index_project<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, Result<Arc<muninn::search::project::Project>, Error>> {
        (**self).index_project(root)
    }
}
