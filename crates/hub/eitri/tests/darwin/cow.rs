//! No file system of another system has the flag.

use std::path::Path;

pub fn oracle(_file: &Path) -> Option<bool> {
    None
}
