//! A stream's files written to a folder.

use std::path::Path;

use skra::{StreamId, Version};
use spor::Store;

/// What a materialise did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    /// Files written (those whose bytes differed).
    pub files: u32,
    /// Files removed (documents the stream removed).
    pub removed: u32,
    /// The stream's version the folder holds now.
    pub at: Version,
}

/// Writes the files of stream `s` under `root`: only those whose bytes differ.
pub fn materialise(_st: &mut Store, _s: StreamId, _root: &Path) -> villa::Result<Written> {
    Err(villa::Error::internal("materialise is not written yet"))
}
