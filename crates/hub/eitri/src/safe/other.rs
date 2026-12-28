//! Without a file lease (macOS has none), whether a program still has a file open for writing is not known: the displaced
//! file is kept, not removed. Not tested: the checks run on Linux.

use std::path::Path;

use saman::Blocking;

use super::Writers;

pub(super) fn writers_gone(
    _b: &Blocking,
    _path: &Path,
    _waiting: &mut dyn FnMut() -> bool,
) -> Writers {
    Writers::Unknown
}
