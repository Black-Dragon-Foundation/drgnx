//! Man pages in roff, from the table.

use std::path::{Path, PathBuf};

use crate::Table;

/// The pages of T: the file name (`ratatoskr.1`, `ratatoskr-jobs.1`) and the roff text.
pub fn pages(_t: &Table) -> Vec<(String, String)> {
    Vec::new()
}

/// Write the pages of T into OUT; the paths written.
pub fn man(_t: &Table, _out: &Path) -> villa::Result<Vec<PathBuf>> {
    Ok(Vec::new())
}
