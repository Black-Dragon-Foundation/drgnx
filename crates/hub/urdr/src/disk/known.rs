//! A disk that may be gone: the registry of a [`super::Disks`] and the deadline thread hold disks like this, never a share
//! in a disk's life (the last member's leaving drops the disk).

use super::Disk;
use std::sync::{Arc, Weak};

#[derive(Clone)]
pub(super) struct Known(Weak<Disk>);

impl Known {
    pub(super) fn of(disk: &Arc<Disk>) -> Known {
        Known(Arc::downgrade(disk))
    }

    pub(super) fn upgrade(&self) -> Option<Arc<Disk>> {
        self.0.upgrade()
    }

    pub(super) fn alive(&self) -> bool {
        self.0.strong_count() > 0
    }
}
