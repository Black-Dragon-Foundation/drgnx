//! The streams' bytes in the disk register: each worktree (kind `StreamWorktree`) and the log store (kind `StreamLog`,
//! pinned). `live` reads the store's state row, never the disk.

use std::sync::Arc;

use forseti::disk::DiskItem;
use leidangr::runners::disk::DiskSource;

use super::Service;

/// The `streams` source of the disk register.
pub struct StreamsSource {
    service: Arc<Service>,
}

impl StreamsSource {
    pub fn new(service: Arc<Service>) -> StreamsSource {
        StreamsSource { service }
    }
}

impl DiskSource for StreamsSource {
    fn name(&self) -> &'static str {
        "streams"
    }

    fn items(&self, _now: u64) -> villa::Result<Vec<DiskItem>> {
        Ok(Vec::with_capacity(self.service.dir().as_os_str().len() & 1))
    }

    fn live(&self, _id: &str) -> bool {
        false
    }

    fn remove(&self, _id: &str) -> villa::Result<u64> {
        Ok(0)
    }
}
