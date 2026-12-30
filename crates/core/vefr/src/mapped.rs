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

    /// [`Buffer::open_mapped`] for a view that only reads: a file that grows is not a changed one, and STOP ends the
    /// indexing.
    pub fn open_mapped_view(
        b: &saman::Blocking,
        path: &Path,
        stop: &saman::Cancel,
    ) -> villa::Result<Buffer> {
        let orig = Arc::new(Original::open_growing(b, path)?);
        Ok(Buffer::from_rope(Rope::from_original_until(orig, stop)?))
    }

    /// Opens the file at the absolute path `path` as a mapped base of which only the start is indexed: enough for
    /// `rows` lines. It ends with a whole line when it has a line end. Its number of lines is that of the indexed part.
    /// For a view that only reads, as
    /// [`Buffer::open_mapped_view`].
    pub fn open_mapped_head(b: &saman::Blocking, path: &Path, rows: u32) -> villa::Result<Buffer> {
        Buffer::open_mapped_part(b, path, 0, rows)
    }

    /// [`Buffer::open_mapped_head`] of the part that starts at the byte FROM, which must be the start of a line: what a
    /// view shows of a large file when it opens far from the start. The text before FROM is not in it, so its first line
    /// is not that of the file.
    pub fn open_mapped_part(
        b: &saman::Blocking,
        path: &Path,
        from: usize,
        rows: u32,
    ) -> villa::Result<Buffer> {
        let orig = Arc::new(Original::open_growing(b, path)?);
        let mut rope = Rope::paint_from(orig, from, rows)?;
        rope.end_at_a_line()?;
        Ok(Buffer::from_rope(rope))
    }

    /// Whether the file under the base was changed on disk since it was mapped.
    pub fn base_changed(&self) -> bool {
        self.rope().check().is_err()
    }
}
