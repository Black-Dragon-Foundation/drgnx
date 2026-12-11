//! Huge files: the file is mapped read-only (`memmap2`, opened through eitri) and the rope's chunks borrow it, so the
//! base takes no RAM; edits are owned chunks over it. A truncation or a rewrite of the file under the map is a
//! `Conflict` (see `original.rs`), never a crash.

use std::path::Path;
use std::sync::Arc;

use crate::buffer::Buffer;
use crate::original::Original;
use crate::rope::Rope;

impl Buffer {
    /// Opens the regular file at the absolute path `path` as a mapped base. The base stays mapped.
    pub fn open_mapped(b: &saman::Blocking, path: &Path) -> villa::Result<Buffer> {
        let orig = Arc::new(Original::open(b, path)?);
        Ok(Buffer::from_rope(Rope::from_original(orig)?))
    }

    /// Whether the file under the base was changed on disk since it was mapped.
    pub fn base_changed(&self) -> bool {
        self.rope().check().is_err()
    }
}
