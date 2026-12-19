//! The pool's reads and writes of a folder's record, which lives in the register entry (output-folder review, 6.1): no
//! other code keeps what a folder holds. Red stub: the record is not kept yet.

use super::Pool;
use forseti::disk::folder::Folder;
use std::path::Path;

impl Pool {
    /// The record of the folder at DIR, read from the register; a built folder whose source record is missing or
    /// unreadable is unknown (`SourceLost`), and that is recorded.
    pub fn folder_of(&self, _b: &saman::Blocking, _dir: &Path) -> Folder {
        Folder::new()
    }
}
